//! Narrow ports the burn service depends on.
//!
//! The service is deliberately ignorant of `RoomService`, `FriendRoomService`,
//! `MessagingService` and `MediaService`: it only sees the small traits defined
//! here. Production wiring lives in [`super::adapters`], unit tests use inline
//! fakes. Keeping the seam this narrow is what lets the redaction loop be
//! tested without a database.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use synapse_common::{ApiError, ApiResult};
use synapse_storage::burn_after_read::BurnAfterReadStoreApi;

/// Everything the admission gate needs to know about a room, gathered once so
/// the five conditions can be evaluated as a pure function.
#[derive(Debug, Clone, Default)]
pub struct BurnRoomFacts {
    /// `m.direct` room (`is_direct` flag on the room summary).
    pub is_direct: bool,
    /// Number of joined members. Must be exactly two.
    pub joined_member_count: i64,
    /// `com.hula.privacy` state event `content.is_private == true`.
    pub is_private: bool,
    /// The single other joined member, when there is exactly one.
    pub peer: Option<String>,
    /// The peer and the requesting user are friends in both directions.
    pub is_mutual_friend: bool,
    /// Room carries `m.room.encryption`.
    pub is_encrypted: bool,
}

/// Enforce the five burn-after-read admission conditions.
///
/// Burn-after-read is only meaningful for a private, encrypted 1:1 room between
/// two mutual friends, where the event's author is the only other party. Any
/// deviation returns `403` with a specific, log-friendly error code rather than
/// silently degrading the deletion promise.
pub fn evaluate_eligibility(facts: &BurnRoomFacts) -> ApiResult<()> {
    if !facts.is_direct {
        return Err(ApiError::forbidden("burn_after_read_requires_direct_room".to_string()));
    }
    if facts.joined_member_count != 2 {
        return Err(ApiError::forbidden("burn_after_read_requires_two_members".to_string()));
    }
    if facts.peer.is_none() {
        return Err(ApiError::forbidden("burn_after_read_requires_unique_peer".to_string()));
    }
    if !facts.is_private {
        return Err(ApiError::forbidden("burn_after_read_requires_private_room".to_string()));
    }
    if !facts.is_mutual_friend {
        return Err(ApiError::forbidden("burn_after_read_requires_mutual_friend".to_string()));
    }
    if !facts.is_encrypted {
        return Err(ApiError::forbidden("burn_after_read_requires_encryption".to_string()));
    }
    Ok(())
}

/// Gathers [`BurnRoomFacts`] for a room/user pair.
#[async_trait]
pub trait BurnEligibilitySource: Send + Sync {
    /// Collect room facts. Implementations must not mutate room state.
    async fn gather(&self, room_id: &str, user_id: &str) -> ApiResult<BurnRoomFacts>;
}

/// Reads a single event so the service can confirm its author and media URLs.
#[async_trait]
pub trait BurnEventReader: Send + Sync {
    /// Return the client-format event JSON, or `None` if it does not exist.
    async fn get_event(&self, room_id: &str, event_id: &str) -> ApiResult<Option<Value>>;
}

/// Redacts an event *as its original author*.
///
/// Redaction must never be performed by a system user or an administrator: the
/// room's event graph has to record the author removing their own message.
#[async_trait]
pub trait BurnRedactor: Send + Sync {
    /// Persist and broadcast an `m.room.redaction` authored by `author_user_id`.
    async fn redact_as_author(&self, room_id: &str, event_id: &str, author_user_id: &str) -> ApiResult<()>;
}

/// Deletes media that only this burn event referenced.
#[async_trait]
pub trait BurnMediaDeleter: Send + Sync {
    /// Resolve the uploader encoded in the media metadata for `mxc_url`.
    async fn media_uploader(&self, mxc_url: &str) -> ApiResult<Option<String>>;
    /// Delete `mxc_url` if the given uploader owns it and no other event still
    /// references it. Returns whether the media was actually removed.
    async fn delete_media_if_unreferenced(&self, mxc_url: &str, uploader: &str) -> ApiResult<bool>;
}

