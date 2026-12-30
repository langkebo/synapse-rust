#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! SEC-02: 管理员 per-user TOTP 密钥读取与重放计数的存储层契约。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use synapse_rust::cache::{CacheConfig, CacheManager};
use synapse_storage::user::UserStorage;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

#[tokio::test]
async fn admin_totp_secret_round_trip_and_step_reuse_claim() {
    let pool = crate::require_test_pool().await;
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let storage = UserStorage::new(&pool, cache);

    let unique = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let user_id = format!("@admin_totp_{unique}:localhost");
    let username = format!("admin_totp_{unique}");
    storage.create_user(&user_id, &username, None, true).await.expect("create admin user");

    // 未登记个人密钥时必须读到 `None`，校验侧才会回落到共享密钥（存量兼容）。
    assert_eq!(storage.get_admin_totp_secret(&user_id).await.expect("read secret"), None);

    sqlx::query("UPDATE users SET admin_totp_secret = $1 WHERE user_id = $2")
        .bind("JBSWY3DPEHPK3PXP")
        .bind(&user_id)
        .execute(&*pool)
        .await
        .expect("register secret");

    assert_eq!(
        storage.get_admin_totp_secret(&user_id).await.expect("read secret").as_deref(),
        Some("JBSWY3DPEHPK3PXP")
    );

    // 重放保护：记录的时间步单调不减——首次成功，同一时间步允许复用（登录后
    // 敏感操作复用同一验证码），更早的步失败，更新的步成功。
    let step = 100_i64;
    assert!(storage.claim_admin_totp_step(&user_id, step).await.expect("claim"), "first use must pass");
    assert!(
        storage.claim_admin_totp_step(&user_id, step).await.expect("claim"),
        "reusing the current TOTP step within the same 30s window must pass"
    );
    assert!(
        !storage.claim_admin_totp_step(&user_id, step - 1).await.expect("claim"),
        "an older TOTP step (drift window) must be rejected after a newer one was used"
    );
    assert!(storage.claim_admin_totp_step(&user_id, step + 1).await.expect("claim"), "the next TOTP step must pass");
    assert!(
        storage.claim_admin_totp_step(&user_id, step + 1).await.expect("claim"),
        "the new step is reusable too"
    );

    sqlx::query("DELETE FROM users WHERE user_id = $1").bind(&user_id).execute(&*pool).await.expect("cleanup");
}
