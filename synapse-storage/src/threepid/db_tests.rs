//! `ThreepidStorage` 的数据库集成测试（每测试独立 schema）。

use sqlx::PgPool;
use synapse_common::current_timestamp_millis;

use super::*;

/// Shared `public` is deliberately replaced by a per-test schema here:
/// `cleanup_expired_verifications()` is a schema-wide `DELETE FROM user_threepids`,
/// so a sibling test's still-valid fixture row could be removed before its assertion.
///
/// Eliminating the shared state removes the race instead of serialising around it
/// (AGENTS.md rule 7). The guard is returned with the pool so the schema outlives
/// the whole test — dropping it early spawns a background `DROP SCHEMA`.
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, PgPool) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = (*isolated.pool()).clone();
    (isolated, pool)
}

async fn ensure_test_user(pool: &PgPool, user_id: &str) {
    let now = current_timestamp_millis();
    let username = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or("testuser");
    sqlx::query(
        r#"INSERT INTO users (user_id, username, created_ts)
               VALUES ($1, $2, $3)
               ON CONFLICT (user_id) DO NOTHING"#,
    )
    .bind(user_id)
    .bind(username)
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test user");
}

#[tokio::test]
async fn test_add_threepid() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@add_{uuid}:test.com");
    let address = format!("add_{uuid}@test.com");

    // Cleanup at start
    let _ = storage.remove_threepid(&user_id, "email", &address).await;

    ensure_test_user(&pool, &user_id).await;

    let request = CreateThreepidRequest {
        user_id: user_id.clone(),
        medium: "email".to_string(),
        address: address.clone(),
        verification_token: None,
        verification_expires_at: None,
    };

    let result = storage.add_threepid(request).await.expect("add_threepid should succeed");

    assert!(result.id > 0);
    assert_eq!(result.user_id, user_id);
    assert_eq!(result.medium, "email");
    assert_eq!(result.address, address);
    assert!(!result.is_verified);
    assert!(result.added_ts > 0);

    // Cleanup at end
    let _ = storage.remove_threepid(&user_id, "email", &address).await;
}

#[tokio::test]
async fn test_get_threepid_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@getf_{uuid}:test.com");
    let address = format!("getf_{uuid}@test.com");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
    ensure_test_user(&pool, &user_id).await;

    storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: address.clone(),
            verification_token: None,
            verification_expires_at: None,
        })
        .await
        .expect("add should succeed");

    let found = storage.get_threepid(&user_id, "email", &address).await.expect("get_threepid should succeed");

    assert!(found.is_some(), "threepid should be found");
    let threepid = found.unwrap();
    assert_eq!(threepid.user_id, user_id);
    assert_eq!(threepid.medium, "email");
    assert_eq!(threepid.address, address);

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
}

#[tokio::test]
async fn test_get_threepid_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@nofind_{uuid}:test.com");

    ensure_test_user(&pool, &user_id).await;

    let result = storage
        .get_threepid(&user_id, "email", &format!("nofind_{uuid}@test.com"))
        .await
        .expect("get_threepid should succeed");

    assert!(result.is_none(), "nonexistent threepid should return None");
}

#[tokio::test]
async fn test_get_threepids_by_user() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@list_{uuid}:test.com");
    let addr1 = format!("list1_{uuid}@test.com");
    let addr2 = format!("list2_{uuid}@test.com");

    // Cleanup
    let _ = storage.remove_threepid(&user_id, "email", &addr1).await;
    let _ = storage.remove_threepid(&user_id, "email", &addr2).await;
    ensure_test_user(&pool, &user_id).await;

    storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: addr1.clone(),
            verification_token: None,
            verification_expires_at: None,
        })
        .await
        .expect("add 1 should succeed");

    storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: addr2.clone(),
            verification_token: None,
            verification_expires_at: None,
        })
        .await
        .expect("add 2 should succeed");

    let threepids = storage.get_threepids_by_user(&user_id).await.expect("get_threepids_by_user should succeed");

    assert!(threepids.len() >= 2, "expected at least 2 threepids, got {}", threepids.len());
    for t in &threepids {
        assert_eq!(t.user_id, user_id);
    }

    let _ = storage.remove_threepid(&user_id, "email", &addr1).await;
    let _ = storage.remove_threepid(&user_id, "email", &addr2).await;
}

#[tokio::test]
async fn test_get_threepid_by_address() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@addr_{uuid}:test.com");
    let address = format!("addr_{uuid}@test.com");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
    ensure_test_user(&pool, &user_id).await;

    storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: address.clone(),
            verification_token: None,
            verification_expires_at: None,
        })
        .await
        .expect("add should succeed");

    let found =
        storage.get_threepid_by_address("email", &address).await.expect("get_threepid_by_address should succeed");

    assert!(found.is_some(), "threepid should be found by address");
    assert_eq!(found.unwrap().address, address);

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
}

