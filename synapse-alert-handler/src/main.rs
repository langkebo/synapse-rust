#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
//! Alertmanager webhook 接收器（Rust 版，替代 `docker/deploy/alert-handler/app.py`）。
//!
//! # 契约（改了就 404，Alertmanager 会**静默丢弃**通知）
//!
//! | 方法 | 路径 | severity |
//! |---|---|---|
//! | POST | `/api/v1/alerts` | `default` |
//! | POST | `/api/v1/alerts/critical` | `critical` |
//! | POST | `/api/v1/alerts/warning` | `warning` |
//! | POST | `/webhook` | `legacy`（旧配置兼容） |
//! | GET | `/health` | → `{"status":"healthy"}` |
//!
//! 历史 bug（2026-09-21，Python 版）：只提供 `/webhook`，而 `alertmanager.yml` 投递到
//! `/api/v1/alerts*`，于是每条通知都 404 并被丢弃。下方路由测试就是为这条守的 ——
//! 它断言的是"这些路径**存在**"，不是"服务起来了"。
//!
//! # 为什么响应永远是 200
//!
//! 返回非 2xx 会让 Alertmanager 重试整组告警；接收器能做的只有"收下并记日志"，
//! 解析失败也照样确认（`received: 0`），否则一条坏 payload 会卡住整条投递队列。

mod config;
mod format;
mod forward;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::config::Config;
use crate::forward::Forwarder;

/// 容器内固定端口。`docker-compose.monitoring.yml` 的端口映射与健康检查都按这个写。
const LISTEN_PORT: u16 = 8080;

#[derive(Clone)]
struct AppState {
    forwarder: Arc<Forwarder>,
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/alerts", post(alerts_default))
        .route("/api/v1/alerts/critical", post(alerts_critical))
        .route("/api/v1/alerts/warning", post(alerts_warning))
        .route("/webhook", post(alerts_legacy))
        .route("/health", get(health))
        .with_state(state)
}

async fn alerts_default(State(state): State<AppState>, body: Bytes) -> impl IntoResponse {
    handle(&state, "default", &body)
}

async fn alerts_critical(State(state): State<AppState>, body: Bytes) -> impl IntoResponse {
    handle(&state, "critical", &body)
}

async fn alerts_warning(State(state): State<AppState>, body: Bytes) -> impl IntoResponse {
    handle(&state, "warning", &body)
}

async fn alerts_legacy(State(state): State<AppState>, body: Bytes) -> impl IntoResponse {
    handle(&state, "legacy", &body)
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(json!({ "status": "healthy" })))
}

fn handle(state: &AppState, severity: &'static str, body: &[u8]) -> (StatusCode, Json<Value>) {
    let payload = format::parse_payload(body);
    let count = payload.get("alerts").and_then(Value::as_array).map_or(0, Vec::len);
    tracing::info!(
        severity,
        status = %status_text(payload.get("status")),
        count,
        payload = %payload,
        "alert received"
    );
    // 转发在后台跑：下游慢或挂掉不能拖住对 Alertmanager 的响应（那是重试风暴的起点）。
    state.forwarder.spawn(severity, payload);
    (StatusCode::OK, Json(json!({ "status": "ok", "received": count })))
}

/// 日志里的 `status` 字段。Python 版打印的是原始值（缺失时是 `None`），保持一致。
fn status_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();

    // `--health` 供容器 healthcheck 调用：镜像里没有 curl/wget，让二进制自己探自己，
    // 省掉往运行镜像里塞一个 HTTP 客户端。
    if std::env::args().any(|argument| argument == "--health") {
        return health_probe().await;
    }

    let config = Config::from_env();
    let forwarder = match Forwarder::new(&config) {
        Ok(forwarder) => Arc::new(forwarder),
        Err(error) => {
            eprintln!("alert-handler: {error}");
            return ExitCode::FAILURE;
        }
    };

    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", LISTEN_PORT)).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("alert-handler: 无法监听 0.0.0.0:{LISTEN_PORT}: {error}");
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(port = LISTEN_PORT, "alert-handler listening");

    let app = router(AppState { forwarder });
    match axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = %error, "serve 失败");
            ExitCode::FAILURE
        }
    }
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

async fn health_probe() -> ExitCode {
    let client = match reqwest::Client::builder().timeout(Duration::from_secs(5)).build() {
        Ok(client) => client,
        Err(_) => return ExitCode::FAILURE,
    };
    let url = format!("http://127.0.0.1:{LISTEN_PORT}/health");
    match client.get(url).send().await {
        Ok(response) if response.status().is_success() => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

/// SIGTERM（docker stop）与 Ctrl-C 都走正常退出，避免在途请求被硬切断。
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::warn!(error = %error, "无法注册 Ctrl-C 处理器");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::warn!(error = %error, "无法注册 SIGTERM 处理器");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("收到停止信号，正在优雅退出");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Format;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn app() -> Router {
        let config = Config { forward_url: None, forward_timeout: Duration::from_secs(5), forward_format: Format::Raw };
        let forwarder = Arc::new(Forwarder::new(&config).unwrap());
        router(AppState { forwarder })
    }

    fn post(path: &str, body: &str) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn body_json(response: axum::response::Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// 这条测试的存在理由：路由写错的后果是 404 + Alertmanager 静默丢弃，
    /// 日志里只有一行 404，没有任何"告警没送到"的信号。
    #[tokio::test]
    async fn every_path_alertmanager_posts_to_exists() {
        let payload = r#"{"version":"4","status":"firing","alerts":[{},{}]}"#;
        for path in ["/api/v1/alerts", "/api/v1/alerts/critical", "/api/v1/alerts/warning", "/webhook"] {
            let response = app().oneshot(post(path, payload)).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path} 必须存在 —— 404 会让 Alertmanager 静默丢弃整条通知");
            let body = body_json(response).await;
            assert_eq!(body["status"], json!("ok"), "{path}");
            assert_eq!(body["received"], json!(2), "{path}");
        }
    }

    #[tokio::test]
    async fn unknown_path_is_really_404() {
        // 反向守卫：证明上面的断言不是"什么都返回 200"。
        let response = app().oneshot(post("/api/v1/alert", "{}")).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn health_reports_healthy() {
        let request = Request::builder().uri("/health").body(Body::empty()).unwrap();
        let response = app().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_json(response).await, json!({ "status": "healthy" }));
    }

    #[tokio::test]
    async fn malformed_body_is_still_acknowledged() {
        // 收下 + received=0，而不是 400：4xx 会让 Alertmanager 无限重试同一条坏 payload。
        let response = app().oneshot(post("/api/v1/alerts", "not json at all")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["received"], json!(0));
    }
}
