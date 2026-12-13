//! RTC（TURN 凭证 / 通话 / MSC4195 会话 / SFU 清理）指标。
//!
//! 这组指标从 [`crate::server_metrics::ServerMetrics`] 中拆出，理由与
//! [`crate::burn_metrics`] 相同：`server_metrics.rs` 已触发行数棘轮，新指标改由
//! 独立的嵌套结构承载。
//!
//! 写入侧在 `synapse-services/src/rtc/metrics.rs`。那里的 `RtcMetrics` 是模块级
//! `static AtomicU64`（调用点都是静态函数，拿不到 collector），因此每次累加后
//! 还会通过 `global_server_metrics()` 把增量镜像到这里 —— 否则这些计数器只在
//! 进程内自增，`/metrics` 永远看不到，`RtcSfuRemovalFailures` 之类的告警也就
//! 永远不会触发（RED-29）。

use crate::metrics::{Counter, MetricsCollector};

/// RTC 子系统的计数器。
pub struct RtcMetricsRecord {
    /// TURN 凭证签发次数。
    ///
    /// 调用点：`synapse-services/src/rtc/infra.rs`（`/voip/turnServer`）。
    pub turn_credentials_issued_total: Counter,
    /// 通话开始次数。
    ///
    /// 调用点：`synapse-services/src/rtc/call.rs`。
    pub call_started_total: Counter,
    /// 通话结束次数。
    ///
    /// 调用点：`synapse-services/src/rtc/call.rs`。
    pub call_ended_total: Counter,
    /// MSC4195 通话会话创建次数。
    ///
    /// 调用点：`synapse-services/src/rtc/session.rs`。
    pub session_created_total: Counter,
    /// MSC4195 通话成员关系创建次数。
    ///
    /// 调用点：`synapse-services/src/rtc/session.rs`。
    pub membership_created_total: Counter,
    /// 成员离开后成功从 SFU 摘除的连接数。
    ///
    /// 调用点：`synapse-services/src/room/membership/sfu_cleanup.rs`。
    pub sfu_participants_removed_total: Counter,
    /// 从 SFU 摘除参与者失败的次数 —— 非零说明登记表里有连接在过期前一直留在
    /// SFU 上（LiveKit 不可达、凭证过期或地址配错），且没有任何用户可见报错。
    ///
    /// 调用点：`synapse-services/src/room/membership/sfu_cleanup.rs`；
    /// 告警规则见 `docker/deploy/prometheus/alerting-rules.yml` 的
    /// `RtcSfuRemovalFailures`。
    pub sfu_removal_failures_total: Counter,
}

impl RtcMetricsRecord {
    /// 在采集器上注册全部 RTC 计数器。
    pub fn register(collector: &MetricsCollector) -> Self {
        Self {
            turn_credentials_issued_total: collector.register_counter("rtc_turn_credentials_issued_total".to_string()),
            call_started_total: collector.register_counter("rtc_call_started_total".to_string()),
            call_ended_total: collector.register_counter("rtc_call_ended_total".to_string()),
            session_created_total: collector.register_counter("rtc_session_created_total".to_string()),
            membership_created_total: collector.register_counter("rtc_membership_created_total".to_string()),
            sfu_participants_removed_total: collector
                .register_counter("rtc_sfu_participants_removed_total".to_string()),
            sfu_removal_failures_total: collector.register_counter("rtc_sfu_removal_failures_total".to_string()),
        }
    }

    /// 记录一次 TURN 凭证签发。
    pub fn record_turn_credentials_issued(&self) {
        self.turn_credentials_issued_total.inc();
    }

    /// 记录一次通话开始。
    pub fn record_call_started(&self) {
        self.call_started_total.inc();
    }

    /// 记录一次通话结束。
    pub fn record_call_ended(&self) {
        self.call_ended_total.inc();
    }

    /// 记录一次 MSC4195 会话创建。
    pub fn record_session_created(&self) {
        self.session_created_total.inc();
    }

    /// 记录一次 MSC4195 成员关系创建。
    pub fn record_membership_created(&self) {
        self.membership_created_total.inc();
    }

    /// 记录一次 SFU 参与者成功摘除。
    pub fn record_sfu_participant_removed(&self) {
        self.sfu_participants_removed_total.inc();
    }

    /// 记录一次 SFU 参与者摘除失败。
    pub fn record_sfu_removal_failure(&self) {
        self.sfu_removal_failures_total.inc();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_metrics::ServerMetrics;
    use std::sync::Arc;

    /// RED-29：RTC 计数器必须注册到同一个 collector 并能在 `/metrics` 渲染出来。
    ///
    /// 此前 `RtcMetrics` 只写模块内原子量，`/metrics` 里这些名字根本不存在，
    /// 依赖 `rtc_sfu_removal_failures_total` 的告警永远不会触发。
    #[test]
    fn test_rtc_counters_are_registered_and_rendered() {
        let collector = Arc::new(MetricsCollector::new());
        let metrics = ServerMetrics::new(collector.clone());

        metrics.rtc.record_turn_credentials_issued();
        metrics.rtc.record_call_started();
        metrics.rtc.record_call_ended();
        metrics.rtc.record_session_created();
        metrics.rtc.record_membership_created();
        metrics.rtc.record_sfu_participant_removed();
        metrics.rtc.record_sfu_removal_failure();

        let rendered = collector.to_prometheus_format();
        for name in [
            "rtc_turn_credentials_issued_total",
            "rtc_call_started_total",
            "rtc_call_ended_total",
            "rtc_session_created_total",
            "rtc_membership_created_total",
            "rtc_sfu_participants_removed_total",
            "rtc_sfu_removal_failures_total",
        ] {
            assert!(rendered.contains(name), "渲染里缺少 {name}：\n{rendered}");
        }
        assert_eq!(metrics.rtc.sfu_removal_failures_total.get(), 1);
    }
}
