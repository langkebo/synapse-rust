//! STH gossip worker for the Key Transparency log (Top 10 #5).
//!
//! Each tick pulls the signed tree head from every configured witness
//! (`/<witness>/_matrix/vendor/v1/key_transparency/head`), verifies it against
//! the local log key, persists the observation and compares it with the local
//! log. A same-size/different-root conflict is logged at `error` level with the
//! `key_transparency.gossip` target so alerting can hook into it; the conflict
//! is also persisted in `key_transparency_gossip_observations` for evidence.

use std::sync::Arc;
use std::time::{Duration, Instant};

use synapse_common::config::KeyTransparencyConfig;
use synapse_common::current_timestamp_millis;
use synapse_common::server_metrics::ServerMetrics;
use synapse_e2ee::key_transparency::{detect_split_view, verify_signed_tree_head, SignedTreeHead, VerifyingKey};
use synapse_e2ee::key_transparency_service::{GossipVerdict, KeyTransparencyService, KeyTransparencyServiceError};
use tokio_util::sync::CancellationToken;

use crate::key_transparency_notary::{
    build_notary_client, report_split_view, report_throttle_key, NotaryReportThrottle, NotarySplitViewReport,
};

/// Path appended to a witness origin to fetch its current signed tree head.
pub const WITNESS_HEAD_PATH: &str = "/_matrix/vendor/v1/key_transparency/head";

/// Result of validating a witness head before any database write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GossipAssessment {
    /// Same tree size and identical root.
    Matches,
    /// Witness tree is smaller than the local tree.
    RemoteBehind,
    /// Witness tree is larger than the local tree.
    RemoteAhead,
    /// Same tree size but a different root: equivocation evidence.
    SplitView {
        /// Tree size where the two views diverge.
        tree_size: u64,
        /// Root reported by the local log.
        first_root: String,
        /// Root reported by the witness.
        second_root: String,
    },
    /// The witness head failed shape, log id or signature validation.
    Invalid(String),
}

/// Outcome of polling one witness for the latest tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WitnessPollOutcome {
    /// Witness agreed with the local view (or was merely ahead/behind).
    Shared(GossipVerdict),
    /// Witness signed a conflicting root for a tree size the local log signed.
    SplitView {
        /// Witness origin that returned the conflicting head.
        witness: String,
        /// Tree size where the two views diverge.
        tree_size: u64,
        /// Root published by the local log.
        local_root: String,
        /// Conflicting root reported by the witness.
        conflicting_root: String,
    },
    /// Witness was unreachable, returned non-success, malformed, or invalid data.
    Unavailable,
}

/// Return the head URL for a configured witness origin.
pub fn witness_head_url(witness: &str) -> String {
    format!("{}{}", witness.trim_end_matches('/'), WITNESS_HEAD_PATH)
}

/// Stateless validation of a witness head against the local head and key.
///
/// Kept free of I/O so the split-view and forgery rules can be unit tested
/// without a database or HTTP server.
pub fn assess_remote_head(
    local: &SignedTreeHead,
    remote: &SignedTreeHead,
    verifying_key: &VerifyingKey,
) -> GossipAssessment {
    if remote.log_id != local.log_id {
        return GossipAssessment::Invalid(format!(
            "log_id mismatch: witness {} vs local {}",
            remote.log_id, local.log_id
        ));
    }
    if let Err(err) = verify_signed_tree_head(remote, verifying_key) {
        return GossipAssessment::Invalid(err.to_string());
    }
    if let Some(evidence) = detect_split_view(local, remote) {
        return match evidence {
            synapse_e2ee::key_transparency::EquivocationEvidence::SplitView {
                tree_size,
                first_root,
                second_root,
                ..
            } => GossipAssessment::SplitView { tree_size, first_root, second_root },
        };
    }
    if remote.tree_size < local.tree_size {
        GossipAssessment::RemoteBehind
    } else if remote.tree_size > local.tree_size {
        GossipAssessment::RemoteAhead
    } else {
        GossipAssessment::Matches
    }
}

