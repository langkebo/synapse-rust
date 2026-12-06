use super::*;
use synapse_cache::CacheConfig;
use uuid::Uuid;

fn create_test_cache() -> Arc<CacheManager> {
    Arc::new(CacheManager::new(&CacheConfig::default()))
}

async fn create_test_pool() -> Option<Arc<PgPool>> {
    let db_url = crate::test_database_url();
    let pool = sqlx::PgPool::connect(&db_url).await.ok()?;
    Some(Arc::new(pool))
}

async fn ensure_feature_flag_tables(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
            CREATE TABLE IF NOT EXISTS feature_flags (
                flag_key TEXT PRIMARY KEY,
                target_scope TEXT NOT NULL,
                rollout_percent INTEGER NOT NULL,
                expires_at BIGINT NULL,
                reason TEXT NOT NULL,
                status TEXT NOT NULL,
                created_by TEXT NOT NULL,
                created_ts BIGINT NOT NULL,
                updated_ts BIGINT NOT NULL
            )
            "#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
            CREATE TABLE IF NOT EXISTS feature_flag_targets (
                id BIGSERIAL PRIMARY KEY,
                flag_key TEXT NOT NULL REFERENCES feature_flags(flag_key) ON DELETE CASCADE,
                subject_type TEXT NOT NULL,
                subject_id TEXT NOT NULL,
                created_ts BIGINT NOT NULL
            )
            "#,
    )
    .execute(pool)
    .await?;

    Ok(())
}

async fn cleanup_test_flags(pool: &PgPool, key_prefix: &str) -> Result<(), sqlx::Error> {
    let like_pattern = format!("{key_prefix}%");
    sqlx::query("DELETE FROM feature_flag_targets WHERE flag_key LIKE $1").bind(&like_pattern).execute(pool).await?;
    sqlx::query("DELETE FROM feature_flags WHERE flag_key LIKE $1").bind(&like_pattern).execute(pool).await?;
    Ok(())
}

#[test]
fn test_flag_list_cache_key_encodes_filters_and_cursor() {
    let filters = FeatureFlagFilters {
        target_scope: Some("tenant".to_string()),
        status: Some("active".to_string()),
        limit: 25,
        cursor_updated_ts: Some(1_700_000_000_000),
        cursor_flag_key: Some("beta.rollout".to_string()),
    };

    assert_eq!(
        FeatureFlagStorage::flag_list_cache_key(&filters),
        "feature_flag:list:v1:tenant:active:25:1700000000000:beta.rollout"
    );
}

#[tokio::test]
async fn test_list_flags_cache_is_invalidated_after_update() {
    let Some(pool) = create_test_pool().await else {
        return;
    };
    ensure_feature_flag_tables(&pool).await.unwrap();

    let cache = create_test_cache();
    let storage = FeatureFlagStorage::new(&pool, cache.clone());
    let test_scope = format!("test-scope-{}", Uuid::new_v4().simple());
    let flag_key_prefix = format!("ff-cache-test-{}", Uuid::new_v4().simple());
    let flag_key_a = format!("{flag_key_prefix}-a");
    let flag_key_b = format!("{flag_key_prefix}-b");
    let created_ts = 1_700_000_000_000_i64;

    cleanup_test_flags(&pool, &flag_key_prefix).await.unwrap();

    storage
        .create_flag(
            &CreateFeatureFlagRequest {
                flag_key: flag_key_a.clone(),
                target_scope: test_scope.clone(),
                rollout_percent: 10,
                expires_at: None,
                reason: "test cache invalidation".to_string(),
                status: Some("draft".to_string()),
                targets: vec![FeatureFlagTargetInput {
                    subject_type: "user".to_string(),
                    subject_id: "@alice:test".to_string(),
                }],
            },
            "@tester:test",
            created_ts,
        )
        .await
        .unwrap();

    storage
        .create_flag(
            &CreateFeatureFlagRequest {
                flag_key: flag_key_b.clone(),
                target_scope: test_scope.clone(),
                rollout_percent: 20,
                expires_at: None,
                reason: "test cache invalidation".to_string(),
                status: Some("draft".to_string()),
                targets: vec![FeatureFlagTargetInput {
                    subject_type: "user".to_string(),
                    subject_id: "@bob:test".to_string(),
                }],
            },
            "@tester:test",
            created_ts + 1,
        )
        .await
        .unwrap();

    let filters = FeatureFlagFilters {
        target_scope: Some(test_scope.clone()),
        status: Some("draft".to_string()),
        limit: 10,
        cursor_updated_ts: None,
        cursor_flag_key: None,
    };
    let cache_key = FeatureFlagStorage::flag_list_cache_key(&filters);

    assert!(cache.get_local_raw(&cache_key).is_none());

    let (flags, total) = storage.list_flags(&filters).await.unwrap();
    assert_eq!(total, 2);
    assert_eq!(flags.len(), 2);
    assert!(cache.get_local_raw(&cache_key).is_some());

    storage
        .update_flag(
            &flag_key_a,
            &UpdateFeatureFlagRequest { status: Some("active".to_string()), ..Default::default() },
            created_ts + 2,
        )
        .await
        .unwrap()
        .unwrap();

    assert!(cache.get_local_raw(&cache_key).is_none());

    let (flags_after_update, total_after_update) = storage.list_flags(&filters).await.unwrap();
    assert_eq!(total_after_update, 1);
    assert_eq!(flags_after_update.len(), 1);
    assert_eq!(flags_after_update[0].flag_key, flag_key_b);
    assert!(cache.get_local_raw(&cache_key).is_some());

    cleanup_test_flags(&pool, &flag_key_prefix).await.unwrap();
}
