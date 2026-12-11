use super::*;

#[tokio::test]
async fn test_db_create_and_get_family() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let family_id = format!("family_{suffix}");
    let user_id = format!("@user_{suffix}:localhost");

    let family = storage.create_family(&family_id, &user_id, Some("dev_1")).await.expect("Failed to create family");
    assert!(family.id > 0);
    assert_eq!(family.family_id, family_id);
    assert_eq!(family.user_id, user_id);
    assert_eq!(family.device_id.as_deref(), Some("dev_1"));
    assert_eq!(family.refresh_count, 0);
    assert!(!family.is_compromised);

    let found = storage.get_family(&family_id).await.expect("Failed to get family");
    assert!(found.is_some());
    assert_eq!(found.unwrap().id, family.id);

    let missing = storage.get_family("nonexistent_family").await.expect("Failed to get family");
    assert!(missing.is_none());
}

#[tokio::test]
async fn test_db_mark_family_compromised() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let family_id = format!("family_{suffix}");
    let user_id = format!("@user_{suffix}:localhost");

    storage.create_family(&family_id, &user_id, None).await.expect("Failed to create family");
    storage.mark_family_compromised(&family_id).await.expect("Failed to mark compromised");

    let after = storage.get_family(&family_id).await.expect("Failed to get family").unwrap();
    assert!(after.is_compromised);
    assert!(after.compromised_ts.is_some());
}

#[tokio::test]
async fn test_db_record_rotation_and_get_rotations() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let family_id = format!("family_{suffix}");
    let user_id = format!("@user_{suffix}:localhost");

    storage.create_family(&family_id, &user_id, None).await.expect("Failed to create family");

    storage
        .record_rotation(&family_id, Some("old_hash_1"), "new_hash_1", "refresh")
        .await
        .expect("Failed to record rotation 1");
    storage
        .record_rotation(&family_id, Some("new_hash_1"), "new_hash_2", "refresh")
        .await
        .expect("Failed to record rotation 2");

    let rotations = storage.get_rotations(&family_id).await.expect("Failed to get rotations");
    assert_eq!(rotations.len(), 2);
    // ORDER BY rotated_ts DESC — most recent first
    assert_eq!(rotations[0].new_token_hash, "new_hash_2");
    assert_eq!(rotations[1].new_token_hash, "new_hash_1");

    // Verify family was updated
    let family = storage.get_family(&family_id).await.expect("Failed to get family").unwrap();
    assert_eq!(family.refresh_count, 2);
    assert!(family.last_refresh_ts.is_some());
}

/// `rotated_ts` 是**毫秒**时间戳（`current_timestamp_millis()`），同一毫秒内的两次
/// 轮换会并列。`get_rotations` 的契约是"最近的在前"，所以并列时必须有**确定性**的
/// 决胜键，否则 PostgreSQL 可以按任意顺序返回（小表顺序扫描下通常就是插入顺序 ⇒
/// 恰好把最旧的排在前面）。
///
/// 不是理论问题：2026-09-22 按 CI 口径跑覆盖率时
/// `test_db_record_rotation_and_get_rotations` 实测失败
/// （`left: "new_hash_1" right: "new_hash_2"`），根因就是并列 + 缺决胜键；
/// 修法是 `ORDER BY rotated_ts DESC, id DESC`（`id` 是 BIGSERIAL，单调）。
/// 本测试**刻意构造并列**（两次插入显式写同一个 `rotated_ts`），
/// 因此在"有/无决胜键"之间是确定性的红/绿，而不是靠时序运气。
#[tokio::test]
async fn test_db_get_rotations_breaks_ties_on_the_same_millisecond_by_id() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let family_id = format!("family_{suffix}");
    let user_id = format!("@user_{suffix}:localhost");
    storage.create_family(&family_id, &user_id, None).await.expect("Failed to create family");

    let tied_ts = current_timestamp_millis();
    for (old, new) in [("old_hash_1", "new_hash_1"), ("new_hash_1", "new_hash_2")] {
        // 用**动态**查询而不是 `query!`：夹具要显式写同一个 `rotated_ts` 来构造并列，
        // 而 `#[cfg(test)]` 里的查询宏在 `cargo sqlx prepare --workspace`（默认 target 集）
        // 里不会被收集 —— 那会让 `SQLX_OFFLINE=true ... --all-targets` 直接报
        // `no cached data for this query`（实测）。代价是动态 SQL 棘轮 +1，
        // 已在 `scripts/ci/sqlx_dynamic_ratio_baseline` 逐条登记。
        sqlx::query(
            "INSERT INTO refresh_token_rotations \
                 (family_id, old_token_hash, new_token_hash, rotated_ts, rotation_reason) \
                 VALUES ($1, $2, $3, $4, 'refresh')",
        )
        .bind(&family_id)
        .bind(old)
        .bind(new)
        .bind(tied_ts)
        .execute(&*pool)
        .await
        .expect("insert a tied rotation");
    }

    let rows = storage.get_rotations(&family_id).await.expect("Failed to get rotations");
    assert_eq!(rows.len(), 2, "both tied rotations must come back");
    assert!(
        rows[0].rotated_ts == rows[1].rotated_ts,
        "precondition: the two rows must be tied on rotated_ts ({} vs {})",
        rows[0].rotated_ts,
        rows[1].rotated_ts
    );
    assert_eq!(rows[0].new_token_hash, "new_hash_2", "并列时必须以 id DESC 决胜（后插入的在前），否则返回顺序不确定");
    assert_eq!(rows[1].new_token_hash, "new_hash_1");
    assert!(rows[0].id > rows[1].id, "the tie-break must be monotonic in id");
}

