//! External notary reporting for Key Transparency split-view evidence (Top 10 #5).
//!
//! The gossip worker posts a JSON [`NotarySplitViewReport`] to each configured
//! notary endpoint after witness quorum arbitration. HTTPS (or loopback HTTP for
//! drills) is enforced by config validation; delivery failures are logged with
//! the URL query/fragment redacted and counted in metrics, and never abort gossip.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use synapse_common::config::KeyTransparencyConfig;

/// JSON payload posted to every configured external notary endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotarySplitViewReport {
    /// Transparency log identifier the conflict belongs to.
    pub log_id: String,
    /// Tree size where the local log and witnesses disagree.
    pub tree_size: u64,
    /// Root signed by the local log at `tree_size`.
    pub local_root: String,
    /// Conflicting root reported by one or more witness origins.
    pub conflicting_root: String,
    /// Witness origin whose poll triggered this arbitration pass.
    pub witness: String,
    /// Distinct witness origins that reported `conflicting_root`.
    pub witnesses: Vec<String>,
    /// Distinct witnesses required to confirm equivocation.
    pub quorum_required: usize,
    /// Whether `witnesses` reached `quorum_required`.
    pub confirmed: bool,
    /// Time the report was assembled, in milliseconds since the Unix epoch.
    pub reported_at_ms: i64,
}

/// Per-endpoint delivery counts for one fan-out report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NotaryReportOutcome {
    /// Endpoints that answered with a 2xx status.
    pub delivered: usize,
    /// Endpoints that were unreachable or answered with a non-2xx status.
    pub failed: usize,
}

/// Bounded per-conflict cooldown so repeated gossip ticks do not spam notaries.
#[derive(Debug, Default)]
pub struct NotaryReportThrottle {
    seen: HashMap<String, Instant>,
}

impl NotaryReportThrottle {
    /// Create an empty throttle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when `key` has not been reported yet or its cooldown
    /// elapsed, and records `now` as the latest report time. Stale entries are
    /// pruned once the map reaches its bound.
    pub fn should_report(&mut self, key: &str, now: Instant, cooldown: Duration) -> bool {
        if let Some(last) = self.seen.get(key) {
            if now.saturating_duration_since(*last) < cooldown {
                return false;
            }
        }
        if self.seen.len() >= 128 {
            self.seen.retain(|_, last| now.saturating_duration_since(*last) < cooldown);
        }
        self.seen.insert(key.to_string(), now);
        true
    }
}

/// Stable throttle key for one arbitration state.
pub fn report_throttle_key(tree_size: u64, conflicting_root: &str, confirmed: bool) -> String {
    format!("{tree_size}:{conflicting_root}:{confirmed}")
}

/// Build the HTTP client used for notary reports.
pub fn build_notary_client(config: &KeyTransparencyConfig) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder().timeout(Duration::from_secs(config.notary_timeout_secs.max(1))).build()
}

/// POST `report` to every configured notary URL. A 2xx status counts as
/// delivered; transport errors and non-2xx statuses count as failed.
pub async fn report_split_view(
    client: &reqwest::Client,
    urls: &[String],
    report: &NotarySplitViewReport,
) -> NotaryReportOutcome {
    let mut outcome = NotaryReportOutcome::default();
    for url in urls {
        match client.post(url).json(report).send().await {
            Ok(response) if response.status().is_success() => {
                outcome.delivered += 1;
            }
            Ok(response) => {
                outcome.failed += 1;
                tracing::warn!(
                    target: "key_transparency.notary",
                    notary = %redact_url(url),
                    status = %response.status(),
                    "external notary rejected split-view report"
                );
            }
            Err(err) => {
                outcome.failed += 1;
                tracing::warn!(
                    target: "key_transparency.notary",
                    notary = %redact_url(url),
                    error = %err,
                    "external notary report failed"
                );
            }
        }
    }
    outcome
}

/// Strip userinfo, query and fragment from a URL before logging it.
fn redact_url(url: &str) -> String {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let without_query = without_fragment.split('?').next().unwrap_or(without_fragment);
    match without_query.split_once("://") {
        Some((scheme, rest)) => match rest.rsplit_once('@') {
            Some((_, host)) => format!("{scheme}://{host}"),
            None => without_query.to_string(),
        },
        None => without_query.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn sample_report() -> NotarySplitViewReport {
        NotarySplitViewReport {
            log_id: "synapse.keytransparency.local".to_string(),
            tree_size: 7,
            local_root: "bG9jYWw=".to_string(),
            conflicting_root: "ZXZpbA==".to_string(),
            witness: "https://w1.example".to_string(),
            witnesses: vec!["https://w1.example".to_string(), "https://w2.example".to_string()],
            quorum_required: 2,
            confirmed: true,
            reported_at_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn throttle_blocks_until_cooldown_elapses() {
        let mut throttle = NotaryReportThrottle::new();
        let now = Instant::now();
        let cooldown = Duration::from_secs(60);
        let key = report_throttle_key(7, "ZXZpbA==", true);
        assert!(throttle.should_report(&key, now, cooldown));
        assert!(!throttle.should_report(&key, now + Duration::from_secs(30), cooldown));
        assert!(throttle.should_report(&key, now + Duration::from_secs(60), cooldown));
        // Confirmation state is part of the key: pending and confirmed report separately.
        let pending = report_throttle_key(7, "ZXZpbA==", false);
        assert!(throttle.should_report(&pending, now, cooldown));
    }

    #[test]
    fn throttle_map_is_pruned_beyond_bound() {
        let mut throttle = NotaryReportThrottle::new();
        let now = Instant::now();
        let cooldown = Duration::from_secs(1);
        for i in 0..128 {
            assert!(throttle.should_report(&format!("k{i}"), now, cooldown));
        }
        assert_eq!(throttle.seen.len(), 128);
        let later = now + Duration::from_secs(5);
        assert!(throttle.should_report("fresh", later, cooldown));
        assert_eq!(throttle.seen.len(), 1);
    }

    #[test]
    fn redact_url_strips_credentials_query_and_fragment() {
        assert_eq!(
            redact_url("https://user:pass@notary.example/report?token=secret#frag"),
            "https://notary.example/report"
        );
        assert_eq!(redact_url("http://127.0.0.1:8080/kt/report?x=1"), "http://127.0.0.1:8080/kt/report");
    }

    #[tokio::test]
    async fn report_posts_json_and_counts_delivered() {
        let server = MockServer::start().await;
        let report = sample_report();
        Mock::given(method("POST"))
            .and(path("/kt/report"))
            .and(body_json(&report))
            .respond_with(ResponseTemplate::new(202))
            .expect(1)
            .mount(&server)
            .await;
        let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();
        let urls = vec![format!("{}/kt/report", server.uri())];
        let outcome = report_split_view(&client, &urls, &report).await;
        assert_eq!(outcome, NotaryReportOutcome { delivered: 1, failed: 0 });
    }

    #[tokio::test]
    async fn report_counts_non_success_as_failed() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/kt/report"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();
        let urls = vec![format!("{}/kt/report", server.uri())];
        let outcome = report_split_view(&client, &urls, &sample_report()).await;
        assert_eq!(outcome, NotaryReportOutcome { delivered: 0, failed: 1 });
    }
}
