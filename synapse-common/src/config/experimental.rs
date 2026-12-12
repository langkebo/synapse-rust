use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
/// Represents ExperimentalConfig.
pub struct ExperimentalConfig {
    /// MSC4452: Preview URL capabilities API.
    ///
    /// When enabled, the `io.element.msc4452.preview_url` capability is
    /// declared in `GET /_matrix/client/v3/capabilities`, and the
    /// `GET /_matrix/media/v3/preview_url` endpoint enforces the capability
    /// (returning 403 when the capability is disabled).
    ///
    /// This is a capability-driven feature gate, as introduced in Synapse
    /// v1.154 (#19715).
    #[serde(default)]
    /// `msc4452_enabled` field.
    pub msc4452_enabled: bool,

    /// MSC3720: Account status endpoint.
    ///
    /// When enabled, the `org.matrix.msc3720.account_status` capability is
    /// declared in `GET /_matrix/client/v3/capabilities`, and the
    /// `POST /_matrix/client/unstable/org.matrix.msc3720/account_status` and
    /// `POST /_matrix/federation/unstable/org.matrix.msc3720/account_status`
    /// endpoints serve account statuses.
    ///
    /// Mirrors upstream Synapse's `experimental.msc3720_enabled` (default
    /// false). When disabled the endpoints fail closed with 403
    /// `M_FORBIDDEN`, matching the MSC's "server administrators might not want
    /// to disclose too much information about their users" security
    /// consideration.
    #[serde(default)]
    /// `msc3720_enabled` field.
    pub msc3720_enabled: bool,

    /// MSC4536: 批量 profile 查询（`POST /_matrix/client/unstable/org.matrix.msc4536/profile/query`）。
    ///
    /// 默认 `false`，与上游 Synapse 的 `experimental.msc4536_enabled` 一致。
    /// 本仓的路由表是静态的，路由始终注册；关闭时 handler 直接返回
    /// `404 M_UNRECOGNIZED`（与上游"未注册 servlet"对客户端等价），
    /// 且 `org.matrix.msc4536` 不会出现在 `/versions` / `/capabilities`。
    ///
    /// 注：计划文档写作 `enable_msc4536`，此处沿用本仓 `experimental` 段既有的
    /// `mscXXXX_enabled` 命名（与 `msc3720_enabled` / `msc4512_enabled` 一致）。
    #[serde(default)]
    /// `msc4536_enabled` field.
    pub msc4536_enabled: bool,

    /// Controls whether private `io.hula.*` extensions (friends,
    /// burn_after_read, voice_extended) are declared in the authenticated
    /// `/capabilities` surface.
    ///
    /// Set to `false` when deploying behind stock Element Web to suppress
    /// capability declarations for features that have no corresponding UI in
    /// the default client. Defaults to `true` for backward compatibility.
    #[serde(default = "default_true")]
    /// `declare_private_extensions` field.
    pub declare_private_extensions: bool,

    /// MSC4210: stop serving the **legacy** mention push rules.
    ///
    /// When enabled (the default, matching upstream Synapse and Matrix v1.17),
    /// these three deprecated rules are hidden from every served rule set:
    ///
    /// - `.m.rule.contains_display_name`
    /// - `.m.rule.contains_user_name`
    /// - `.m.rule.roomnotif`
    ///
    /// The intentional-mention rules (`.m.rule.is_user_mention` and
    /// `.m.rule.is_room_mention`) are **not** affected — MSC4210 removes
    /// plaintext-matching rules only.
    ///
    /// ⚠️ This is a client-visible behaviour change: clients that rely on the
    /// server-served legacy rules to turn a display-name or `@room` hit into a
    /// notification will stop being notified for plaintext mentions. The MSC
    /// itself calls that out as a known trade-off. Set to `false` to keep the
    /// pre-v1.17 rule set.
    #[serde(default = "default_true")]
    /// `msc4210_enabled` field.
    pub msc4210_enabled: bool,