/// Spawn the periodic gossip worker. The task exits when `shutdown` is cancelled.
pub fn spawn(
    service: KeyTransparencyService,
    config: KeyTransparencyConfig,
    shutdown: CancellationToken,
    metrics: Arc<ServerMetrics>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let timeout = Duration::from_secs(config.gossip_timeout_secs.max(1));
        let client = match reqwest::Client::builder().timeout(timeout).build() {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(target: "key_transparency.gossip", error = %err, "failed to build gossip HTTP client");
                return;
            }
        };
        let notary_client = if config.notary_report_urls.is_empty() {
            None
        } else {
            match build_notary_client(&config) {
                Ok(client) => Some(client),
                Err(err) => {
                    tracing::error!(target: "key_transparency.notary", error = %err, "failed to build notary HTTP client; reporting disabled");
                    None
                }
            }
        };
        let cooldown = Duration::from_secs(config.notary_report_cooldown_secs.max(1));
        let mut throttle = NotaryReportThrottle::new();
        let interval = Duration::from_secs(config.gossip_interval_secs.max(1));
        let mut ticker = tokio::time::interval(interval);
        ticker.tick().await; // first tick fires immediately; skip it on startup
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    tracing::info!(target: "key_transparency.gossip", "key transparency gossip worker stopped");
                    break;
                }
                _ = ticker.tick() => {
                    match service.current_head().await {
                        Ok(head) => metrics.set_key_transparency_tree_size(head.tree_size),
                        Err(err) => tracing::debug!(target: "key_transparency.gossip", error = %err, "failed to read local STH for metrics"),
                    }
                    let mut splits = Vec::new();
                    for witness in &config.witness_urls {
                        match poll_witness(&service, &client, witness).await {
                            WitnessPollOutcome::SplitView { witness, tree_size, local_root, conflicting_root } => {
                                splits.push((witness, tree_size, local_root, conflicting_root));
                            }
                            WitnessPollOutcome::Unavailable => {
                                metrics.record_key_transparency_gossip_poll_failure();
                            }
                            WitnessPollOutcome::Shared(_) => {}
                        }
                    }
                    let mut reporter = NotaryReporter {
                        client: notary_client.as_ref(),
                        urls: &config.notary_report_urls,
                        metrics: &metrics,
                        throttle: &mut throttle,
                        cooldown,
                    };
                    for (witness, tree_size, local_root, conflicting_root) in splits {
                        report_witness_arbitration(
                            &service,
                            config.witness_quorum,
                            &witness,
                            tree_size,
                            &local_root,
                            &conflicting_root,
                            &mut reporter,
                        )
                        .await;
                    }
                }
            }
        }
    })
}

/// Poll one witness once, record the observation and report the verdict.
///
/// Transport errors, non-success statuses and malformed heads are logged and
/// skipped: a single unreachable witness must not stop gossip with the others.
pub async fn poll_witness(
    service: &KeyTransparencyService,
    client: &reqwest::Client,
    witness: &str,
) -> WitnessPollOutcome {
    let url = witness_head_url(witness);
    let remote = match client.get(&url).send().await {
        Ok(response) if response.status().is_success() => match response.json::<SignedTreeHead>().await {
            Ok(head) => head,
            Err(err) => {
                tracing::warn!(target: "key_transparency.gossip", witness, error = %err, "witness returned malformed STH");
                return WitnessPollOutcome::Unavailable;
            }
        },
        Ok(response) => {
            tracing::warn!(target: "key_transparency.gossip", witness, status = %response.status(), "witness STH request failed");
            return WitnessPollOutcome::Unavailable;
        }
        Err(err) => {
            tracing::warn!(target: "key_transparency.gossip", witness, error = %err, "witness STH request errored");
            return WitnessPollOutcome::Unavailable;
        }
    };
    match service.observe_remote_head(&remote, witness).await {
        Ok(verdict) => {
            tracing::debug!(target: "key_transparency.gossip", witness, ?verdict, "witness STH observed");
            WitnessPollOutcome::Shared(verdict)
        }
        Err(KeyTransparencyServiceError::SplitView { tree_size, first_root, second_root }) => {
            tracing::error!(
                target: "key_transparency.gossip",
                witness,
                tree_size,
                first_root,
                second_root,
                "KEY TRANSPARENCY SPLIT VIEW: witness presented a conflicting root"
            );
            WitnessPollOutcome::SplitView {
                witness: witness.to_string(),
                tree_size,
                local_root: first_root,
                conflicting_root: second_root,
            }
        }
        Err(err) => {
            tracing::warn!(target: "key_transparency.gossip", witness, error = %err, "witness STH rejected");
            WitnessPollOutcome::Unavailable
        }
    }
}

/// Shared handles used when arbitrating a split-view observation.
struct NotaryReporter<'a> {
    client: Option<&'a reqwest::Client>,
    urls: &'a [String],
    metrics: &'a ServerMetrics,
    throttle: &'a mut NotaryReportThrottle,
    cooldown: Duration,
}

