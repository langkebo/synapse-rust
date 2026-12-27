#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! `auth_secrets.token_signing` 应急轮换与过期 Token 绑定清理的存储层契约。

use std::sync::atomic::{AtomicU64, Ordering};

use synapse_storage::token_signing_state::{TokenSigningStateStorage, TOKEN_SIGNING_ACTIVE_KID_META_KEY};
use synapse_storage::ClientAccessStorage;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

async fn seed_user_device(pool: &sqlx::PgPool, prefix: &str) -> (String, String) {
    let unique = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let user_id = format!("@{prefix}_{unique}:localhost");
    let device_id = format!("DEV_{prefix}_{unique}");
    crate::ensure_test_device(pool, &user_id, &device_id).await;
    (user_id, device_id)
}

async fn seed_access_token(
    pool: &sqlx::PgPool,
    user_id: &str,
    device_id: &str,
    token_hash: &str,
    expires_at: i64,
    is_revoked: bool,
) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT INTO access_tokens (token_hash, user_id, device_id, created_ts, expires_at, is_revoked) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(token_hash)
    .bind(user_id)
    .bind(device_id)
    .bind(now_ms)
    .bind(expires_at)
    .bind(is_revoked)
    .execute(pool)
    .await
    .expect("seed access token");
}

async fn seed_refresh_token(
    pool: &sqlx::PgPool,
    user_id: &str,
    device_id: &str,
    token_hash: &str,
    expires_at: i64,
    is_revoked: bool,
) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT INTO refresh_tokens (token_hash, user_id, device_id, created_ts, expires_at, is_revoked) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(token_hash)
    .bind(user_id)
    .bind(device_id)
    .bind(now_ms)
    .bind(expires_at)
    .bind(is_revoked)
    .execute(pool)
    .await
    .expect("seed refresh token");
}

#[tokio::test]
async fn normal_rotation_keeps_sessions_and_emergency_rotation_revokes_all() {
    let pool = crate::require_test_pool().await;
    let (user_id, device_id) = seed_user_device(&pool, "rotate").await;
    let storage = ClientAccessStorage::new((*pool).clone());
    let state = TokenSigningStateStorage::new((*pool).clone());
    let now_ms = chrono::Utc::now().timestamp_millis();

    let access_hash = format!("access_hash_{user_id}");
    let refresh_hash = format!("refresh_hash_{user_id}");
    let one_hour_later = now_ms + 3_600_000;
    seed_access_token(&pool, &user_id, &device_id, &access_hash, one_hour_later, false).await;
    seed_refresh_token(&pool, &user_id, &device_id, &refresh_hash, one_hour_later, false).await;

    let binding_access = format!("bind_access_{user_id}");
    let binding_refresh = format!("bind_refresh_{user_id}");
    storage
        .bind_token(
            &binding_access,
            "inst-rotate",
            "key-rotate",
            "access",
            Some("kid-old"),
            &access_hash,
            &user_id,
            &device_id,
        )
        .await
        .expect("bind access");
    storage
        .bind_token(
            &binding_refresh,
            "inst-rotate",
            "key-rotate",
            "refresh",
            Some("kid-old"),
            &refresh_hash,
            &user_id,
            &device_id,
        )
        .await
        .expect("bind refresh");

    // 首次记录 active kid：不触发吊销。
    let first = state
        .reconcile_active_kid("kid-old", &["kid-old".to_string()], now_ms)
        .await
        .expect("record initial active kid");
    assert!(!first.emergency_rotation);
    assert_eq!(first.previous_active_kid, None);

    // 正常轮换：旧 kid 仍在密钥环，只更新记录，不吊销会话/绑定。
    let normal = state
        .reconcile_active_kid("kid-new", &["kid-old".to_string(), "kid-new".to_string()], now_ms + 1)
        .await
        .expect("normal rotation");
    assert_eq!(normal.previous_active_kid.as_deref(), Some("kid-old"));
    assert!(!normal.emergency_rotation);
    assert!(
        storage.find_binding(&binding_access).await.expect("find binding").is_some(),
        "normal rotation must not delete bindings"
    );

    // 应急轮换：旧 active kid 已从密钥环移除，吊销全部会话与绑定。
    let emergency = state
        .reconcile_active_kid("kid-next", &["kid-next".to_string()], now_ms + 2)
        .await
        .expect("emergency rotation");
    assert_eq!(emergency.previous_active_kid.as_deref(), Some("kid-new"));
    assert!(emergency.emergency_rotation);
    assert_eq!(emergency.deleted_bindings, 2);
    assert_eq!(emergency.deleted_access_tokens, 1);
    assert_eq!(emergency.revoked_refresh_tokens, 1);
    assert!(emergency.binding_hashes.contains(&binding_access));
    assert!(emergency.binding_hashes.contains(&binding_refresh));
    assert!(emergency.revocation_hashes.contains(&access_hash));
    assert!(emergency.revocation_hashes.contains(&refresh_hash));
    assert_eq!(emergency.installation_key_ids, vec!["key-rotate".to_string()]);
    assert!(emergency.affected_user_ids.contains(&user_id));

    assert!(storage.find_binding(&binding_access).await.expect("find binding").is_none());
    assert!(storage.find_binding(&binding_refresh).await.expect("find binding").is_none());
    let remaining_access: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM access_tokens").fetch_one(&*pool).await.expect("count access tokens");
    assert_eq!(remaining_access, 0, "emergency rotation must delete all access tokens");
    let (is_revoked, revoked_reason): (bool, Option<String>) =
        sqlx::query_as("SELECT is_revoked, revoked_reason FROM refresh_tokens WHERE token_hash = $1")
            .bind(&refresh_hash)
            .fetch_one(&*pool)
            .await
            .expect("load refresh token");
    assert!(is_revoked, "emergency rotation must revoke all refresh tokens");
    assert_eq!(revoked_reason.as_deref(), Some("token_signing_emergency_rotation"));
    let recorded_kid: String = sqlx::query_scalar("SELECT value FROM db_metadata WHERE key = $1")
        .bind(TOKEN_SIGNING_ACTIVE_KID_META_KEY)
        .fetch_one(&*pool)
        .await
        .expect("load recorded active kid");
    assert_eq!(recorded_kid, "kid-next");

    // 重复对账（幂等）：记录已是最新 active kid，不再触发吊销。
    let repeated = state
        .reconcile_active_kid("kid-next", &["kid-next".to_string()], now_ms + 3)
        .await
        .expect("idempotent reconcile");
    assert!(!repeated.emergency_rotation);
    assert_eq!(repeated.previous_active_kid, None);
}

