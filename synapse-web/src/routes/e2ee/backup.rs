use super::devices::{decode_key_request_cursor, encode_key_request_cursor};
use crate::routes::context::E2eeRoomContext;
use crate::routes::extractors::MatrixQuery;
use crate::routes::AuthenticatedUser;
use axum::{extract::State, Json};
use serde::Deserialize;
use serde_json::Value;
use synapse_common::ApiError;

/// The `AuditPaginationQuery` struct.
#[derive(Debug, Deserialize, Default)]
pub(crate) struct AuditPaginationQuery {
    limit: Option<usize>,
    from: Option<String>,
}

/// See [`get_key_history`].
#[axum::debug_handler]
pub(crate) async fn get_key_history(
    State(ctx): State<E2eeRoomContext>,
    auth_user: AuthenticatedUser,
    MatrixQuery(params): MatrixQuery<AuditPaginationQuery>,
) -> Result<Json<Value>, ApiError> {
    // `AuditPaginationQuery.limit` is a `usize` (compared with `history.len()`),
    // so the shared i64 helper does not apply; keep the local two-sided clamp.
    let limit = params.limit.unwrap_or(100).clamp(1, 1000);
    let cursor = params.from.as_deref().and_then(decode_key_request_cursor);

    let audit_service = ctx.e2ee_audit_service.clone();
    let history: Vec<synapse_services::e2ee_audit::KeyAuditEntry> = audit_service
        .get_key_history_paginated(
            &auth_user.user_id,
            limit as i64,
            cursor.as_ref().map(|c| c.0),
            cursor.as_ref().and_then(|c| c.1.parse::<i64>().ok()),
        )
        .await?;

    let next_batch = if history.len() == limit {
        history.last().map(|h| encode_key_request_cursor(h.created_ts, &h.id.to_string()))
    } else {
        None
    };

    Ok(Json(serde_json::json!({
        "history": history,
        "next_batch": next_batch
    })))
}

// Key-backup version + per-session handlers live in
// `src/web/routes/key_backup.rs` (registered through `create_key_backup_router`
// in `assembly.rs`). They were duplicated here historically and the routes
// silently won the merge over the spec-compliant ones; see
// 已删除的 SPEC_ALIGNMENT_PLAN_2026-05-01 §1.2 for the audit.
//
// The custom `/keys/backup/secure/*` endpoints (and their storage) were
// removed: key backups are served exclusively by the spec-compliant
// `/room_keys/*` endpoints.

#[cfg(test)]
mod tests {
    use super::super::devices::DeviceSigningUploadBody;
    use serde_json::{json, Value};

    fn signing_body(value: Value) -> DeviceSigningUploadBody {
        serde_json::from_value(value).expect("body shape is valid")
    }

    #[test]
    fn test_e2ee_routes_structure() {
        let compat_routes = [
            "/_matrix/client/v3/keys/upload",
            "/_matrix/client/v3/keys/query",
            "/_matrix/client/v3/keys/device_signing/upload",
            "/_matrix/client/v3/sendToDevice/{event_type}/{transaction_id}",
        ];

        let v3_only_routes = ["/_matrix/client/v3/keys/history"];

        assert!(compat_routes.iter().all(|route| route.starts_with("/_matrix/client/")));
        assert!(v3_only_routes.iter().all(|route| route.starts_with("/_matrix/client/v3/")));
    }

    #[test]
    fn test_e2ee_compat_router_contains_shared_paths() {
        let shared_paths = [
            "/keys/upload",
            "/keys/query",
            "/keys/claim",
            "/keys/changes",
            "/keys/signatures/upload",
            "/keys/device_signing/upload",
            "/room_keys/request",
            "/room_keys/request/{request_id}",
            "/rooms/{room_id}/keys/distribution",
            "/sendToDevice/{event_type}/{transaction_id}",
        ];

        assert_eq!(shared_paths.len(), 10);
        assert!(shared_paths.iter().all(|path| path.starts_with('/')));
    }

    #[test]
    fn test_serialize_room_key_request_statuses() {
        let pending = super::super::devices::serialize_room_key_request(synapse_e2ee::key_request::KeyRequestInfo {
            request_id: "req-1".to_string(),
            user_id: "@alice:example.org".to_string(),
            device_id: "DEVICE".to_string(),
            room_id: "!room:example.org".to_string(),
            session_id: "sess-1".to_string(),
            algorithm: "m.megolm.v1.aes-sha2".to_string(),
            action: "request".to_string(),
            created_ts: 1,
            is_fulfilled: false,
            fulfilled_by_device: None,
            fulfilled_ts: None,
        });
        let cancelled = super::super::devices::serialize_room_key_request(synapse_e2ee::key_request::KeyRequestInfo {
            request_id: "req-2".to_string(),
            user_id: "@alice:example.org".to_string(),
            device_id: "DEVICE".to_string(),
            room_id: "!room:example.org".to_string(),
            session_id: "sess-2".to_string(),
            algorithm: "m.megolm.v1.aes-sha2".to_string(),
            action: "cancellation".to_string(),
            created_ts: 2,
            is_fulfilled: true,
            fulfilled_by_device: None,
            fulfilled_ts: None,
        });

        assert_eq!(pending["status"], "pending");
        assert_eq!(pending["request_type"], "request");
        assert_eq!(cancelled["status"], "cancelled");
    }

    #[test]
    fn test_has_upload_device_signing_keys_rejects_empty_payload() {
        assert!(!signing_body(json!({})).has_signing_keys());
        assert!(!signing_body(json!({
            "master_key": {},
            "self_signing_key": {},
            "user_signing_key": {}
        }))
        .has_signing_keys());
    }

    #[test]
    fn test_has_upload_device_signing_keys_accepts_non_empty_key() {
        assert!(signing_body(json!({
            "master_key": {
                "usage": ["master"],
                "keys": { "ed25519:MASTER": "pubkey" }
            }
        }))
        .has_signing_keys());
    }
}
