//! Test-only replay of the canonical `migrations/*.sql` baseline into one schema.
//!
//! ARC-04: this logic used to live in `synapse_services::database_initializer`,
//! which doubled as a *second* migration executor next to `docker/db_migrate.sh`.
//! The production binary never needed it — the container entrypoint runs
//! `docker/db_migrate.sh migrate` before the server starts, and the server's own
//! schema health check rejects a half-migrated database. Only the test fixtures
//! (the per-test isolated pool and the shared template schema) actually replayed
//! migrations, so the replay lives here now, next to its single consumer.
//!
//! This is not a re-implementation of the SQL: both paths apply the *same*
//! `migrations/00000000_unified_schema_v*.sql` baseline. What moved is the
//! executor (file discovery, statement splitting, advisory lock, bookkeeping),
//! and it moved out of a production crate so there is exactly one executor used
//! by the running server: the shell one.

use sqlx::PgPool;
use std::path::Path;
use tracing::{debug, error, info, warn};

/// Replay every `*.sql` file under `migrations_dir` into `pool`'s current schema.
///
/// Migrations whose version already exists in `schema_migrations` are skipped, so
/// re-running against an already-built schema is a no-op. Statements that fail
/// because the object already exists are tolerated (the baseline is idempotent);
/// any *other* statement failure is logged and counted but does not abort the
/// replay — the caller's `ensure_test_schema_contract` guard is what fails the
/// build when the resulting schema is incomplete, matching the historical
/// behaviour of the removed `DatabaseInitService`.
///
/// # Errors
/// Returns a human-readable message when the migration bookkeeping table cannot
/// be created, the advisory lock cannot be acquired within 10 s, or the
/// migrations directory cannot be read.
pub(crate) async fn apply_migrations(pool: &PgPool, migrations_dir: &Path) -> Result<(), String> {
    info!("执行数据库迁移");

    ensure_schema_migrations_table(pool).await.map_err(|e| e.to_string())?;

    let lock_key = migration_lock_key(pool).await.map_err(|e| e.to_string())?;
    let mut lock_conn = pool.acquire().await.map_err(|e| e.to_string())?;
    acquire_migration_lock(&mut lock_conn, lock_key).await.map_err(|e| e.to_string())?;

    let result = run_runtime_migrations(pool, migrations_dir).await;
    release_migration_lock(&mut lock_conn, lock_key).await;
    result.map_err(|e| e.to_string())
}

/// Ensure `schema_migrations` exists with the canonical shape.
async fn ensure_schema_migrations_table(pool: &PgPool) -> Result<(), sqlx::Error> {
    let create_table_sql = r"
            CREATE TABLE IF NOT EXISTS schema_migrations (
                id BIGSERIAL,
                version TEXT NOT NULL,
                name TEXT,
                checksum TEXT,
                applied_ts BIGINT,
                execution_time_ms BIGINT,
                is_success BOOLEAN NOT NULL DEFAULT TRUE,
                description TEXT,
                -- 必须与 canonical 迁移 `migrations/00000000_unified_schema_v*.sql` 和
                -- `docker/db_migrate.sh` 一致：executed_at 是毫秒 bigint，不是 timestamptz。
                -- 写成 TIMESTAMPTZ 时，若该表已按 bigint 建立（基线迁移先执行），
                -- 本表的写入会报 type mismatch，迁移记录全部丢失。
                executed_at BIGINT DEFAULT ((EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT),
                -- ⚠️ 命名式 PK（2026-10-15，方案 B5.4）：内联 `PRIMARY KEY` 会让实际名字变成
                -- 自动生成的 `schema_migrations_pkey`，与基线的 `pk_schema_migrations` 漂移
                -- （引导总是先建表 ⇒ 基线的命名永不生效）。老库由基线的幂等 RENAME 收敛。
                CONSTRAINT pk_schema_migrations PRIMARY KEY (id),
                CONSTRAINT uq_schema_migrations_version UNIQUE (version)
            )
        ";

    sqlx::raw_sql(create_table_sql).execute(pool).await?;

    // ⚠️ 刻意**不建** `idx_schema_migrations_version`（2026-10-15，方案 B5.4）：
    // 它与 `uq_schema_migrations_version`（UNIQUE(version)）**完全重复** —— 同列第二棵 btree，
    // 只带来双倍写放大与双倍空间，不提供任何新能力。三方（基线迁移 / `db_migrate.sh` /
    // `deploy/scripts/init-db.sql`）已统一为"不建"，老库由 canonical 基线的
    // `DROP INDEX IF EXISTS` 段收敛。

    info!(table_name = %"schema_migrations", "数据库迁移记录表已就绪");
    Ok(())
}

/// The advisory-lock key for runtime migrations.
///
/// `hashtext(current_database() || ':' || current_schema())` is stable for a
/// (database, schema) pair, so two processes initializing the **same** schema
/// contend on one lock while different schemas (e.g. per-test clones) do not.
///
/// `search_path` may be empty (or point at a non-existent schema), in which case
/// `current_schema()` is NULL and `hashtext(NULL)` is NULL; the `COALESCE`
/// degrades that boundary case to a database-scoped key instead of failing.
async fn migration_lock_key(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT hashtext(COALESCE(current_database() || ':' || current_schema(), current_database() || ':'))::bigint AS "lock_key!""#,
    )
    .fetch_one(pool)
    .await
}