#[tokio::test]
async fn test_verify_threepid() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@verify_{uuid}:test.com");
    let address = format!("verify_{uuid}@test.com");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
    ensure_test_user(&pool, &user_id).await;

    storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: address.clone(),
            verification_token: None,
            verification_expires_at: None,
        })
        .await
        .expect("add should succeed");

    let verified = storage.verify_threepid(&user_id, "email", &address).await.expect("verify_threepid should succeed");

    assert!(verified, "verify should return true");

    let found = storage
        .get_threepid(&user_id, "email", &address)
        .await
        .expect("get should succeed")
        .expect("threepid should exist");

    assert!(found.is_verified, "threepid should be verified");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
}

#[tokio::test]
async fn test_remove_threepid() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@remove_{uuid}:test.com");
    let address = format!("remove_{uuid}@test.com");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
    ensure_test_user(&pool, &user_id).await;

    storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: address.clone(),
            verification_token: None,
            verification_expires_at: None,
        })
        .await
        .expect("add should succeed");

    let removed = storage.remove_threepid(&user_id, "email", &address).await.expect("remove_threepid should succeed");

    assert!(removed, "remove should return true");

    let found = storage.get_threepid(&user_id, "email", &address).await.expect("get should succeed");

    assert!(found.is_none(), "threepid should be gone after removal");
}

#[tokio::test]
async fn test_add_verified_threepid() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@addv_{uuid}:test.com");
    let address = format!("addv_{uuid}@test.com");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
    ensure_test_user(&pool, &user_id).await;

    let now = current_timestamp_millis();
    let rows = storage
        .add_verified_threepid(&user_id, "email", &address, now, now)
        .await
        .expect("add_verified_threepid should succeed");

    assert_eq!(rows, 1, "should insert one row");

    let found = storage
        .get_threepid_by_address("email", &address)
        .await
        .expect("get should succeed")
        .expect("threepid should exist");

    assert!(found.is_verified, "threepid should be verified");
    assert_eq!(found.validated_at, Some(now));

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
}

#[tokio::test]
async fn test_get_verified_threepid_by_address() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@gvaddr_{uuid}:test.com");
    let verified_addr = format!("gv_verified_{uuid}@test.com");
    let unverified_addr = format!("gv_unverified_{uuid}@test.com");

    // Cleanup
    let _ = storage.remove_threepid(&user_id, "email", &verified_addr).await;
    let _ = storage.remove_threepid(&user_id, "email", &unverified_addr).await;
    ensure_test_user(&pool, &user_id).await;

    let now = current_timestamp_millis();

    // Add verified threepid
    storage
        .add_verified_threepid(&user_id, "email", &verified_addr, now, now)
        .await
        .expect("add verified should succeed");

    // Add unverified threepid
    storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: unverified_addr.clone(),
            verification_token: None,
            verification_expires_at: None,
        })
        .await
        .expect("add unverified should succeed");

    // Query only verified
    let verified =
        storage.get_verified_threepid_by_address("email", &verified_addr).await.expect("get verified should succeed");

    assert!(verified.is_some(), "verified threepid should be found by get_verified_threepid_by_address");

    // Unverified should not be found by verified-only query
    let not_found =
        storage.get_verified_threepid_by_address("email", &unverified_addr).await.expect("get verified should succeed");

    assert!(not_found.is_none(), "unverified threepid should not be found by get_verified_threepid_by_address");

    let _ = storage.remove_threepid(&user_id, "email", &verified_addr).await;
    let _ = storage.remove_threepid(&user_id, "email", &unverified_addr).await;
}

#[tokio::test]
async fn test_create_validation_session() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let session_id = format!("session_{uuid}");
    let address = format!("vsession_{uuid}@test.com");
    let now = current_timestamp_millis();
    let expires_at = now + 3_600_000;

    // Cleanup: delete any matching validation sessions
    let _ = sqlx::query("DELETE FROM threepid_validation_session WHERE session_id = $1")
        .bind(&session_id)
        .execute(&pool)
        .await;

    let id = storage
        .create_validation_session(
            &session_id,
            "email",
            &address,
            "test_client_secret",
            "test_token_value",
            None,
            now,
            expires_at,
        )
        .await
        .expect("create_validation_session should succeed");

    assert!(id > 0, "should return a valid session id");

    // Cleanup
    let _ = sqlx::query("DELETE FROM threepid_validation_session WHERE id = $1").bind(id).execute(&pool).await;
}

/// D-34: the pending list must contain the rows the production write path creates.
///
/// `add_threepid` inserts `validated_at IS NULL`; the old predicate
/// (`validated_at < added_ts`) is NULL for such rows, so the method returned nothing.
#[tokio::test]
async fn test_get_pending_threepids() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@pend_{uuid}:test.com");
    let address = format!("pend_{uuid}@test.com");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
    ensure_test_user(&pool, &user_id).await;

    // The real write path — no synthetic `validated_at`, no `is_verified` juggling.
    storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: address.clone(),
            verification_token: Some("pending_token".to_string()),
            verification_expires_at: None,
        })
        .await
        .expect("add_threepid should succeed");

    let pending = storage.get_pending_threepids(10).await.expect("get_pending_threepids should succeed");

    // Exact: `get_pending_threepids()` scans the whole table and `test_pool()` is now
    // per-test isolated (see above), so this is the only row it can return.
    assert_eq!(pending.len(), 1, "expected exactly 1 pending threepid, got {}", pending.len());
    assert_eq!(pending[0].address, address);
    assert!(pending[0].validated_at.is_none(), "a never-validated 3PID must be pending");
    assert!(!pending[0].is_verified, "add_threepid writes is_verified = FALSE");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
}

