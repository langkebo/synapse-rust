//! 可选的转发出口。
//!
//! **失败不影响对 Alertmanager 的返回值**：它只关心"我送到没有"，返回非 2xx 会让它
//! 重试整个告警组；而下游渠道挂掉时重试帮不上忙，只会把问题放大成投递风暴。
//! 所以转发一律在后台任务里做，失败只记 warn —— 让故障停在日志里，不扩散。

use serde_json::Value;

use crate::config::{Config, Format};
use crate::format;

pub struct Forwarder {
    client: reqwest::Client,
    url: Option<String>,
    format: Format,
}

impl Forwarder {
    pub fn new(config: &Config) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(config.forward_timeout)
            .build()
            .map_err(|error| format!("构建 HTTP 客户端失败（TLS 后端初始化异常）：{error}"))?;
        Ok(Self { client, url: config.forward_url.clone(), format: config.forward_format })
    }

    /// 未配置 `ALERT_FORWARD_URL` 时这里是空操作 —— 这正是"只写日志"的默认形态。
    pub fn spawn(&self, severity: &'static str, payload: Value) {
        let Some(url) = self.url.clone() else {
            return;
        };
        let client = self.client.clone();
        let message_format = self.format;

        // tokio task 而不是 OS 线程：Python 版每来一条告警起一个 daemon 线程，
        // 告警风暴时会堆出成百上千个线程；这里复用调度器，成本是几十字节。
        tokio::spawn(async move {
            let body = format::render(message_format, severity, &payload);
            match client.post(&url).json(&body).send().await {
                Ok(response) if !response.status().is_success() => {
                    tracing::warn!(severity, status = response.status().as_u16(), "alert-forward: 下游返回非 2xx");
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(severity, error = %error, "alert-forward: 转发失败");
                }
            }
        });
    }
}