/// Try to take the migration advisory lock on `conn`, retrying with a 200 ms
/// backoff for up to 10 s before failing closed.
async fn acquire_migration_lock(conn: &mut sqlx::PgConnection, lock_key: i64) -> Result<(), sqlx::Error> {
    let lock_start = std::time::Instant::now();
    loop {
        if sqlx::query_scalar!(r#"SELECT pg_try_advisory_lock($1) AS "locked!""#, lock_key)
            .fetch_one(&mut *conn)
            .await?
        {
            break;
        }
        if lock_start.elapsed() > std::time::Duration::from_secs(10) {
            return Err(sqlx::Error::Configuration(Box::new(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("failed to acquire schema migration lock: {lock_key}"),
            ))));
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    // 记录锁获取耗时: 高耗时暗示有并发迁移进程 (如多 worker 同时启动)
    info!(lock_key, lock_acquire_ms = lock_start.elapsed().as_millis() as u64, "已获取迁移 advisory lock");
    Ok(())
}

/// Release the migration advisory lock on `conn`.
///
/// Errors are deliberately swallowed: the lock is session-scoped and `conn` is
/// about to go back to the pool, so a failed unlock must not turn a completed
/// migration into an error.
async fn release_migration_lock(conn: &mut sqlx::PgConnection, lock_key: i64) {
    drop(sqlx::query_scalar!("SELECT pg_advisory_unlock($1)", lock_key).fetch_one(conn).await);
}

/// Whether `version` has already been recorded as applied.
async fn is_migration_executed(pool: &PgPool, version: &str) -> Result<bool, sqlx::Error> {
    let result: Option<bool> =
        sqlx::query_scalar!("SELECT is_success FROM schema_migrations WHERE version = $1", version,)
            .fetch_optional(pool)
            .await?;
    Ok(result.unwrap_or(false))
}

/// Record (or overwrite) the outcome of applying `version`.
async fn record_migration(
    pool: &PgPool,
    version: &str,
    checksum: &str,
    execution_time_ms: i64,
    success: bool,
) -> Result<(), sqlx::Error> {
    let now_ts = synapse_common::current_timestamp_millis();
    sqlx::query!(
        r"INSERT INTO schema_migrations (version, checksum, applied_ts, execution_time_ms, is_success)
               VALUES ($1, $2, $3, $4, $5)
               ON CONFLICT (version) DO UPDATE SET
                   checksum = EXCLUDED.checksum,
                   applied_ts = EXCLUDED.applied_ts,
                   executed_at = (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT,
                   execution_time_ms = EXCLUDED.execution_time_ms,
                   is_success = EXCLUDED.is_success",
        version,
        checksum,
        now_ts,
        execution_time_ms,
        success,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Discover, order and replay every `*.sql` migration file in `migrations_dir`.
async fn run_runtime_migrations(pool: &PgPool, migrations_dir: &Path) -> Result<(), sqlx::Error> {
    let mut migration_files: Vec<std::path::PathBuf> = std::fs::read_dir(migrations_dir)
        .map_err(|e| sqlx::Error::Configuration(e.to_string().into()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "sql")
                && path.file_name().and_then(|name| name.to_str()).is_some_and(|name| !name.ends_with(".undo.sql"))
        })
        .collect();

    migration_files.sort();

    let baseline_count = migration_files
        .iter()
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|name| name.starts_with("00000000_unified_schema_v"))
        })
        .count();
    let incremental_count = migration_files.len().saturating_sub(baseline_count);
    info!(
        migration_file_count = migration_files.len(),
        baseline_count,
        incremental_count,
        "发现迁移文件 (基线版本都会被尝试应用, 旧基线的 CREATE TABLE IF NOT EXISTS 是幂等的)"
    );

    let mut success_count = 0;
    let mut skip_count = 0;
    let mut error_count = 0;

    for migration_file in migration_files {
        let filename = migration_file.file_name().and_then(|n| n.to_str()).unwrap_or("unknown");
        let version = filename.trim_end_matches(".sql");

        match is_migration_executed(pool, version).await {
            Ok(true) => {
                debug!("迁移 {} 已执行，跳过", filename);
                skip_count += 1;
                continue;
            }
            Ok(false) => {}
            Err(e) => {
                warn!(error = %e, filename = %filename, version = %version, "检查迁移状态失败");
            }
        }

        let sql = match std::fs::read_to_string(&migration_file) {
            Ok(s) => s,
            Err(e) => {
                warn!(error = %e, filename = %filename, version = %version, "无法读取迁移文件");
                error_count += 1;
                continue;
            }
        };

        let checksum = calculate_checksum(&sql);
        let start_time = std::time::Instant::now();
        let statements = split_sql_statements(&sql);
        let mut file_success = true;
        let mut conn = pool.acquire().await?;

        for statement in statements {
            let trimmed = statement.trim();
            if trimmed.is_empty() || trimmed.starts_with("--") {
                continue;
            }

            // Set statement timeout to 30 seconds to prevent indefinite hangs
            if let Err(e) = sqlx::query!("SET statement_timeout = '30s'").execute(&mut *conn).await {
                debug!("无法设置 statement_timeout: {}", e);
            }

            match sqlx::raw_sql(sqlx::AssertSqlSafe(trimmed)).execute(&mut *conn).await {
                Ok(_) => {}
                Err(e) => {
                    let err_str = e.to_string();
                    if err_str.contains("already exists")
                        || err_str.contains("duplicate key value")
                        || err_str.contains("multiple primary keys")
                        || err_str.contains("relation already exists")
                    {
                        debug!("迁移 {} 跳过已存在对象: {}", filename, err_str);
                    } else if err_str.contains("canceling statement due to statement timeout") {
                        let preview: String = trimmed.chars().take(100).collect();
                        warn!(
                            filename = %filename,
                            version = %version,
                            statement_timeout_secs = 30_u64,
                            statement_preview = %preview,
                            "迁移语句超时"
                        );
                        file_success = false;
                        // 迁移文件默认以 autocommit 执行（文件内不含 BEGIN/COMMIT）：
                        // 只有事务确实被中止时才需要 ROLLBACK，否则 PostgreSQL 会回
                        // "there is no transaction in progress" NOTICE，被 sqlx 记为
                        // WARN 并污染部署日志与告警门禁。
                        if err_str.contains("current transaction is aborted") {
                            drop(sqlx::query!("ROLLBACK").execute(&mut *conn).await);
                        }
                        break;
                    } else {
                        let preview: String = trimmed.chars().take(100).collect();
                        warn!(
                            error = %e,
                            filename = %filename,
                            version = %version,
                            statement_preview = %preview,
                            "迁移语句执行失败"
                        );
                        file_success = false;
                        if err_str.contains("current transaction is aborted") {
                            drop(sqlx::query!("ROLLBACK").execute(&mut *conn).await);
                        }
                        break;
                    }
                }
            }
        }

        let execution_time_ms = start_time.elapsed().as_millis() as i64;

        // Recording the migration must not silently fail: if the row is missing,
        // the same file would be replayed on the next startup (non-idempotent
        // statements would fail or double-apply).
        if let Err(e) = record_migration(pool, version, &checksum, execution_time_ms, file_success).await {
            error!(
                filename = %filename,
                version = %version,
                error = %e,
                "迁移执行记录写入失败 —— 下次启动可能重放该迁移"
            );
        }

        if file_success {
            info!(filename = %filename, execution_time_ms, "迁移执行成功");
            success_count += 1;
        } else {
            error_count += 1;
        }
    }

    // 迁移后统计表数, 便于对比迁移前后 schema 完整性（仅日志用途，吞错）。
    // 用 `current_schema()` 而不是字面量 `'public'`：回放发生在逐测试 schema 里。
    let table_count: Option<i64> = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM information_schema.tables WHERE table_schema = current_schema() AND table_type = 'BASE TABLE'"#,
    )
    .fetch_one(pool)
    .await
    .ok();

    info!(
        success_count,
        skip_count,
        error_count,
        table_count = ?table_count,
        "迁移完成"
    );
    Ok(())
}