/// CONC-02: `rotate_token_atomic` must revoke the old token, insert the new
/// one, and record the rotation in a single transaction, so the three
/// effects can never be observed partially applied.
#[tokio::test]
async fn test_db_rotate_token_atomic_rotates_and_records() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let family_id = format!("family_{suffix}");
    let future_ts = current_timestamp_millis() + 3_600_000;

    storage.create_family(&family_id, &user_id, None).await.expect("Failed to create family");
    let old = storage
        .create_token(make_create_request(suffix, &user_id, future_ts))
        .await
        .expect("Failed to create old token");
    let old_hash = old.token_hash.clone();

    let mut new_req = make_create_request(suffix, &user_id, future_ts);
    new_req.token_hash = format!("rotated_hash_{suffix}");
    let new_hash = new_req.token_hash.clone();

    let rotated = storage
        .rotate_token_atomic(&old_hash, "Rotated", new_req, &family_id, "refresh")
        .await
        .expect("rotate_token_atomic should succeed");

    let new_token = rotated.expect("CAS on an active token must win");
    assert_eq!(new_token.token_hash, new_hash);
    assert!(!new_token.is_revoked);

    // The old token is revoked with the supplied reason.
    let old_after =
        storage.get_token(&old_hash).await.expect("Failed to get old token").expect("old token row must still exist");
    assert!(old_after.is_revoked);
    assert_eq!(old_after.revoked_reason.as_deref(), Some("Rotated"));

    // The rotation log and the family counter advanced together.
    let rotations = storage.get_rotations(&family_id).await.expect("Failed to get rotations");
    assert_eq!(rotations.len(), 1);
    assert_eq!(rotations[0].old_token_hash.as_deref(), Some(old_hash.as_str()));
    assert_eq!(rotations[0].new_token_hash, new_hash);

    let family = storage.get_family(&family_id).await.expect("Failed to get family").unwrap();
    assert_eq!(family.refresh_count, 1, "the family counter must advance with the rotation row");
    assert!(family.last_refresh_ts.is_some());
}

/// CONC-02: when the old token is already revoked (CAS miss) — or does not
/// exist at all — `rotate_token_atomic` writes nothing and returns `None`.
#[tokio::test]
async fn test_db_rotate_token_atomic_cas_miss_writes_nothing() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let family_id = format!("family_{suffix}");
    let future_ts = current_timestamp_millis() + 3_600_000;

    storage.create_family(&family_id, &user_id, None).await.expect("Failed to create family");
    let old = storage
        .create_token(make_create_request(suffix, &user_id, future_ts))
        .await
        .expect("Failed to create old token");

    let mut new_req = make_create_request(suffix, &user_id, future_ts);
    new_req.token_hash = format!("rotated_hash_{suffix}");
    let new_hash = new_req.token_hash.clone();

    // Pre-revoke the old token so the CAS (`is_revoked = FALSE`) must lose.
    storage.revoke_token(&old.token_hash, "user_logout").await.expect("Failed to pre-revoke");

    let miss = storage
        .rotate_token_atomic(&old.token_hash, "Rotated", new_req, &family_id, "refresh")
        .await
        .expect("rotate_token_atomic should succeed");
    assert!(miss.is_none(), "CAS on an already-revoked token must lose");

    // Nothing was written: no new token, no rotation row, no family bump,
    // and the original revoke reason is untouched.
    assert!(storage.get_token(&new_hash).await.expect("Failed to get new token").is_none());
    assert!(storage.get_rotations(&family_id).await.expect("Failed to get rotations").is_empty());
    let family = storage.get_family(&family_id).await.expect("Failed to get family").unwrap();
    assert_eq!(family.refresh_count, 0, "a losing CAS must not advance the family counter");
    let old_after = storage.get_token(&old.token_hash).await.expect("Failed to get old token").unwrap();
    assert_eq!(old_after.revoked_reason.as_deref(), Some("user_logout"));

    // A token that never existed is also a no-op.
    let mut unknown_req = make_create_request(suffix, &user_id, future_ts);
    unknown_req.token_hash = format!("unknown_hash_{suffix}");
    let unknown = storage
        .rotate_token_atomic("nonexistent_hash", "Rotated", unknown_req, &family_id, "refresh")
        .await
        .expect("rotate_token_atomic should succeed");
    assert!(unknown.is_none(), "rotating an unknown token must be a no-op");
}