/// Runtime configuration for the physical redaction loop.
#[derive(Debug, Clone)]
pub struct BurnRedactionConfig {
    /// Master switch. When `false` the redactor never touches the event graph;
    /// pending rows are still marked processed.
    pub enabled: bool,
    /// Observation mode: log what would be redacted but leave events intact.
    /// Defaults to `true` so enabling the loop is an explicit decision.
    pub dry_run: bool,
    /// Extra grace period before media files are deleted, to let clients finish
    /// downloading an image around the redaction moment.
    pub media_grace_ms: i64,
}

impl Default for BurnRedactionConfig {
    fn default() -> Self {
        Self { enabled: false, dry_run: true, media_grace_ms: 24 * 60 * 60 * 1_000 }
    }
}

impl BurnRedactionConfig {
    /// Read configuration from the process environment.
    ///
    /// * `BURN_REDACTION_ENABLED` (default `false`)
    /// * `BURN_REDACTION_DRY_RUN` (default `true`)
    /// * `BURN_MEDIA_GRACE_MS` (default 24h)
    pub fn from_env() -> Self {
        fn bool_env(name: &str, default: bool) -> bool {
            std::env::var(name)
                .ok()
                .and_then(|value| match value.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => Some(true),
                    "0" | "false" | "no" | "off" => Some(false),
                    _ => None,
                })
                .unwrap_or(default)
        }

        let media_grace_ms =
            std::env::var("BURN_MEDIA_GRACE_MS").ok().and_then(|value| value.parse::<i64>().ok()).unwrap_or(86_400_000);

        Self {
            enabled: bool_env("BURN_REDACTION_ENABLED", false),
            dry_run: bool_env("BURN_REDACTION_DRY_RUN", true),
            media_grace_ms,
        }
    }
}

/// All collaborators the burn service needs, bundled so the constructor stays
/// readable and tests can swap in a single field.
pub struct BurnServiceDeps {
    /// Durable storage for settings, pending rows, registry, media and jobs.
    pub storage: Arc<dyn BurnAfterReadStoreApi>,
    /// Admission gate source.
    pub eligibility: Arc<dyn BurnEligibilitySource>,
    /// Event reader used by `track` and the redactor.
    pub events: Arc<dyn BurnEventReader>,
    /// Author-identity redactor.
    pub redactor: Arc<dyn BurnRedactor>,
    /// Media cleanup port.
    pub media: Arc<dyn BurnMediaDeleter>,
    /// Redaction loop configuration.
    pub config: BurnRedactionConfig,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eligible() -> BurnRoomFacts {
        BurnRoomFacts {
            is_direct: true,
            joined_member_count: 2,
            is_private: true,
            peer: Some("@bob:example.org".to_string()),
            is_mutual_friend: true,
            is_encrypted: true,
        }
    }

    #[test]
    fn accepts_the_full_condition_set() {
        assert!(evaluate_eligibility(&eligible()).is_ok());
    }

    type Case<'a> = (fn(&mut BurnRoomFacts), &'a str);

    #[test]
    fn rejects_each_missing_condition() {
        let cases: Vec<Case<'_>> = vec![
            (|f| f.is_direct = false, "burn_after_read_requires_direct_room"),
            (|f| f.joined_member_count = 3, "burn_after_read_requires_two_members"),
            (|f| f.peer = None, "burn_after_read_requires_unique_peer"),
            (|f| f.is_private = false, "burn_after_read_requires_private_room"),
            (|f| f.is_mutual_friend = false, "burn_after_read_requires_mutual_friend"),
            (|f| f.is_encrypted = false, "burn_after_read_requires_encryption"),
        ];

        for (mutate, code) in cases {
            let mut facts = eligible();
            mutate(&mut facts);
            let err = evaluate_eligibility(&facts).expect_err("condition must be enforced");
            assert!(err.to_string().contains(code), "unexpected error: {err}");
        }
    }
}