/// Deterministic, dependency-free checksum used for migration bookkeeping.
fn calculate_checksum(content: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Split a SQL script into individual statements on top-level `;`.
///
/// Aware of single/double quotes, dollar-quoted bodies, line/block comments and
/// parenthesis nesting so that `;` inside a function body or a literal is not
/// treated as a statement boundary.
fn split_sql_statements(sql: &str) -> Vec<String> {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum State {
        Normal,
        InSingleQuote,
        InDoubleQuote,
        InDollarQuote,
        InLineComment,
        InBlockComment,
    }

    let mut statements = Vec::new();
    let mut current = String::new();
    let mut state = State::Normal;
    let mut dollar_tag = String::new();
    let mut paren_depth: i32 = 0;
    let chars: Vec<char> = sql.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        let next_c = if i + 1 < chars.len() { Some(chars[i + 1]) } else { None };
        let prev_c = if i > 0 { Some(chars[i - 1]) } else { None };

        match state {
            State::Normal => {
                if c == '-' && next_c == Some('-') {
                    state = State::InLineComment;
                    i += 1;
                } else if c == '/' && next_c == Some('*') {
                    state = State::InBlockComment;
                    i += 1;
                } else if c == '\'' {
                    state = State::InSingleQuote;
                    current.push(c);
                } else if c == '"' {
                    state = State::InDoubleQuote;
                    current.push(c);
                } else if c == '$' {
                    if let Some(tag_end) = find_dollar_tag_end(&chars, i) {
                        if tag_end > i {
                            dollar_tag = chars[i..=tag_end].iter().collect();
                            state = State::InDollarQuote;
                            current.push_str(&dollar_tag);
                            i = tag_end;
                        } else {
                            current.push(c);
                        }
                    } else {
                        current.push(c);
                    }
                } else if c == '(' {
                    paren_depth += 1;
                    current.push(c);
                } else if c == ')' {
                    paren_depth = paren_depth.saturating_sub(1);
                    current.push(c);
                } else if c == ';' && paren_depth == 0 {
                    let trimmed = current.trim();
                    if !trimmed.is_empty() {
                        statements.push(trimmed.to_string());
                    }
                    current = String::new();
                } else {
                    current.push(c);
                }
            }
            State::InSingleQuote => {
                current.push(c);
                if c == '\'' {
                    if next_c == Some('\'') {
                        i += 1;
                        current.push('\'');
                    } else {
                        state = State::Normal;
                    }
                }
            }
            State::InDoubleQuote => {
                current.push(c);
                if c == '"' && prev_c != Some('\\') {
                    state = State::Normal;
                }
            }
            State::InDollarQuote => {
                current.push(c);
                if c == '$' && dollar_tag.len() > 1 {
                    let tag_len = dollar_tag.len();
                    let start = i.saturating_sub(tag_len - 1);
                    if start + tag_len <= chars.len() {
                        let potential_tag: String = chars[start..start + tag_len].iter().collect();
                        if potential_tag == dollar_tag {
                            state = State::Normal;
                            dollar_tag.clear();
                        }
                    }
                }
            }
            State::InLineComment => {
                if c == '\n' {
                    state = State::Normal;
                }
            }
            State::InBlockComment => {
                if c == '*' && next_c == Some('/') {
                    state = State::Normal;
                    i += 1;
                }
            }
        }
        i += 1;
    }

    if !current.trim().is_empty() {
        statements.push(current.trim().to_string());
    }

    statements.retain(|s| !s.trim().is_empty());
    statements
}

