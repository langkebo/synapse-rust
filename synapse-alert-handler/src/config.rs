//! 运行期配置：全部来自环境变量，与 Python 版 `app.py` 的读取口径一致。

use std::time::Duration;

/// 下游消息格式。`raw` 是原样透传 Alertmanager payload，只对自写接收器有用；
/// 钉钉/企业微信要各自的 `msgtype` 包裹 —— 所以格式必须是显式选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Raw,
    Dingtalk,
    Wecom,
}

impl Format {
    /// 解析 `ALERT_FORWARD_FORMAT`。不认识时返回 `None`，由调用方 warn 并回退 `Raw`。
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "raw" => Some(Self::Raw),
            "dingtalk" => Some(Self::Dingtalk),
            "wecom" => Some(Self::Wecom),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Dingtalk => "dingtalk",
            Self::Wecom => "wecom",
        }
    }

    pub const KNOWN: [&'static str; 3] = ["raw", "dingtalk", "wecom"];
}

/// 默认转发超时（秒）。与 Python 版一致。
const DEFAULT_TIMEOUT_SECONDS: f64 = 5.0;
/// 超时上限：防止 `ALERT_FORWARD_TIMEOUT_SECONDS=1e300` 让 `Duration::from_secs_f64` panic。
const MAX_TIMEOUT_SECONDS: f64 = 300.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// 空串/纯空白视为未配置（Python 版 `os.environ.get(...).strip()` 后判空）。
    pub forward_url: Option<String>,
    pub forward_timeout: Duration,
    pub forward_format: Format,
    /// MED-21: 可选的入站共享密钥。配置后，POST 告警端点要求
    /// `X-Alert-Webhook-Secret` 或 `Authorization: Bearer <secret>`。
    pub webhook_secret: Option<String>,
}

impl Config {
    pub fn from_env() -> Self {
        let forward_url = std::env::var("ALERT_FORWARD_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());

        let forward_format = Self::format_from_env();
        let forward_timeout = Self::timeout_from_env();
        let webhook_secret = std::env::var("ALERT_WEBHOOK_SECRET")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());

        if webhook_secret.is_none() {
            tracing::warn!(
                "alert-forward: ALERT_WEBHOOK_SECRET 未配置 —— /api/v1/alerts* 与 /webhook \
                 接受任何来源的未认证 POST。公网可达部署请配置共享密钥。"
            );
        }

        match forward_url.as_deref() {
            Some(url) => tracing::info!(url, format = forward_format.as_str(), "alert-forward: enabled"),
            None => tracing::warn!(
                "alert-forward: ALERT_FORWARD_URL 未配置 —— 告警只会写进本容器日志，\
                 不会推送到任何渠道。要真正收到通知，请设置 ALERT_FORWARD_URL\
                 （钉钉/企业微信/任意接收 JSON POST 的 webhook）并重启本服务。"
            ),
        }

        Self { forward_url, forward_timeout, forward_format, webhook_secret }
    }

    fn format_from_env() -> Format {
        let raw = std::env::var("ALERT_FORWARD_FORMAT").unwrap_or_default();
        if raw.trim().is_empty() {
            return Format::Raw;
        }
        match Format::parse(&raw) {
            Some(format) => format,
            None => {
                tracing::warn!(
                    value = raw.trim(),
                    known = Format::KNOWN.join(" / "),
                    "alert-forward: ALERT_FORWARD_FORMAT 不认识，回退成 raw（原样透传）"
                );
                Format::Raw
            }
        }
    }

    /// 解析失败**不**让进程起不来（Python 版 `float()` 在模块导入时就抛异常）。
    /// 回填这一步是部署链路的一环，配置写错应该降级成默认值 + 显式 warn，
    /// 而不是让整个接收器消失 —— 那会变成"告警全丢且没人知道"。
    fn timeout_from_env() -> Duration {
        let raw = match std::env::var("ALERT_FORWARD_TIMEOUT_SECONDS") {
            Ok(value) if !value.trim().is_empty() => value,
            _ => return Duration::from_secs_f64(DEFAULT_TIMEOUT_SECONDS),
        };
        match raw.trim().parse::<f64>() {
            Ok(seconds) if seconds.is_finite() && seconds > 0.0 => {
                Duration::from_secs_f64(seconds.min(MAX_TIMEOUT_SECONDS))
            }
            parsed => {
                tracing::warn!(
                    value = raw.trim(),
                    fallback = DEFAULT_TIMEOUT_SECONDS,
                    "alert-forward: ALERT_FORWARD_TIMEOUT_SECONDS 非法（需 > 0 的秒数），已回退默认值；\
                     解析结果={parsed:?}"
                );
                Duration::from_secs_f64(DEFAULT_TIMEOUT_SECONDS)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_parsing_is_case_and_whitespace_insensitive() {
        assert_eq!(Format::parse("raw"), Some(Format::Raw));
        assert_eq!(Format::parse("  DINGTALK "), Some(Format::Dingtalk));
        assert_eq!(Format::parse("WeCom"), Some(Format::Wecom));
        assert_eq!(Format::parse("slack"), None);
        assert_eq!(Format::parse(""), None);
    }
}
