//! Process-wide counter for failed receipt-EDU federation broadcasts (N4).
//!
//! `send_receipt` persists the receipt locally and then fans it out as an
//! `m.receipt` EDU. The local write is what the client's own request depends
//! on; a federation failure must not turn a successful local receipt into a
//! 500. It must, however, be observable — otherwise a peer that cannot reach a
//! remote server looks identical to "read receipts never propagate".
//!
//! Follows the [`crate::rtc::metrics::RtcMetrics`] pattern: a static counter
//! with a stable Prometheus-style name, incremented at the call site and read
//! back by tests.

use std::sync::atomic::{AtomicU64, Ordering};

/// Prometheus-style metric name.
pub const RECEIPT_EDU_BROADCAST_FAILURES_TOTAL: &str = "receipt_edu_broadcast_failures_total";

static RECEIPT_EDU_BROADCAST_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Receipt EDU broadcast counters.
pub struct ReceiptMetrics;

impl ReceiptMetrics {
    /// Record one failed `m.receipt` EDU fan-out.
    pub fn record_edu_broadcast_failure() {
        RECEIPT_EDU_BROADCAST_FAILURES.fetch_add(1, Ordering::Relaxed);
    }

    /// Total failed receipt-EDU broadcasts since process start.
    pub fn edu_broadcast_failures() -> u64 {
        RECEIPT_EDU_BROADCAST_FAILURES.load(Ordering::Relaxed)
    }
}
