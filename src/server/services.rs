use deadpool_redis::Pool as RedisPool;
use std::sync::Arc;

use crate::cache::{CacheConfig, CacheManager};
use crate::common::config::Config;
use synapse_common::task_queue::RedisTaskQueue;
use synapse_services::ServiceContainer;

/// See [`build_service_container`].
pub async fn build_service_container(
    pool: &Arc<sqlx::PgPool>,
    config: &Config,
) -> Result<(ServiceContainer, Arc<CacheManager>, Option<RedisPool>), Box<dyn std::error::Error>> {
    let mut task_queue: Option<Arc<RedisTaskQueue>> = None;
    let mut redis_pool_option: Option<RedisPool> = None;

    let cache = if config.redis.enabled {
        ::tracing::info!("Redis enabled. Connecting to: {}:{}", config.redis.host, config.redis.port);

        let conn_str = config.redis.connection_url();
        let redis_cfg = deadpool_redis::Config::from_url(&conn_str);
        let redis_pool = redis_cfg.create_pool(Some(deadpool_redis::Runtime::Tokio1))?;
        redis_pool_option = Some(redis_pool.clone());

        ::tracing::info!("Redis pool created.");

        // INF-01: `redis.enabled = true` 是运维的明确声明。此前连接失败只打一条
        // warn 就退回「本地缓存 + 进程内限流 + 无跨实例失效」，多实例部署下缓存
        // 互不可见、限流阈值被放大 N 倍，而启动仍然「成功」，故障被静默吞掉。
        // 现在改为启动期 fail-fast：要么 Redis 可用并共享状态，要么显式关闭
        // `redis.enabled` 以本地模式运行。临时抖动由部署方的重启/健康检查兜底。
        match redis_pool.get().await {
            Ok(mut conn) => {
                redis::cmd("PING").query_async::<String>(&mut *conn).await.map_err(|e| {
                    format!(
                        "Redis is enabled but not reachable at {}:{} ({e}). \
                         Enable Redis connectivity or set redis.enabled=false to run local-only.",
                        config.redis.host, config.redis.port
                    )
                })?;
                ::tracing::info!("Redis connectivity verified (PING OK).");
            }
            Err(e) => {
                return Err(format!(
                    "Redis is enabled but the connection pool at {}:{} is unusable ({e}). \
                     Enable Redis connectivity or set redis.enabled=false to run local-only.",
                    config.redis.host, config.redis.port
                )
                .into());
            }
        }

        let tq = RedisTaskQueue::from_pool(redis_pool.clone());
        task_queue = Some(Arc::new(tq));

        let cache = Arc::new(CacheManager::with_redis_pool_and_url(redis_pool, &CacheConfig::default(), &conn_str));

        if let Err(e) = cache.start_invalidation_subscriber() {
            ::tracing::warn!("Failed to start cache invalidation subscriber: {}", e);
        } else {
            ::tracing::info!("Cache invalidation subscriber started successfully");
        }

        cache
    } else {
        ::tracing::warn!(
            "Redis disabled. Using local in-memory cache. \
             Rate limiting will use per-process in-memory token buckets, \
             which are NOT shared across workers. For multi-worker deployments, \
             enable Redis to ensure consistent rate limiting."
        );
        Arc::new(CacheManager::new(&CacheConfig::default()))
    };

    // Propagated rather than panicked: the message names the config keys the
    // operator has to set (e.g. the megolm at-rest key sources), and the caller
    // turns it into a startup failure.
    let services = ServiceContainer::new(pool, cache.clone(), config.clone(), task_queue)
        .await
        .map_err(|error| format!("failed to build the service container: {error}"))?;

    Ok((services, cache, redis_pool_option))
}