    /// MSC4075: MatrixRTC invites and notifications.
    ///
    /// When enabled, the two default override push rules added by upstream
    /// Synapse v1.163.0 (#20227) are served to clients:
    ///
    /// - `.org.matrix.msc4075.rule.rtc.invite_for_me`
    /// - `.org.matrix.msc4075.rule.rtc.invite_for_room`
    ///
    /// Both act with `notify` + `{"set_tweak": "sound", "value": "ring"}`, so a
    /// client that receives an `org.matrix.msc4075.rtc.notification` event it was
    /// mentioned by starts ringing. They are placed **immediately before**
    /// `.m.rule.is_user_mention` / `.m.rule.is_room_mention`: override rules are
    /// first-match-wins, so the generic mention rules would otherwise mask them.
    ///
    /// **Default `false`, matching upstream** (`experimental.msc4075_enabled`
    /// defaults to `False` there too, since the MSC is still unstable). Set to
    /// `true` to actually deliver RTC call invitations and ringing to clients.
    ///
    /// ⚠️ Nothing else changes when this is off: a client that never receives a
    /// `org.matrix.msc4075.rtc.notification` event sees no behavioural
    /// difference, which is why the flag is safe to leave at the default.
    #[serde(default)]
    /// `msc4075_enabled` field.
    pub msc4075_enabled: bool,

    /// MSC4512: Application service proxying.
    ///
    /// When enabled, an application service that declares a `proxy_prefix`
    /// (and matching `proxy_url`) in its registration file has requests under
    /// `/_matrix/{client,federation}/<version>/<proxy_prefix>/...` forwarded to
    /// that URL — see `synapse-services::application_service::proxy`.
    ///
    /// **Default `false`, matching upstream** (`experimental.msc4512_enabled`
    /// defaults to `False` there too, since the MSC is still unstable). While
    /// disabled the proxy surface is simply absent, so no appservice can claim
    /// a prefix even if one is present in its registration.
    #[serde(default)]
    /// `msc4512_enabled` field.
    pub msc4512_enabled: bool,

    /// MSC4143: the **unstable** `/_matrix/client/unstable/org.matrix.msc4143/rtc/transports`
    /// endpoint.
    ///
    /// **Default `false`, matching upstream** (`experimental.msc4143_enabled`
    /// defaults to `False` there too). Upstream *does not register* the unstable
    /// servlet unless this is true; this crate's route table is static, so the
    /// route is always registered and the handler answers `404 M_UNRECOGNIZED`
    /// instead — the same status/errcode a client sees from a missing route
    /// (计划 `UPSTREAM_ALIGNMENT_v1.167_PLAN.md` §1.5).
    ///
    /// The **stable** `/_matrix/client/v1/rtc/transports` endpoint is never gated:
    /// it is part of the v1 surface, not an experiment.
    #[serde(default)]
    /// `msc4143_enabled` field.
    pub msc4143_enabled: bool,

    /// MSC4388: secure out-of-band channel for sign in with QR.
    ///
    /// Controls whether the `/_matrix/client/unstable/io.element.msc4388/rendezvous`
    /// endpoints are served at all, and who may create a session:
    ///
    /// - `off` (default): every endpoint answers `404 M_UNRECOGNIZED`, matching
    ///   upstream Synapse's default and the MSC's "server administrators might not
    ///   want to run an unauthenticated relay" note.
    /// - `open`: anyone may create a session, including unauthenticated callers
    ///   (the MSC4108 QR flow needs the scanning device to act before login).
    /// - `authenticated`: only a valid access token may create a session, and
    ///   `GET /rendezvous` advertises `create_available: false` to anonymous callers.
    #[serde(default)]
    pub msc4388_mode: Msc4388Mode,