/// Negative case for D-34: a 3PID validated *after* it was added is not pending.
///
/// This is what the `validated_at IS NULL OR validated_at < added_ts` predicate has to
/// keep excluding — widening it to "any unverified row" would reintroduce them.
#[tokio::test]
async fn test_get_pending_threepids_excludes_validated_rows() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@done_{uuid}:test.com");
    let address = format!("done_{uuid}@test.com");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
    ensure_test_user(&pool, &user_id).await;

    // added_ts = 1000, validated_at = 2000 ⇒ validated after being added.
    storage.add_verified_threepid(&user_id, "email", &address, 2_000, 1_000).await.expect("add should succeed");

    let pending = storage.get_pending_threepids(10).await.expect("get_pending_threepids should succeed");
    assert!(pending.is_empty(), "a validated 3PID must not be listed as pending, got {pending:?}");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
}

#[tokio::test]
async fn test_cleanup_expired_verifications() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@cleanup_{uuid}:test.com");
    let address = format!("cleanup_{uuid}@test.com");

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
    ensure_test_user(&pool, &user_id).await;

    // Add a threepid with an expired verification_expires_at
    let past_time = current_timestamp_millis() - 3_600_000;
    storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: address.clone(),
            verification_token: Some("expired_token".to_string()),
            verification_expires_at: Some(past_time),
        })
        .await
        .expect("add should succeed");

    let cleaned = storage.cleanup_expired_verifications().await.expect("cleanup_expired_verifications should succeed");

    // Exact: per-test schema (see `test_pool`) — this test inserted the only expired,
    // unverified threepid in it, so no sibling can inflate or drain the count.
    assert_eq!(cleaned, 1, "should clean exactly the 1 expired verification, got {}", cleaned);

    // Verify threepid was removed
    let found = storage.get_threepid(&user_id, "email", &address).await.expect("get should succeed");

    assert!(found.is_none(), "expired threepid should be cleaned up");
}

#[tokio::test]
async fn test_verify_threepid_by_token() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@vbt_{uuid}:test.com");
    let address = format!("vbt_{uuid}@test.com");
    let token = format!("tok_{uuid}");
    let future_expires = current_timestamp_millis() + 3_600_000;

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
    ensure_test_user(&pool, &user_id).await;

    // Add threepid with verification token and future expiry
    storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: address.clone(),
            verification_token: Some(token.clone()),
            verification_expires_at: Some(future_expires),
        })
        .await
        .expect("add should succeed");

    let verified = storage.verify_threepid_by_token(&token).await.expect("verify_threepid_by_token should succeed");

    assert!(verified.is_some(), "verify_threepid_by_token should return the threepid");

    let threepid = verified.unwrap();
    assert!(threepid.is_verified, "threepid should now be verified");
    assert_eq!(threepid.user_id, user_id);

    let _ = storage.remove_threepid(&user_id, "email", &address).await;
}

#[tokio::test]
async fn test_threepid_round_trip() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreepidStorage::new(&pool);
    let uuid = uuid::Uuid::new_v4();
    let user_id = format!("@rt_{uuid}:test.com");
    let address = format!("rt_{uuid}@test.com");

    // Cleanup at start
    let _ = storage.remove_threepid(&user_id, "email", &address).await;
    ensure_test_user(&pool, &user_id).await;

    // 1. Add
    let added = storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: address.clone(),
            verification_token: None,
            verification_expires_at: None,
        })
        .await
        .expect("add should succeed");

    assert!(added.id > 0);
    assert!(!added.is_verified);

    // 2. Get
    let found = storage
        .get_threepid(&user_id, "email", &address)
        .await
        .expect("get should succeed")
        .expect("threepid should exist");

    assert_eq!(found.id, added.id);
    assert_eq!(found.user_id, user_id);

    // 3. Verify
    let verified = storage.verify_threepid(&user_id, "email", &address).await.expect("verify should succeed");

    assert!(verified);

    let after_verify = storage
        .get_threepid(&user_id, "email", &address)
        .await
        .expect("get should succeed")
        .expect("threepid should still exist");

    assert!(after_verify.is_verified, "should be verified");
    assert!(after_verify.validated_at.is_some());

    // 4. Remove
    let removed = storage.remove_threepid(&user_id, "email", &address).await.expect("remove should succeed");

    assert!(removed);

    let after_remove = storage.get_threepid(&user_id, "email", &address).await.expect("get should succeed");

    assert!(after_remove.is_none(), "threepid should be removed after full lifecycle");
}
