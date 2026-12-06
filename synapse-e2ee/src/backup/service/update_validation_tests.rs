//! 4-R1：备份版本的 `public_key` 在创建后不可通过 PUT 替换。

use crate::backup::models::KeyBackup;
use crate::backup::service::KeyBackupService;

fn make_backup(public_key: &str) -> KeyBackup {
    KeyBackup {
        user_id: "@alice:example.com".to_string(),
        backup_id: "1".to_string(),
        version: 1,
        algorithm: "m.megolm_backup.v1".to_string(),
        auth_key: "old_auth_key".to_string(),
        mgmt_key: "stable_key".to_string(),
        backup_data: serde_json::json!({ "public_key": public_key, "signatures": {} }),
        etag: Some("abc123".to_string()),
    }
}

#[test]
fn rejects_public_key_replacement() {
    let current = make_backup("ORIGINAL_PUBLIC_KEY");
    let new_auth_data = serde_json::json!({
        "public_key": "ATTACKER_REPLACEMENT_KEY",
        "mgmt_key": "stable_key",
        "auth_key": "new_auth_key"
    });

    let err = KeyBackupService::validate_auth_data_update(&current, &new_auth_data)
        .expect_err("replacing public_key must be rejected");
    assert!(err.message.contains("public_key"), "error should name public_key: {}", err.message);
}

#[test]
fn allows_unchanged_public_key() {
    let current = make_backup("ORIGINAL_PUBLIC_KEY");
    let new_auth_data = serde_json::json!({
        "public_key": "ORIGINAL_PUBLIC_KEY",
        "mgmt_key": "stable_key",
        "auth_key": "rotated_auth_key"
    });

    KeyBackupService::validate_auth_data_update(&current, &new_auth_data)
        .expect("metadata rotation without changing public_key must be allowed");
}
