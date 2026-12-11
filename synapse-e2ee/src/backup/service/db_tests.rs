//! `KeyBackupService` 在真 baseline 上的 DB 往返测试。

use super::*;
use synapse_common::test_isolation::IsolatedTestPool;

/// 工作区基线迁移，**逐字节**必须与其它副本一致（`synapse-storage/src/test_isolation.rs`、
/// `synapse-e2ee/src/backup/storage.rs`、`synapse-services/src/test_utils.rs`），
/// 否则隔离模板名（内容指纹）会对不上。
const BASELINE_SQL: &str = include_str!("../../../../migrations/00000000_unified_schema_v12.sql");

fn backup(user_id: &str, version: i64) -> KeyBackup {
    KeyBackup {
        user_id: user_id.to_string(),
        backup_id: version.to_string(),
        version,
        algorithm: "m.megolm_backup.v1.curve25519-aes-sha2".to_string(),
        auth_key: "auth_key".to_string(),
        mgmt_key: "mgmt_key".to_string(),
        backup_data: serde_json::json!({"public_key": "pubkey"}),
        etag: None,
    }
}

fn key(user_id: &str, version: i64, room_id: &str, session_id: &str) -> BackupKeyInsertParams {
    BackupKeyInsertParams {
        user_id: user_id.to_string(),
        backup_id: version.to_string(),
        room_id: room_id.to_string(),
        session_id: session_id.to_string(),
        first_message_index: 3,
        forwarded_count: 1,
        is_verified: true,
        backup_data: serde_json::json!({"ciphertext": "ct", "mac": "mac"}),
    }
}

#[tokio::test]
async fn service_reads_round_trip_on_the_migration_template() {
    let isolated = IsolatedTestPool::new(BASELINE_SQL).await.expect("isolated test pool");
    let pool = isolated.pool();
    let storage = KeyBackupStorage::new(&pool);
    let key_storage = BackupKeyStorage::new(&pool);
    let service = KeyBackupService::new(&storage);

    let user = "@c44:localhost";
    let room = "!c44:localhost";

    // 真基线带 `fk_backup_keys_room`（`backup_keys.room_id → rooms.room_id`），
    // 所以房间必须先存在（手搭 schema 的集成用例漏掉了这条 FK，见文件头注释）。
    sqlx::query("INSERT INTO rooms (room_id, created_ts) VALUES ($1, $2)")
        .bind(room)
        .bind(0_i64)
        .execute(&*pool)
        .await
        .unwrap();

    // 版本 9：走正常写入路径（`backup_id_text = '9'`），两条会话。
    storage.create_backup(&backup(user, 9)).await.unwrap();
    key_storage.upload_backup_key(key(user, 9, room, "sess-a")).await.unwrap();
    key_storage.upload_backup_key(key(user, 9, room, "sess-b")).await.unwrap();

    // 版本 11：`backup_id_text` **显式为 NULL** —— 这条分支（D-46）此前只在
    // 简化 schema 的集成用例里"看起来"被覆盖过。它的键必须靠
    // `version::text` 一侧被找到（`kb.backup_id_text = $2 OR kb.version::text = $2`），
    // 读回时也必须由 `COALESCE(backup_id_text, version::text)` 回填。
    sqlx::query(
        "INSERT INTO key_backups (user_id, backup_id_text, version, algorithm, auth_key, mgmt_key, created_ts) \
             VALUES ($1, NULL, $2, $3, 'auth', 'mgmt', $4)",
    )
    .bind(user)
    .bind(11_i64)
    .bind("m.megolm_backup.v1.curve25519-aes-sha2")
    .bind(0_i64)
    .execute(&*pool)
    .await
    .unwrap();
    key_storage.upload_backup_key(key(user, 11, room, "sess-c")).await.unwrap();

    // get_backup_key_count：跨全部版本的计数（`COUNT(*)` 恒为一行、永不为 NULL）。
    assert_eq!(service.get_backup_key_count(user).await.unwrap(), 3);

    // get_backup_key_count_for_version：文本分支（'9'）与数字回退分支（11）。
    assert_eq!(service.get_backup_key_count_for_version(user, "9").await.unwrap(), 2);
    assert_eq!(service.get_backup_key_count_for_version(user, "11").await.unwrap(), 1);
    assert_eq!(service.get_backup_key_count_for_version(user, "does-not-exist").await.unwrap(), 0);

    // get_all_backup_keys：8 列投影；`backup_id` 必须由 COALESCE 回填成版本字符串。
    let mut all = service.get_all_backup_keys(user).await.unwrap();
    all.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    assert_eq!(all.iter().map(|k| k.session_id.as_str()).collect::<Vec<_>>(), vec!["sess-a", "sess-b", "sess-c"]);
    assert_eq!(all.iter().map(|k| k.backup_id.as_str()).collect::<Vec<_>>(), vec!["9", "9", "11"]);
    assert_eq!(all[0].user_id, user);
    assert_eq!(all[0].room_id, room);
    assert_eq!(all[0].first_message_index, 3);
    assert_eq!(all[0].forwarded_count, 1);
    assert!(all[0].is_verified);
    assert_eq!(all[0].session_data, serde_json::json!({"ciphertext": "ct", "mac": "mac"}));

    // get_keys_for_version：文本命中、数字回退命中、未命中三条路径。
    let v9 = service.get_keys_for_version(user, "9").await.unwrap();
    assert_eq!(v9.len(), 2);
    assert!(v9.iter().all(|k| k.backup_id == "9"));
    let v11 = service.get_keys_for_version(user, "11").await.unwrap();
    assert_eq!(v11.len(), 1);
    assert_eq!(v11[0].backup_id, "11");
    assert!(service.get_keys_for_version(user, "does-not-exist").await.unwrap().is_empty());
}