    /// 阅后即焚「真删除」（到期以原作者身份 redact）总开关。
    ///
    /// `None`（默认）表示关闭：sweep 仍会记录焚毁事件，但不会改动事件图。
    /// 这是该能力的总回滚开关。
    ///
    /// 三个字段都用 `Option` 而不是带 serde 默认值的裸类型：`ExperimentalConfig`
    /// 有手写的 `Default`，`Option` 让「未配置」在配置默认值与 serde 默认值之间
    /// 只有一个表示，避免两套默认值不一致。
    #[serde(default)]
    pub burn_redaction_enabled: Option<bool>,

    /// 阅后即焚 redaction 观察模式。
    ///
    /// `None`（默认）表示 `dry_run = true`：只记录「将要撤回」的事件并把 job
    /// 标记完成，不修改事件图。显式设为 `false` 才会真正撤回。
    #[serde(default)]
    pub burn_redaction_dry_run: Option<bool>,

    /// redaction 完成后、删除媒体文件前的宽限期（毫秒）。
    ///
    /// `None`（默认）表示 24 小时，给客户端留出下载窗口。
    #[serde(default)]
    pub burn_media_grace_ms: Option<i64>,

    /// 每轮 redaction 最多认领的 job 数。
    ///
    /// `None`（默认）表示 20。灰度期可调低以降低单轮数据库压力。
    #[serde(default)]
    pub burn_redaction_batch: Option<i64>,

    /// `redacting` 状态的回收阈值（毫秒）。
    ///
    /// `None`（默认）表示 10 分钟：认领后超过该时长仍未完成的 job 视为 worker
    /// 崩溃，回到 `queued` 重跑。
    #[serde(default)]
    pub burn_redacting_stale_ms: Option<i64>,

    /// 每轮媒体清理最多处理的登记行数。
    ///
    /// `None`（默认）表示 50。
    #[serde(default)]
    pub burn_media_purge_batch: Option<i64>,

    /// 每轮到到期扫描最多认领的 pending 行数。
    ///
    /// `None`（默认）表示 500。存储层不再硬编码该批大小（B26）。
    #[serde(default)]
    pub burn_sweep_batch: Option<i64>,

    /// 回执触发焚毁调度时的瞬时错误重试次数。
    ///
    /// `None`（默认）表示 3。
    #[serde(default)]
    pub burn_schedule_max_attempts: Option<u32>,

    /// 历史清理（pending / 日志 / 终态登记 / job）每批删除行数。
    ///
    /// `None`（默认）表示 5000。
    #[serde(default)]
    pub burn_purge_batch: Option<i64>,

    /// 已处理 pending 行的保留期（毫秒）。
    ///
    /// `None`（默认）表示 7 天。小于 1 分钟的值会被忽略并回落默认。
    #[serde(default)]
    pub burn_pending_retention_ms: Option<i64>,

    /// 焚毁审计日志的保留期（毫秒）。
    ///
    /// `None`（默认）表示 30 天。
    #[serde(default)]
    pub burn_log_retention_ms: Option<i64>,

    /// 终态 `burn_events` 登记行的保留期（毫秒）。
    ///
    /// `None`（默认）表示 30 天。
    #[serde(default)]
    pub burn_event_retention_ms: Option<i64>,

    /// 终态 redaction job 的保留期（毫秒）。
    ///
    /// `None`（默认）表示 30 天。
    #[serde(default)]
    pub burn_redaction_job_retention_ms: Option<i64>,

    /// 到期扫描间隔（秒）。
    ///
    /// `None`（默认）表示 5 秒。小于 1 的值会被忽略并回落默认。
    #[serde(default)]
    pub burn_sweep_interval_secs: Option<u64>,

    /// 历史清理间隔（秒）。
    ///
    /// `None`（默认）表示 3600 秒（每小时）。
    #[serde(default)]
    pub burn_purge_interval_secs: Option<u64>,

    /// 媒体删除失败退避的基数（毫秒）。
    ///
    /// `None`（默认）表示 5000 毫秒；必须不大于 `burn_media_retry_max_ms`。
    #[serde(default)]
    pub burn_media_retry_base_ms: Option<i64>,