#[tokio::test]
async fn cleanup_expired_bindings_removes_stale_rows_and_keeps_live_ones() {
    let pool = crate::require_test_pool().await;
    let (user_id, device_id) = seed_user_device(&pool, "cleanup").await;
    let storage = ClientAccessStorage::new((*pool).clone());
    let now_ms = chrono::Utc::now().timestamp_millis();

    let expired_hash = format!("expired_{user_id}");
    let revoked_hash = format!("revoked_{user_id}");
    let active_access_hash = format!("active_access_{user_id}");
    let active_refresh_hash = format!("active_refresh_{user_id}");
    seed_access_token(&pool, &user_id, &device_id, &expired_hash, now_ms - 60_000, false).await;
    seed_access_token(&pool, &user_id, &device_id, &revoked_hash, now_ms + 3_600_000, true).await;
    seed_access_token(&pool, &user_id, &device_id, &active_access_hash, now_ms + 3_600_000, false).await;
    seed_refresh_token(&pool, &user_id, &device_id, &active_refresh_hash, now_ms + 3_600_000, false).await;

    let binding_expired = format!("bind_expired_{user_id}");
    let binding_revoked = format!("bind_revoked_{user_id}");
    let binding_active_access = format!("bind_active_access_{user_id}");
    let binding_active_refresh = format!("bind_active_refresh_{user_id}");
    let binding_legacy_old = format!("bind_legacy_old_{user_id}");
    let binding_legacy_recent = format!("bind_legacy_recent_{user_id}");
    storage
        .bind_token(&binding_expired, "inst-c", "key-c", "access", Some("kid"), &expired_hash, &user_id, &device_id)
        .await
        .expect("bind expired");
    storage
        .bind_token(&binding_revoked, "inst-c", "key-c", "access", Some("kid"), &revoked_hash, &user_id, &device_id)
        .await
        .expect("bind revoked");
    storage
        .bind_token(
            &binding_active_access,
            "inst-c",
            "key-c",
            "access",
            Some("kid"),
            &active_access_hash,
            &user_id,
            &device_id,
        )
        .await
        .expect("bind active access");
    storage
        .bind_token(
            &binding_active_refresh,
            "inst-c",
            "key-c",
            "refresh",
            Some("kid"),
            &active_refresh_hash,
            &user_id,
            &device_id,
        )
        .await
        .expect("bind active refresh");
    for (token_hash, age_hours) in [(&binding_legacy_old, 2_i64), (&binding_legacy_recent, 0_i64)] {
        sqlx::query(
            "INSERT INTO token_client_bindings (token_hash, install_id, key_id, token_kind, created_at) \
             VALUES ($1, 'inst-c', 'key-c', 'access', NOW() - ($2::BIGINT * INTERVAL '1 hour'))",
        )
        .bind(token_hash)
        .bind(age_hours)
        .execute(&*pool)
        .await
        .expect("seed legacy binding");
    }

    let deleted = storage.cleanup_expired_bindings(now_ms, 3600).await.expect("cleanup expired bindings");
    assert_eq!(deleted, 3, "expired/revoked access bindings and stale legacy binding must be removed");
    assert!(storage.find_binding(&binding_expired).await.expect("find").is_none());
    assert!(storage.find_binding(&binding_revoked).await.expect("find").is_none());
    assert!(storage.find_binding(&binding_legacy_old).await.expect("find").is_none());
    assert!(storage.find_binding(&binding_active_access).await.expect("find").is_some());
    assert!(storage.find_binding(&binding_active_refresh).await.expect("find").is_some());
    assert!(storage.find_binding(&binding_legacy_recent).await.expect("find").is_some());
}