// -------------------------------------------------------------------------
// MED-19 tests — KeyBackupData shape / size validation
// -------------------------------------------------------------------------

use synapse_common::MatrixErrorCode;

fn valid_key_backup_data() -> serde_json::Value {
    serde_json::json!({
        "first_message_index": 0,
        "forwarded_count": 1,
        "is_verified": true,
        "session_data": {"ephemeral": "e", "ciphertext": "c", "mac": "m"}
    })
}

#[test]
fn test_med19_accepts_spec_key_backup_data() {
    let result = KeyBackupService::validate_key_backup_data("!room:example.com", "session-1", &valid_key_backup_data());
    assert!(result.is_ok(), "spec-shaped KeyBackupData must be accepted");
}

#[test]
fn test_med19_accepts_string_session_data() {
    let data = serde_json::json!({
        "first_message_index": 0,
        "forwarded_count": 0,
        "is_verified": false,
        "session_data": "ciphertext-blob"
    });
    assert!(KeyBackupService::validate_key_backup_data("!room:example.com", "session-1", &data).is_ok());
}

#[test]
fn test_med19_rejects_missing_or_empty_session_data() {
    let mut missing = valid_key_backup_data();
    missing.as_object_mut().unwrap().remove("session_data");
    let err = KeyBackupService::validate_key_backup_data("!room:example.com", "session-1", &missing).unwrap_err();
    assert!(err.code_is(MatrixErrorCode::BadJson));

    let mut empty = valid_key_backup_data();
    empty["session_data"] = serde_json::json!({});
    let err = KeyBackupService::validate_key_backup_data("!room:example.com", "session-1", &empty).unwrap_err();
    assert!(err.code_is(MatrixErrorCode::BadJson));
}

#[test]
fn test_med19_rejects_wrong_field_types() {
    let mut bad_index = valid_key_backup_data();
    bad_index["first_message_index"] = serde_json::json!("0");
    let err = KeyBackupService::validate_key_backup_data("!room:example.com", "session-1", &bad_index).unwrap_err();
    assert!(err.code_is(MatrixErrorCode::BadJson));

    let mut negative = valid_key_backup_data();
    negative["forwarded_count"] = serde_json::json!(-1);
    let err = KeyBackupService::validate_key_backup_data("!room:example.com", "session-1", &negative).unwrap_err();
    assert!(err.code_is(MatrixErrorCode::BadJson));

    let mut bad_verified = valid_key_backup_data();
    bad_verified["is_verified"] = serde_json::json!("true");
    let err = KeyBackupService::validate_key_backup_data("!room:example.com", "session-1", &bad_verified).unwrap_err();
    assert!(err.code_is(MatrixErrorCode::BadJson));

    let mut bad_session = valid_key_backup_data();
    bad_session["session_data"] = serde_json::json!(42);
    let err = KeyBackupService::validate_key_backup_data("!room:example.com", "session-1", &bad_session).unwrap_err();
    assert!(err.code_is(MatrixErrorCode::BadJson));

    let err = KeyBackupService::validate_key_backup_data("!room:example.com", "session-1", &serde_json::json!("str"))
        .unwrap_err();
    assert!(err.code_is(MatrixErrorCode::BadJson));
}

#[test]
fn test_med19_rejects_oversized_session_data() {
    let mut data = valid_key_backup_data();
    data["session_data"] = serde_json::json!({"ciphertext": "x".repeat(MAX_BACKUP_SESSION_DATA_BYTES)});
    let err = KeyBackupService::validate_key_backup_data("!room:example.com", "session-1", &data).unwrap_err();
    assert!(err.code_is(MatrixErrorCode::TooLarge));
}

#[test]
fn test_med19_rejects_overlong_ids() {
    let long_id = "x".repeat(MAX_BACKUP_ID_BYTES + 1);
    let err = KeyBackupService::validate_key_backup_data(&long_id, "session-1", &valid_key_backup_data()).unwrap_err();
    assert!(err.code_is(MatrixErrorCode::BadJson));

    let err = KeyBackupService::validate_key_backup_data("!room:example.com", &long_id, &valid_key_backup_data())
        .unwrap_err();
    assert!(err.code_is(MatrixErrorCode::BadJson));

    let err = KeyBackupService::validate_key_backup_data("", "session-1", &valid_key_backup_data()).unwrap_err();
    assert!(err.code_is(MatrixErrorCode::BadJson));
}

#[test]
fn test_med19_enforces_version_key_capacity() {
    assert!(KeyBackupService::ensure_backup_key_capacity(MAX_BACKUP_KEYS_PER_VERSION - 1, false).is_ok());
    assert!(KeyBackupService::ensure_backup_key_capacity(MAX_BACKUP_KEYS_PER_VERSION, true).is_ok());

    let err = KeyBackupService::ensure_backup_key_capacity(MAX_BACKUP_KEYS_PER_VERSION, false).unwrap_err();
    assert!(err.code_is(MatrixErrorCode::TooLarge));
}