    /// 媒体删除失败退避的上限（毫秒）。
    ///
    /// `None`（默认）表示 600000 毫秒（10 分钟）。
    #[serde(default)]
    pub burn_media_retry_max_ms: Option<i64>,

    /// 媒体删除失败退避的指数上限。
    ///
    /// `None`（默认）表示 10。超过 20 的值会被忽略（避免移位溢出）。
    #[serde(default)]
    pub burn_media_retry_max_exponent: Option<u32>,

    /// 单次到期扫描最多连续处理的批数。
    ///
    /// `None`（默认）表示 20。用于在积压时一轮内追赶，同时限制单次扫描的
    /// 最长占用时间。
    #[serde(default)]
    pub burn_sweep_max_rounds: Option<u32>,
}

/// MSC4388 rendezvous serving policy — see [`ExperimentalConfig::msc4388_mode`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Msc4388Mode {
    /// The endpoints are not served (`404 M_UNRECOGNIZED`).
    #[default]
    Off,
    /// Anyone may create a session.
    Open,
    /// Only a valid access token may create a session.
    Authenticated,
}

fn default_true() -> bool {
    true
}

impl Default for ExperimentalConfig {
    fn default() -> Self {
        Self {
            msc4452_enabled: false,
            msc3720_enabled: false,
            msc4536_enabled: false,
            declare_private_extensions: true,
            msc4210_enabled: true,
            msc4075_enabled: false,
            msc4512_enabled: false,
            msc4143_enabled: false,
            msc4388_mode: Msc4388Mode::Off,
            burn_redaction_enabled: None,
            burn_redaction_dry_run: None,
            burn_media_grace_ms: None,
            burn_redaction_batch: None,
            burn_redacting_stale_ms: None,
            burn_media_purge_batch: None,
            burn_sweep_batch: None,
            burn_schedule_max_attempts: None,
            burn_purge_batch: None,
            burn_pending_retention_ms: None,
            burn_log_retention_ms: None,
            burn_event_retention_ms: None,
            burn_redaction_job_retention_ms: None,
            burn_sweep_interval_secs: None,
            burn_purge_interval_secs: None,
            burn_media_retry_base_ms: None,
            burn_media_retry_max_ms: None,
            burn_media_retry_max_exponent: None,
            burn_sweep_max_rounds: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_expected_values() {
        let cfg = ExperimentalConfig::default();
        assert!(!cfg.msc4452_enabled, "msc4452 should default to false");
        assert!(!cfg.msc3720_enabled, "msc3720 should default to false");
        assert!(
            !cfg.msc4536_enabled,
            "msc4536 should default to false — same as upstream's experimental.msc4536_enabled"
        );
        assert!(cfg.declare_private_extensions, "declare_private_extensions should default to true");
        assert!(cfg.msc4210_enabled, "msc4210 should default to true (Matrix v1.17 removed the legacy rules)");
        assert!(
            !cfg.msc4075_enabled,
            "msc4075 should default to false — same as upstream's experimental.msc4075_enabled"
        );
        assert!(
            !cfg.msc4512_enabled,
            "msc4512 should default to false — same as upstream's experimental.msc4512_enabled"
        );
        assert_eq!(cfg.msc4388_mode, Msc4388Mode::Off, "msc4388_mode should default to off (endpoints not served)");
    }

    #[test]
    fn default_true_helper_returns_true() {
        assert!(default_true());
    }

    #[test]
    fn deserialize_empty_uses_defaults() {
        let yaml = "{}\n";
        let cfg: ExperimentalConfig =
            serde_norway::from_str(yaml).expect("empty YAML should deserialize with defaults");
        assert!(!cfg.msc4452_enabled);
        assert!(!cfg.msc3720_enabled);
        assert!(cfg.declare_private_extensions);
        assert!(cfg.msc4210_enabled);
        assert!(!cfg.msc4075_enabled, "a missing msc4075_enabled key must fall back to false");
        assert!(!cfg.msc4512_enabled, "a missing msc4512_enabled key must fall back to false");
        assert_eq!(cfg.msc4388_mode, Msc4388Mode::Off, "a missing msc4388_mode key must fall back to off");
    }

    #[test]
    fn deserialize_explicit_values_override_defaults() {
        let yaml = "msc4452_enabled: true\nmsc3720_enabled: true\ndeclare_private_extensions: false\nmsc4210_enabled: false\nmsc4075_enabled: true\nmsc4512_enabled: true\nmsc4388_mode: authenticated\n";
        let cfg: ExperimentalConfig = serde_norway::from_str(yaml).expect("explicit YAML should override defaults");
        assert!(cfg.msc4452_enabled);
        assert!(cfg.msc3720_enabled);
        assert!(!cfg.declare_private_extensions);
        assert!(!cfg.msc4210_enabled, "an explicit false must survive deserialization");
        assert!(
            cfg.msc4075_enabled,
            "an explicit true must survive deserialization — otherwise the RTC rules could never be switched on"
        );
        assert!(
            cfg.msc4512_enabled,
            "an explicit true must survive deserialization — otherwise the appservice proxy could never be switched on"
        );
        assert_eq!(cfg.msc4388_mode, Msc4388Mode::Authenticated, "an explicit msc4388_mode must survive");
    }

    #[test]
    fn msc4388_mode_rejects_unknown_values() {
        let err = serde_norway::from_str::<ExperimentalConfig>("msc4388_mode: sometimes\n")
            .expect_err("an unknown mode must fail closed rather than silently falling back to off");
        assert!(err.to_string().contains("msc4388_mode") || err.to_string().contains("unknown variant"), "got: {err}");
    }

    #[test]
    fn clone_preserves_values() {
        let cfg = ExperimentalConfig {
            msc4452_enabled: true,
            msc3720_enabled: false,
            msc4536_enabled: true,
            declare_private_extensions: false,
            msc4210_enabled: false,
            msc4075_enabled: true,
            msc4512_enabled: true,
            msc4143_enabled: true,
            msc4388_mode: Msc4388Mode::Open,
            burn_redaction_enabled: Some(true),
            burn_redaction_dry_run: Some(false),
            burn_media_grace_ms: Some(1_000),
            burn_redaction_batch: Some(5),
            burn_redacting_stale_ms: Some(60_000),
            burn_media_purge_batch: Some(10),
            burn_sweep_batch: Some(500),
            burn_schedule_max_attempts: Some(2),
            burn_purge_batch: Some(100),
            burn_pending_retention_ms: Some(3_600_000),
            burn_log_retention_ms: Some(7_200_000),
            burn_event_retention_ms: Some(7_200_000),
            burn_redaction_job_retention_ms: Some(7_200_000),
            burn_sweep_interval_secs: Some(10),
            burn_purge_interval_secs: Some(1_800),
            burn_media_retry_base_ms: Some(1_000),
            burn_media_retry_max_ms: Some(60_000),
            burn_media_retry_max_exponent: Some(5),
            burn_sweep_max_rounds: Some(4),
        };
        let cloned = cfg.clone();
        assert_eq!(cfg.msc4452_enabled, cloned.msc4452_enabled);
        assert_eq!(cfg.msc3720_enabled, cloned.msc3720_enabled);
        assert_eq!(cfg.declare_private_extensions, cloned.declare_private_extensions);
        assert_eq!(cfg.msc4210_enabled, cloned.msc4210_enabled);
        assert_eq!(cfg.msc4075_enabled, cloned.msc4075_enabled);
        assert_eq!(cfg.msc4512_enabled, cloned.msc4512_enabled);
        assert_eq!(cfg.msc4388_mode, cloned.msc4388_mode);
    }

    #[test]
    fn debug_format_does_not_panic() {
        let cfg = ExperimentalConfig::default();
        let debug_str = format!("{cfg:?}");
        assert!(debug_str.contains("ExperimentalConfig"));
    }
}
