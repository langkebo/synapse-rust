//! RTC 统一指标
//!
//! 所有 RTC 子服务共享的 Prometheus 指标。

use std::sync::atomic::{AtomicU64, Ordering};

static TURN_CREDENTIALS_ISSUED: AtomicU64 = AtomicU64::new(0);
static CALL_STARTED: AtomicU64 = AtomicU64::new(0);
static CALL_ENDED: AtomicU64 = AtomicU64::new(0);
static SESSION_CREATED: AtomicU64 = AtomicU64::new(0);
static MEMBERSHIP_CREATED: AtomicU64 = AtomicU64::new(0);
static SFU_PARTICIPANTS_REMOVED: AtomicU64 = AtomicU64::new(0);
static SFU_REMOVAL_FAILURES: AtomicU64 = AtomicU64::new(0);

/// The `RtcMetrics` struct.
pub struct RtcMetrics;

impl RtcMetrics {
    /// See [`increment_turn_credentials_issued`].
    pub fn increment_turn_credentials_issued() {
        TURN_CREDENTIALS_ISSUED.fetch_add(1, Ordering::Relaxed);
    }

    /// See [`increment_call_started`].
    pub fn increment_call_started() {
        CALL_STARTED.fetch_add(1, Ordering::Relaxed);
    }

    /// See [`increment_call_ended`].
    pub fn increment_call_ended() {
        CALL_ENDED.fetch_add(1, Ordering::Relaxed);
    }

    /// See [`increment_session_created`].
    pub fn increment_session_created(_application: &str) {
        SESSION_CREATED.fetch_add(1, Ordering::Relaxed);
    }

    /// See [`increment_membership_created`].
    pub fn increment_membership_created() {
        MEMBERSHIP_CREATED.fetch_add(1, Ordering::Relaxed);
    }

    /// See [`turn_credentials_issued`].
    pub fn turn_credentials_issued() -> u64 {
        TURN_CREDENTIALS_ISSUED.load(Ordering::Relaxed)
    }

    /// 成员离开后被成功从 SFU 摘除的连接数（MSC4195 §5.2.9）。
    pub fn increment_sfu_participants_removed() {
        SFU_PARTICIPANTS_REMOVED.fetch_add(1, Ordering::Relaxed);
    }

    /// 摘除失败的次数 —— 非零说明登记表里有连接在过期前一直留在 SFU 上。
    pub fn increment_sfu_removal_failures() {
        SFU_REMOVAL_FAILURES.fetch_add(1, Ordering::Relaxed);
    }

    /// See [`increment_sfu_participants_removed`].
    pub fn sfu_participants_removed() -> u64 {
        SFU_PARTICIPANTS_REMOVED.load(Ordering::Relaxed)
    }

    /// See [`increment_sfu_removal_failures`].
    pub fn sfu_removal_failures() -> u64 {
        SFU_REMOVAL_FAILURES.load(Ordering::Relaxed)
    }

    /// See [`call_started`].
    pub fn call_started() -> u64 {
        CALL_STARTED.load(Ordering::Relaxed)
    }

    /// See [`call_ended`].
    pub fn call_ended() -> u64 {
        CALL_ENDED.load(Ordering::Relaxed)
    }

    /// See [`session_created`].
    pub fn session_created() -> u64 {
        SESSION_CREATED.load(Ordering::Relaxed)
    }

    /// See [`membership_created`].
    pub fn membership_created() -> u64 {
        MEMBERSHIP_CREATED.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `test_turn_credentials_issued` 与 `test_concurrent_increments` 都读写同一个
    // `TURN_CREDENTIALS_ISSUED` 并各自 `store(0)`：并行跑时后者的 1000 次累加会被前者清零。
    // 用 `serial` 把两者串起来。
    #[test]
    #[serial_test::serial]
    fn test_turn_credentials_issued() {
        // Reset to known state
        TURN_CREDENTIALS_ISSUED.store(0, Ordering::Relaxed);

        assert_eq!(RtcMetrics::turn_credentials_issued(), 0);

        RtcMetrics::increment_turn_credentials_issued();
        assert_eq!(RtcMetrics::turn_credentials_issued(), 1);

        RtcMetrics::increment_turn_credentials_issued();
        RtcMetrics::increment_turn_credentials_issued();
        assert_eq!(RtcMetrics::turn_credentials_issued(), 3);
    }

    #[test]
    fn test_call_started_ended() {
        CALL_STARTED.store(0, Ordering::Relaxed);
        CALL_ENDED.store(0, Ordering::Relaxed);

        assert_eq!(RtcMetrics::call_started(), 0);
        assert_eq!(RtcMetrics::call_ended(), 0);

        RtcMetrics::increment_call_started();
        assert_eq!(RtcMetrics::call_started(), 1);

        RtcMetrics::increment_call_ended();
        assert_eq!(RtcMetrics::call_ended(), 1);

        RtcMetrics::increment_call_started();
        RtcMetrics::increment_call_started();
        assert_eq!(RtcMetrics::call_started(), 3);
    }

    #[test]
    fn test_session_created() {
        SESSION_CREATED.store(0, Ordering::Relaxed);

        assert_eq!(RtcMetrics::session_created(), 0);

        RtcMetrics::increment_session_created("app1");
        RtcMetrics::increment_session_created("app2");
        assert_eq!(RtcMetrics::session_created(), 2);
    }

    #[test]
    fn test_membership_created() {
        MEMBERSHIP_CREATED.store(0, Ordering::Relaxed);

        assert_eq!(RtcMetrics::membership_created(), 0);

        RtcMetrics::increment_membership_created();
        assert_eq!(RtcMetrics::membership_created(), 1);
    }

    #[test]
    fn test_sfu_participants_removed() {
        SFU_PARTICIPANTS_REMOVED.store(0, Ordering::Relaxed);

        assert_eq!(RtcMetrics::sfu_participants_removed(), 0);

        RtcMetrics::increment_sfu_participants_removed();
        RtcMetrics::increment_sfu_participants_removed();
        assert_eq!(RtcMetrics::sfu_participants_removed(), 2);
    }

    #[test]
    fn test_sfu_removal_failures() {
        SFU_REMOVAL_FAILURES.store(0, Ordering::Relaxed);

        assert_eq!(RtcMetrics::sfu_removal_failures(), 0);

        RtcMetrics::increment_sfu_removal_failures();
        assert_eq!(RtcMetrics::sfu_removal_failures(), 1);
    }

    #[test]
    #[serial_test::serial]
    fn test_concurrent_increments() {
        // Test thread safety with concurrent increments
        TURN_CREDENTIALS_ISSUED.store(0, Ordering::Relaxed);

        let handles: Vec<_> = (0..100)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..10 {
                        RtcMetrics::increment_turn_credentials_issued();
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().unwrap();
        }

        assert_eq!(RtcMetrics::turn_credentials_issued(), 1000);
    }
}