/// Return the index of the closing `$` of a `$tag$` opener starting at `start`.
fn find_dollar_tag_end(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < chars.len() {
        let c = chars[i];
        if c == '$' {
            return Some(i);
        }
        if !c.is_ascii_alphanumeric() && c != '_' {
            return None;
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculate_checksum_is_deterministic() {
        let checksum1 = calculate_checksum("CREATE TABLE users (id INT);");
        let checksum2 = calculate_checksum("CREATE TABLE users (id INT);");
        let checksum3 = calculate_checksum("CREATE TABLE users (id BIGINT);");

        assert_eq!(checksum1, checksum2);
        assert_ne!(checksum1, checksum3);
        assert_eq!(checksum1.len(), 16);
    }

    #[test]
    fn split_sql_statements_simple() {
        let statements = split_sql_statements("CREATE TABLE users (id INT); INSERT INTO users VALUES (1);");
        assert_eq!(statements.len(), 2);
        assert!(statements[0].contains("CREATE TABLE users"));
        assert!(statements[1].contains("INSERT INTO users"));
    }

    #[test]
    fn split_sql_statements_with_single_quotes() {
        let statements = split_sql_statements("INSERT INTO users VALUES ('O''Brien'); SELECT 1;");
        assert_eq!(statements.len(), 2);
        assert!(statements[0].contains("O''Brien"));
    }

    #[test]
    fn split_sql_statements_with_line_comments() {
        let statements = split_sql_statements("SELECT 1; -- comment\nSELECT 2;");
        assert_eq!(statements.len(), 2);
        assert!(statements[0].contains("SELECT 1"));
        assert!(statements[1].contains("SELECT 2"));
    }

    #[test]
    fn split_sql_statements_with_block_comments() {
        let statements = split_sql_statements("SELECT 1; /* block comment */ SELECT 2;");
        assert_eq!(statements.len(), 2);
        assert!(statements[0].contains("SELECT 1"));
        assert!(statements[1].contains("SELECT 2"));
    }

    #[test]
    fn split_sql_statements_with_dollar_quoted_string() {
        let statements = split_sql_statements(
            "CREATE FUNCTION foo() RETURNS TEXT AS $$ BEGIN RETURN 'hello'; END; $$ LANGUAGE plpgsql; SELECT 1;",
        );
        assert_eq!(statements.len(), 2);
        assert!(statements[0].contains("CREATE FUNCTION"));
        assert!(statements[1].contains("SELECT 1"));
    }

    #[test]
    fn split_sql_statements_empty_and_whitespace() {
        let statements = split_sql_statements("   ; ; SELECT 1;   ;");
        assert_eq!(statements.len(), 1);
        assert!(statements[0].contains("SELECT 1"));
    }

    #[test]
    fn find_dollar_tag_end_simple() {
        let chars: Vec<char> = "$$body$$".chars().collect();
        assert_eq!(find_dollar_tag_end(&chars, 0), Some(1));
    }

    #[test]
    fn find_dollar_tag_end_with_tag() {
        let chars: Vec<char> = "$tag$body$tag$".chars().collect();
        assert_eq!(find_dollar_tag_end(&chars, 0), Some(4));
    }

    #[test]
    fn find_dollar_tag_end_no_end() {
        let chars: Vec<char> = "$no_end".chars().collect();
        assert_eq!(find_dollar_tag_end(&chars, 0), None);
    }

    #[test]
    fn find_dollar_tag_end_invalid_char() {
        let chars: Vec<char> = "$tag space$".chars().collect();
        assert_eq!(find_dollar_tag_end(&chars, 0), None);
    }
}