/// Re-evaluate persisted witness conflicts after a split-view observation,
/// emit metrics/logs, and optionally report evidence to external notaries.
async fn report_witness_arbitration(
    service: &KeyTransparencyService,
    quorum: usize,
    witness: &str,
    tree_size: u64,
    local_root: &str,
    conflicting_root: &str,
    reporter: &mut NotaryReporter<'_>,
) {
    match service.arbitrate_witness_quorum(tree_size, local_root, quorum).await {
        Ok(statuses) => {
            let status = statuses.iter().find(|status| status.conflicting_root == conflicting_root);
            let confirmed = status.is_some_and(|status| status.confirmed);
            let witnesses = status.map_or_else(|| vec![witness.to_string()], |status| status.witnesses.clone());
            let quorum_required = status.map_or(quorum, |status| status.quorum_required);
            reporter.metrics.record_key_transparency_split_view(confirmed);
            if confirmed {
                tracing::error!(
                    target: "key_transparency.gossip",
                    witness,
                    tree_size,
                    local_root,
                    conflicting_root,
                    witnesses = witnesses.len(),
                    quorum_required,
                    "KEY TRANSPARENCY SPLIT VIEW CONFIRMED BY WITNESS QUORUM"
                );
            } else {
                tracing::warn!(
                    target: "key_transparency.gossip",
                    witness,
                    tree_size,
                    local_root,
                    conflicting_root,
                    quorum_required,
                    "split view observed but witness quorum is not reached"
                );
            }
            if let Some(client) = reporter.client {
                let key = report_throttle_key(tree_size, conflicting_root, confirmed);
                if reporter.throttle.should_report(&key, Instant::now(), reporter.cooldown) {
                    let report = NotarySplitViewReport {
                        log_id: service.log_id().to_string(),
                        tree_size,
                        local_root: local_root.to_string(),
                        conflicting_root: conflicting_root.to_string(),
                        witness: witness.to_string(),
                        witnesses,
                        quorum_required,
                        confirmed,
                        reported_at_ms: current_timestamp_millis(),
                    };
                    let outcome = report_split_view(client, reporter.urls, &report).await;
                    for _ in 0..outcome.delivered {
                        reporter.metrics.record_key_transparency_notary_report(true);
                    }
                    for _ in 0..outcome.failed {
                        reporter.metrics.record_key_transparency_notary_report(false);
                    }
                    tracing::info!(
                        target: "key_transparency.notary",
                        tree_size,
                        confirmed,
                        delivered = outcome.delivered,
                        failed = outcome.failed,
                        "split-view evidence reported to external notaries"
                    );
                }
            }
        }
        Err(err) => {
            reporter.metrics.record_key_transparency_split_view(false);
            tracing::error!(
                target: "key_transparency.gossip",
                witness,
                tree_size,
                error = %err,
                "failed to arbitrate witness quorum after split view"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use synapse_e2ee::key_transparency::{KeyBinding, KeyTransparencyLog, SigningKey};

    fn signed_head(seed: [u8; 32], leaves: usize, timestamp_ms: i64) -> SignedTreeHead {
        let mut log = KeyTransparencyLog::new("kt.test", SigningKey::from_bytes(&seed));
        for i in 0..leaves {
            log.append(&KeyBinding {
                user_id: format!("@u{i}:test"),
                device_id: "DEV".to_string(),
                key_id: "ed25519:DEV".to_string(),
                public_key: format!("pk{i}"),
            })
            .expect("binding hashes");
        }
        log.signed_tree_head(timestamp_ms)
    }

    #[test]
    fn matching_head_is_accepted() {
        let seed = [7u8; 32];
        let key = SigningKey::from_bytes(&seed).verifying_key();
        let local = signed_head(seed, 2, 100);
        let remote = local.clone();
        assert_eq!(assess_remote_head(&local, &remote, &key), GossipAssessment::Matches);
    }

    #[test]
    fn same_size_different_root_is_split_view() {
        let seed = [7u8; 32];
        let key = SigningKey::from_bytes(&seed).verifying_key();
        let local = signed_head(seed, 2, 100);
        // Re-sign a conflicting head with different leaves so the split view cannot be
        // dismissed as a bad signature.
        let mut log = KeyTransparencyLog::new("kt.test", SigningKey::from_bytes(&seed));
        for i in 0..2 {
            log.append(&KeyBinding {
                user_id: format!("@evil{i}:test"),
                device_id: "DEV".to_string(),
                key_id: "ed25519:DEV".to_string(),
                public_key: format!("pk{i}"),
            })
            .unwrap();
        }
        let remote = log.signed_tree_head(100);
        assert_eq!(
            assess_remote_head(&local, &remote, &key),
            GossipAssessment::SplitView { tree_size: 2, first_root: local.root_hash, second_root: remote.root_hash }
        );
    }

    #[test]
    fn tampered_signature_is_rejected() {
        let seed = [7u8; 32];
        let key = SigningKey::from_bytes(&seed).verifying_key();
        let local = signed_head(seed, 1, 100);
        let mut remote = local.clone();
        remote.signature = base64::engine::general_purpose::STANDARD.encode([0u8; 64]);
        assert!(matches!(assess_remote_head(&local, &remote, &key), GossipAssessment::Invalid(_)));
    }

    #[test]
    fn size_comparison_reports_ahead_and_behind() {
        let seed = [7u8; 32];
        let key = SigningKey::from_bytes(&seed).verifying_key();
        let local = signed_head(seed, 2, 100);
        let ahead = signed_head(seed, 3, 200);
        let behind = signed_head(seed, 1, 50);
        assert_eq!(assess_remote_head(&local, &ahead, &key), GossipAssessment::RemoteAhead);
        assert_eq!(assess_remote_head(&local, &behind, &key), GossipAssessment::RemoteBehind);
    }
}
