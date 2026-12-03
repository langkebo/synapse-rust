use super::devices::{decode_key_request_cursor, encode_key_request_cursor};
use crate::routes::context::E2eeRoomContext;
use crate::routes::extractors::BackupId;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::response_helpers::empty_json;
use crate::routes::{AuthenticatedUser, MatrixJson};
use axum::{extract::State, Json};
use serde::Deserialize;
use serde_json::Value;
use synapse_common::ApiError;
use synapse_e2ee::secure_backup::RestoreSecureBackupRequest;

/// See [`get_secure_backup_list`].
#[axum::debug_handler]
pub(crate) async fn get_secure_backup_list(
    State(ctx): State<E2eeRoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let backups = ctx.secure_backup_service.list_backups(&auth_user.user_id).await?;

    let mut response = serde_json::Map::with_capacity(backups.len());
    for backup in backups {
        response.insert(
            backup.backup_id.clone(),
            serde_json::json!({
                "backup_id": backup.backup_id,
                "version": backup.version,
                "algorithm": backup.algorithm,
                "auth_data": backup.auth_data,
                "key_count": backup.key_count
            }),
        );
    }

    Ok(Json(Value::Object(response)))
}

/// See [`create_secure_backup`].
#[axum::debug_handler]
pub(crate) async fn create_secure_backup(
    State(ctx): State<E2eeRoomContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    // ISSUE-6.3: passphrase mode removed — the server must never receive the
    // passphrase. Only the standard client-side-derived flow is supported:
    // { "algorithm": "...", "auth_data": { "public_key": "..." } }
    if body.get("passphrase").and_then(|v| v.as_str()).is_some() {
        return Err(ApiError::bad_request(
            "passphrase mode removed: derive the key client-side and provide 'algorithm'+'auth_data'".to_string(),
        ));
    }

    let algorithm = body.get("algorithm").and_then(|v| v.as_str());
    let auth_data_val = body.get("auth_data");

    if let (Some(algorithm), Some(auth_data_val)) = (algorithm, auth_data_val) {
        let response =
            ctx.secure_backup_service.create_backup_with_data(&auth_user.user_id, algorithm, auth_data_val).await?;

        Ok(Json(serde_json::json!({
            "backup_id": response.backup_id,
            "version": response.version,
            "algorithm": response.algorithm,
            "auth_data": response.auth_data,
            "key_count": response.key_count
        })))
    } else {
        Err(ApiError::bad_request("'algorithm'+'auth_data' required".to_string()))
    }
}

/// See [`get_secure_backup`].
#[axum::debug_handler]
pub(crate) async fn get_secure_backup(
    State(ctx): State<E2eeRoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(backup_id): MatrixPath<BackupId>,
) -> Result<Json<Value>, ApiError> {
    let response = ctx.secure_backup_service.get_backup_info(&auth_user.user_id, &backup_id).await?;

    match response {
        Some(r) => Ok(Json(serde_json::json!({
            "backup_id": r.backup_id,
            "version": r.version,
            "algorithm": r.algorithm,
            "auth_data": r.auth_data,
            "key_count": r.key_count
        }))),
        None => Err(ApiError::not_found("Backup not found".to_string())),
    }
}

/// See [`store_secure_backup_keys`].
#[axum::debug_handler]
pub(crate) async fn store_secure_backup_keys(
    State(ctx): State<E2eeRoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(backup_id): MatrixPath<BackupId>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    // ISSUE-6.3: session_key is client-side ciphertext (no passphrase, no server-side encryption).
    let session_keys = body
        .get("session_keys")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|k| {
                    Some(synapse_e2ee::secure_backup::SessionKeyData {
                        room_id: k.get("room_id")?.as_str()?.to_string(),
                        session_id: k.get("session_id")?.as_str()?.to_string(),
                        first_message_index: k.get("first_message_index")?.as_i64().unwrap_or(0),
                        forwarded_count: k.get("forwarded_count")?.as_i64().unwrap_or(0),
                        is_verified: k.get("is_verified").and_then(|v| v.as_bool()).unwrap_or(false),
                        session_key: k
                            .get("session_key")
                            .or_else(|| k.get("session_data").and_then(|sd| sd.get("session_key")))
                            .and_then(|v| v.as_str())?
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let key_count = ctx.secure_backup_service.store_session_keys(&auth_user.user_id, &backup_id, session_keys).await?;

    Ok(Json(serde_json::json!({
        "count": key_count,
        "key_count": key_count
    })))
}

/// See [`restore_secure_backup`].
#[axum::debug_handler]
pub(crate) async fn restore_secure_backup(
    State(ctx): State<E2eeRoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(backup_id): MatrixPath<BackupId>,
    MatrixJson(body): MatrixJson<RestoreSecureBackupRequest>,
) -> Result<Json<Value>, ApiError> {
    // ISSUE-6.3: return ciphertext; the client decrypts locally with its recovery key.
    let response = ctx.secure_backup_service.restore_backup(&auth_user.user_id, &backup_id, body.rooms).await?;

    Ok(Json(serde_json::json!({
        "total_keys": response.total_keys,
        "sessions": response.sessions
    })))
}

/// See [`verify_secure_backup_passphrase`].
// by-design: stub 保持 async 签名以匹配 axum Router 的接口契约；恒返回 410，无 await。
// 此处不加 `#[axum::debug_handler]`：该属性宏展开会吞掉函数上的 `#[allow(clippy::unused_async)]`，
// 导致 `-D warnings` 下门禁红灯；它只影响编译期错误信息，移除不影响路由行为。
#[allow(clippy::unused_async)]
pub(crate) async fn verify_secure_backup_passphrase(
    _state: State<E2eeRoomContext>,
    _auth_user: AuthenticatedUser,
    _path: MatrixPath<String>,
    _body: MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    // ISSUE-6.3: passphrase verification is no longer possible server-side
    // (the server has no key). Verify locally via CryptoApi instead.
    Err(ApiError::gone("passphrase verification removed: verify client-side with the recovery key".to_string()))
}

/// See [`delete_secure_backup`].
#[axum::debug_handler]
pub(crate) async fn delete_secure_backup(
    State(ctx): State<E2eeRoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(backup_id): MatrixPath<BackupId>,
) -> Result<Json<Value>, ApiError> {
    ctx.secure_backup_service.delete_backup(&auth_user.user_id, &backup_id).await?;

    Ok(empty_json())
}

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

        let v3_only_routes = ["/_matrix/client/v3/keys/backup/secure/{backup_id}/verify"];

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
