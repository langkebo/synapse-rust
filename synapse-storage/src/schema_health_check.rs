//! 数据库 Schema 健康检查模块
//!
//! 提供启动时的 Schema 验证，不在服务启动阶段执行运行时索引修复。
//!
//! 使用方法:
//! ```text
//! use synapse_storage::schema_health_check::run_schema_health_check;
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let pool = create_pool().await?;
//!     run_schema_health_check(&pool, false).await?;
//!     Ok(())
//! }
//! ```
//!
//! ## 设计 (DB-02)
//!
//! - **核心表清单来自 baseline schema 文件** (`migrations/00000000_unified_schema_v12.sql`)。
//!   通过 [`crate::baseline_tables`] 在编译期通过 `include_str!` 嵌入并解析，
//!   避免手工维护 200+ 张表的 `CORE_TABLES` 常量。
//! - **批量查询**：用 `ANY($1)` 或 `unnest` 一次往返而不是 N 次 (先前 C-4 优化)。
//! - **迁移完整性**：通过 [`crate::migration_checks`] 验证 `_sqlx_migrations` 表
//!   与 migrations 目录的一致性。
//! - **迁移源解析（B10，fail closed）**：迁移目录按 `SYNAPSE_MIGRATIONS_DIR`
//!   （trimmed 非空）→ `<CARGO_MANIFEST_DIR>/migrations` /
//!   `<CARGO_MANIFEST_DIR>/../migrations` → 进程 CWD 的 `./migrations` 顺序解析。
//!   解析失败、目录不可读、`.sql` 条目不可读或名字不可分类时，
//!   [`crate::migration_checks::check_migration_completeness`] 返回 `Err`，本函数
//!   随即以 `?` 传播（与缺失表/字段检查同型），启动调用方
//!   （`src/server/database.rs`）把该错误视为致命。**没有**额外的"跳过迁移源"
//!   变量：正常镜像把 `migrations/` 复制到 `/app/migrations` 且 `WORKDIR /app`，
//!   部署到别处请把 `SYNAPSE_MIGRATIONS_DIR` 指向真实目录（这是显式定位，不是
//!   绕过）；应急逃生舱仍是 `SYNAPSE_SKIP_SCHEMA_CHECK`。
//! - **Drift 警告**：实际基础表（`table_type = 'BASE TABLE'`，排除视图）数量与
//!   baseline 期望差距过大时发警告。

use sqlx::{Pool, Postgres};
use tracing::{error, info, warn};

use crate::baseline_tables::baseline_tables;
use crate::migration_checks::{check_migration_completeness, count_public_tables};

const AUTO_REPAIR_DISABLED_MESSAGE: &str =
    "Schema health check detected missing indexes. Apply the managed migrations via docker/db_migrate.sh instead of repairing schema at runtime.";

/// 核心字段定义 (表名, 字段名)
///
/// 这些是必须在每张核心表中存在的业务关键字段。表名清单本身是从
/// baseline schema 自动推导的（见 [`crate::baseline_tables`]），但每张表的
/// 关键字段仍然需要手工维护——因为哪些列是"业务关键"是一个
/// 语义判断，不是 schema 结构问题。
const CORE_COLUMNS: &[(&str, &str)] = &[
    // users 表
    ("users", "user_id"),
    ("users", "username"),
    ("users", "created_ts"),
    ("users", "password_hash"),
    ("users", "is_deactivated"),
    ("users", "generation"),
    // devices 表
    ("devices", "device_id"),
    ("devices", "user_id"),
    ("devices", "last_seen_ts"),
    // rooms 表
    ("rooms", "room_id"),
    ("rooms", "creator"),
    ("rooms", "created_ts"),
    ("rooms", "is_public"),
    // room_aliases 表
    ("room_aliases", "room_alias"),
    ("room_aliases", "room_id"),
    ("room_aliases", "server_name"),
    ("room_aliases", "created_ts"),
    // events 表
    ("events", "event_id"),
    ("events", "room_id"),
    ("events", "sender"),
    ("events", "origin_server_ts"),
    ("events", "event_type"),
    // event_relations 表
    ("event_relations", "room_id"),
    ("event_relations", "event_id"),
    ("event_relations", "relates_to_event_id"),
    ("event_relations", "relation_type"),
    // room_memberships 表
    ("room_memberships", "room_id"),
    ("room_memberships", "user_id"),
    ("room_memberships", "membership"),
    ("room_memberships", "joined_ts"),
    ("room_memberships", "invited_ts"),
    ("room_memberships", "left_ts"),
    // access_tokens 表
    ("access_tokens", "token_hash"),
    ("access_tokens", "user_id"),
    ("access_tokens", "device_id"),
    ("access_tokens", "created_ts"),
    // refresh_tokens 表
    ("refresh_tokens", "token_hash"),
    ("refresh_tokens", "user_id"),
    // user_threepids 表
    ("user_threepids", "user_id"),
    ("user_threepids", "medium"),
    ("user_threepids", "address"),
    ("user_threepids", "validated_at"),
    ("user_threepids", "verification_expires_at"),
    // presence 表
    ("presence", "user_id"),
    ("presence", "presence"),
    ("presence", "last_active_ts"),
    ("federation_signing_keys", "server_name"),
    ("federation_signing_keys", "key_id"),
    ("federation_signing_keys", "created_ts"),
    // rate_limits 表
    ("rate_limits", "user_id"),
    ("rate_limits", "messages_per_second"),
    ("rate_limits", "burst_count"),
    // report_rate_limits 表
    ("report_rate_limits", "user_id"),
    ("report_rate_limits", "report_count"),
    ("report_rate_limits", "last_report_at"),
    ("report_rate_limits", "blocked_until_at"),
    ("report_rate_limits", "block_reason"),
    ("report_rate_limits", "created_ts"),
    ("report_rate_limits", "updated_ts"),
    // server_notices 表
    ("server_notices", "id"),
    ("server_notices", "user_id"),
    ("server_notices", "event_id"),
    ("server_notices", "content"),
    ("server_notices", "sent_ts"),
    // user_notification_settings 表
    ("user_notification_settings", "user_id"),
    ("user_notification_settings", "is_enabled"),
    // widgets 表
    ("widgets", "widget_id"),
    ("widgets", "room_id"),
    ("widgets", "user_id"),
    ("widgets", "widget_type"),
    // secure_key_backups 表
    ("secure_key_backups", "user_id"),
    ("secure_key_backups", "backup_id"),
    ("secure_key_backups", "version"),
    ("secure_key_backups", "algorithm"),
    // secure_backup_session_keys 表
    ("secure_backup_session_keys", "user_id"),
    ("secure_backup_session_keys", "backup_id"),
    ("secure_backup_session_keys", "room_id"),
    ("secure_backup_session_keys", "session_id"),
    ("secure_backup_session_keys", "encrypted_key"),
    // background_updates 表
    ("background_updates", "update_name"),
    ("background_updates", "status"),
    ("background_updates", "retry_count"),
    ("background_updates", "max_retries"),
    ("background_updates", "is_running"),
    // room_retention_policies 表
    ("room_retention_policies", "room_id"),
    ("room_retention_policies", "max_lifetime"),
    ("room_retention_policies", "is_expire_on_clients"),
    ("room_retention_policies", "is_server_default"),
];

/// 核心完整性约束 (表名, 约束名, `pg_constraint.contype`)。
///
/// 与 [`REQUIRED_INDEXES`] 的分工：索引检查回答"查询快不快"，这里回答
/// "数据能不能被写坏"。缺主键 ⇒ 可插入重复行；缺唯一约束 ⇒ 并发注册可撞出同名账号；
/// 缺外键 ⇒ 可留下孤儿行；缺 CHECK ⇒ 可写入越界的 membership/room_version。
///
/// 只收录 **baseline 一定会建出来** 的具名约束（新库与重放到存量库的路径都覆盖），
/// `core_constraints_are_created_by_baseline` 用例会把这条承诺钉死。
const CORE_CONSTRAINTS: &[(&str, &str, char)] = &[
    // 主键：缺失即可能出现完全重复的行
    ("users", "pk_users", 'p'),
    ("devices", "pk_devices", 'p'),
    ("rooms", "pk_rooms", 'p'),
    ("events", "pk_events", 'p'),
    ("room_memberships", "pk_room_memberships", 'p'),
    ("access_tokens", "pk_access_tokens", 'p'),
    ("refresh_tokens", "pk_refresh_tokens", 'p'),
    // 唯一：账号名、token 摘要、房间成员二元组、3PID 归属
    ("users", "uq_users_username", 'u'),
    ("access_tokens", "uq_access_tokens_token_hash", 'u'),
    ("refresh_tokens", "uq_refresh_tokens_token_hash", 'u'),
    ("room_memberships", "uq_room_memberships_room_user", 'u'),
    ("user_threepids", "uq_user_threepids_medium_address", 'u'),
    // 外键：房间/用户/事件之间的引用完整性
    ("events", "fk_events_room", 'f'),
    ("room_memberships", "fk_room_memberships_room", 'f'),
    ("room_memberships", "fk_room_memberships_user", 'f'),
    ("devices", "fk_devices_user", 'f'),
    ("access_tokens", "fk_access_tokens_user", 'f'),
    ("refresh_tokens", "fk_refresh_tokens_user", 'f'),
    ("user_threepids", "fk_user_threepids_user", 'f'),
    // CHECK：枚举/格式/非负约束
    ("events", "ck_events_event_id_format", 'c'),
    ("events", "ck_events_depth_nonneg", 'c'),
    ("events", "ck_events_not_before_nonneg", 'c'),
    ("rooms", "ck_rooms_room_id_format", 'c'),
    ("rooms", "ck_rooms_join_rules_valid", 'c'),
    ("room_memberships", "ck_room_memberships_valid", 'c'),
];

/// 核心表上必须具备 `NOT NULL` 的列 (表名, 列名)。
///
/// 与 [`CORE_COLUMNS`] 的区别：那里只校验"列是否存在"，这里校验"列是否允许 NULL"。
/// 二者都不覆盖时，半迁移库（列在但约束被放宽）会被判 PASSED。
///
/// 刻意不收录业务上可空的列（`events.state_key`、`room_memberships.left_ts`、
/// `user_threepids.validated_at`、`users.password_hash` 等），否则会把合法 schema 判红。
const CORE_NOT_NULL_COLUMNS: &[(&str, &str)] = &[
    ("users", "user_id"),
    ("users", "username"),
    ("users", "created_ts"),
    ("devices", "user_id"),
    ("devices", "device_id"),
    ("devices", "created_ts"),
    ("rooms", "room_id"),
    ("rooms", "created_ts"),
    ("room_memberships", "room_id"),
    ("room_memberships", "user_id"),
    ("room_memberships", "membership"),
    ("events", "event_id"),
    ("events", "room_id"),
    ("events", "sender"),
    ("events", "event_type"),
    ("events", "content"),
    ("events", "origin_server_ts"),
    ("access_tokens", "token_hash"),
    ("access_tokens", "user_id"),
    ("access_tokens", "created_ts"),
    ("refresh_tokens", "token_hash"),
    ("refresh_tokens", "user_id"),
    ("refresh_tokens", "created_ts"),
    ("user_threepids", "user_id"),
    ("user_threepids", "medium"),
    ("user_threepids", "address"),
    ("user_threepids", "added_ts"),
];

struct RequiredIndex {
    display_name: &'static str,
    acceptable_names: &'static [&'static str],
}

/// 必需索引定义。
///
/// `acceptable_names` 允许兼容旧迁移和约束自动生成的唯一索引名，
/// 避免数据库已经具备等价索引时仍然报“缺失索引”。
const REQUIRED_INDEXES: &[RequiredIndex] = &[
    // `idx_events_room_id` 不在此列：`room_id` 是 events 上 ≥6 个其它索引的前导列，
    // 该冗余索引已由 baseline 删除（DB_REVIEW §12.1），要求它只会制造启动时的
    // 虚假 `Missing indexes` 警告（DB_REVIEW §14.5）。
    RequiredIndex { display_name: "idx_events_sender", acceptable_names: &["idx_events_sender", "idx_events_user_id"] },
    RequiredIndex { display_name: "idx_events_origin_server_ts", acceptable_names: &["idx_events_origin_server_ts"] },
    RequiredIndex { display_name: "idx_events_room_time", acceptable_names: &["idx_events_room_time"] },
    RequiredIndex { display_name: "idx_memberships_user_room", acceptable_names: &["idx_memberships_user_room"] },
    RequiredIndex {
        display_name: "idx_room_memberships_user_membership",
        acceptable_names: &["idx_room_memberships_user_membership", "idx_memberships_user_membership"],
    },
    RequiredIndex {
        display_name: "uq_room_memberships_room_user",
        acceptable_names: &["uq_room_memberships_room_user", "idx_memberships_room_user"],
    },
    RequiredIndex { display_name: "uq_users_username", acceptable_names: &["uq_users_username", "idx_users_username"] },
    RequiredIndex { display_name: "idx_users_created_ts", acceptable_names: &["idx_users_created_ts"] },
    RequiredIndex { display_name: "idx_devices_user_id", acceptable_names: &["idx_devices_user_id"] },
    // v10 中 presence.user_id 已由主键 pk_presence（唯一）及 idx_presence_user_id
    // 覆盖，且所有 presence 查询均仅按 user_id 过滤，故旧的 v07 复合索引
    // idx_presence_user_status(user_id, presence) 已被冗余收敛，此处接受其 v10 等价物。
    RequiredIndex {
        display_name: "idx_presence_user_status",
        acceptable_names: &["idx_presence_user_status", "pk_presence", "idx_presence_user_id"],
    },
    RequiredIndex {
        display_name: "idx_access_tokens_user_id",
        acceptable_names: &["idx_access_tokens_user_id", "idx_access_tokens_user"],
    },
    RequiredIndex {
        display_name: "idx_access_tokens_token_hash",
        acceptable_names: &["idx_access_tokens_token_hash", "uq_access_tokens_token_hash"],
    },
    RequiredIndex {
        display_name: "idx_refresh_tokens_user_id",
        acceptable_names: &["idx_refresh_tokens_user_id", "idx_refresh_tokens_user"],
    },
    RequiredIndex { display_name: "idx_user_threepids_user", acceptable_names: &["idx_user_threepids_user"] },
    RequiredIndex {
        display_name: "idx_user_threepids_medium_address",
        acceptable_names: &["idx_user_threepids_medium_address", "uq_user_threepids_medium_address"],
    },
];

/// 健康检查结果
#[derive(Debug)]
pub struct HealthCheckResult {
    /// The `passed` field.
    pub passed: bool,
    /// The `missing_tables` field.
    pub missing_tables: Vec<String>,
    /// The `missing_columns` field.
    pub missing_columns: Vec<String>,
    /// The `missing_indexes` field.
    pub missing_indexes: Vec<String>,
    /// 缺失（或类型不符）的核心完整性约束，形如 `<table>.<constraint> (expected type 'p')`。
    pub missing_constraints: Vec<String>,
    /// 核心表中被放宽为可空的列，形如 `<table>.<column>`；列缺失也会列在这里。
    pub nullable_core_columns: Vec<String>,
    /// B4.3（2026-10-15）：**半建/失效**的索引（`pg_index.indisvalid = false`）。
    ///
    /// 为什么单列一项：`CREATE INDEX CONCURRENTLY` 失败（被取消、撞唯一约束、连接断）
    /// 会**留下一个名字存在但不可用的索引** —— 所有按名字查索引的健康检查都会说"在"，
    /// 而查询实际不会用它；若是 UNIQUE 索引，**唯一性根本没有被强制**（正确性问题，
    /// 不只是慢）。此前这一项完全不可见。
    pub invalid_indexes: Vec<String>,
    /// The `repaired_indexes` field.
    pub repaired_indexes: Vec<String>,
    /// The `warnings` field.
    pub warnings: Vec<String>,
    /// DB-02 新增：baseline 与实际表数的差异（正值 = 数据库多了，负值 = 少了）
    pub baseline_drift: i64,
    /// DB-02 新增：当前数据库中已应用的迁移数量
    pub applied_migration_count: i64,
    /// DB-02 新增：缺少的迁移版本号（如果有）
    pub missing_migrations: Vec<i64>,
}

impl Default for HealthCheckResult {
    fn default() -> Self {
        Self {
            passed: true,
            missing_tables: Vec::new(),
            missing_columns: Vec::new(),
            missing_indexes: Vec::new(),
            missing_constraints: Vec::new(),
            nullable_core_columns: Vec::new(),
            invalid_indexes: Vec::new(),
            repaired_indexes: Vec::new(),
            warnings: Vec::new(),
            baseline_drift: 0,
            applied_migration_count: 0,
            missing_migrations: Vec::new(),
        }
    }
}

/// 运行完整的 Schema 健康检查
///
/// # Arguments
/// * `pool` - 数据库连接池
/// * `auto_repair` - 是否自动修复缺失的索引
///
/// # Returns
/// * `HealthCheckResult` - 健康检查结果
///
/// # Errors
/// 返回 `Err(sqlx::Error)` 有两种情形，调用方（启动路径）都把二者视为致命：
/// 数据库查询失败，或磁盘上的迁移源无法解析/读取（B10 fail closed，见
/// [`crate::migration_checks`]）。迁移源不可用**不会**退化成"空的 missing 集合"。
pub async fn run_schema_health_check(
    pool: &Pool<Postgres>,
    auto_repair: bool,
) -> Result<HealthCheckResult, sqlx::Error> {
    let mut result = HealthCheckResult::default();

    info!("Starting database schema health check...");

    // 1. 检查核心表（DB-02：从 baseline 自动推导，覆盖全部 ~200+ 张表）
    let expected_tables: &[&str] = baseline_tables();
    info!(expected_table_count = expected_tables.len(), "validating tables from baseline schema");
    result.missing_tables = check_missing_tables(pool, expected_tables).await?;
    if !result.missing_tables.is_empty() {
        result.passed = false;
        error!("Missing tables: {:?}", result.missing_tables);
    }

    // 2. 检查核心字段
    result.missing_columns = check_missing_columns(pool, CORE_COLUMNS).await?;
    if !result.missing_columns.is_empty() {
        result.passed = false;
        error!("Missing columns: {:?}", result.missing_columns);
    }

    // 2b. 检查核心完整性约束（STO-09，fail-closed）
    //
    // 此前的检查只回答"表和列在不在"，半迁移库（列在、FK/UNIQUE/CHECK 被删）会被判
    // PASSED。完整性约束缺失的后果不是"慢"，而是"能写脏"（重复账号、孤儿成员、非法
    // membership），所以与缺表/缺列同级：`passed = false`，启动路径 fail closed。
    result.missing_constraints = check_missing_constraints(pool, CORE_CONSTRAINTS).await?;
    if !result.missing_constraints.is_empty() {
        result.passed = false;
        error!("Missing constraints: {:?}", result.missing_constraints);
    }

    // 2c. 检查核心列的可空性（STO-09）
    //
    // `information_schema.columns.is_nullable = 'YES'` 既覆盖"被 ALTER 放宽为可空"，
    // 也覆盖"列整个缺失"（LEFT JOIN 后 `is_nullable` 为 NULL）——后者与 2 的缺列检查
    // 重叠是刻意的：只跑其中一条都不足以及时发现半迁移。
    result.nullable_core_columns = check_nullable_core_columns(pool, CORE_NOT_NULL_COLUMNS).await?;
    if !result.nullable_core_columns.is_empty() {
        result.passed = false;
        error!("Nullable/missing core columns: {:?}", result.nullable_core_columns);
    }

    // 3. 检查必需索引
    result.missing_indexes = check_missing_indexes(pool, REQUIRED_INDEXES).await?;
    if !result.missing_indexes.is_empty() {
        warn!("Missing indexes: {:?}", result.missing_indexes);
        result.warnings.push(AUTO_REPAIR_DISABLED_MESSAGE.to_string());

        if auto_repair {
            warn!(
                "Runtime schema index repair requested but disabled; use docker/db_migrate.sh to apply managed migrations"
            );
        }
    }

    // 4. 检查字段命名一致性（警告）
    let mut naming_issues = check_field_naming_issues(pool).await?;
    result.warnings.append(&mut naming_issues);

    // 4b. B4.3：检查**半建/失效**的索引（critical）
    //
    // 位置刻意放在缺索引检查之后、迁移完整性之前：它回答的是"索引建到一半了吗"，
    // 与"索引缺了"是两回事（前者按名字查在、实际不可用）。见 `invalid_indexes` 的注释。
    result.invalid_indexes = check_invalid_indexes(pool).await?;
    if !result.invalid_indexes.is_empty() {
        result.passed = false;
        error!(
            invalid_index_count = result.invalid_indexes.len(),
            "Invalid (half-built) indexes: {:?}", result.invalid_indexes
        );
    }

    // 5. DB-02 新增：迁移完整性检查
    //
    // B10 fail closed：迁移*源*不可解析/不可读时这里返回 Err，并以 `?` 传播出去，
    // 与上面的缺表/缺字段检查同型 —— 启动调用方把 `run_schema_health_check` 的 Err
    // 视为致命。刻意不再把它降级成 warning + 空 `missing`（那样检查是死的）。
    let (applied, missing) = check_migration_completeness(pool).await?;
    result.applied_migration_count = applied;
    result.missing_migrations = missing.clone();
    if !missing.is_empty() {
        result.passed = false;
        let preview_count = missing.len().min(10);
        error!(missing_count = missing.len(), "Missing sqlx migrations: {:?}", &missing[..preview_count]);
    }

    // 6. DB-02 新增：Drift 警告（`count_public_tables` 是物理计数，期望值要加分区子表）
    let actual_table_count = count_public_tables(pool).await?;
    let expected_physical_count = expected_tables.len() + crate::migration_checks::BASELINE_PARTITION_CHILD_TABLES;
    let drift = actual_table_count as i64 - expected_physical_count as i64;
    result.baseline_drift = drift;
    if drift.abs() > 10 {
        let msg = format!(
            "Baseline drift detected: baseline expects {} tables, database has {} (drift = {}). Investigate before trusting this report.",
            expected_physical_count, actual_table_count, drift
        );
        warn!("{}", msg);
        result.warnings.push(msg);
    }

    if !result.warnings.is_empty() {
        warn!("Schema warnings (non-critical): {} item(s)", result.warnings.len());
    }

    if result.passed {
        info!(
            tables = expected_tables.len(),
            migrations = result.applied_migration_count,
            drift = result.baseline_drift,
            "Schema health check PASSED"
        );
    } else {
        error!("Schema health check FAILED");
    }

    Ok(result)
}

/// 检查缺失的表
/// C-4: 批量查询——此前每张表一条 SELECT，30+ 张表产生 30+ 次 DB 往返。
/// 现在用 ANY($1) 一次性查出存在的表，在 Rust 侧做差集。
async fn check_missing_tables(pool: &Pool<Postgres>, expected_tables: &[&str]) -> Result<Vec<String>, sqlx::Error> {
    // R5：数组参数的元素类型必须是 owned `String`，`&[&str]` 会被宏的 `ty_match` 拒绝。
    let expected: Vec<String> = expected_tables.iter().map(|t| (*t).to_string()).collect();
    // `information_schema.tables` 是系统视图，PG 的 Describe **不给视图列透传 NOT NULL**，
    // 而该列取自 `pg_class.relname`（catalog 名，永不为 NULL）⇒ 按 R4 断言。
    let existing: Vec<String> = sqlx::query_scalar!(
        r#"SELECT table_name AS "table_name!" FROM information_schema.tables
           WHERE table_schema = current_schema() AND table_name = ANY($1)"#,
        &expected
    )
    .fetch_all(pool)
    .await?;

    let existing_set: std::collections::HashSet<&str> = existing.iter().map(|s| s.as_str()).collect();
    let missing: Vec<String> =
        expected_tables.iter().filter(|t| !existing_set.contains(*t)).map(|s| s.to_string()).collect();

    Ok(missing)
}

/// 检查缺失的字段
/// C-4: 批量查询——此前每个 (table, column) 对一条 SELECT，100+ 对产生 100+ 次 DB 往返。
/// 现在用 unnest 一次性查出所有存在的列，在 Rust 侧做差集。
async fn check_missing_columns(
    pool: &Pool<Postgres>,
    expected_columns: &[(&str, &str)],
) -> Result<Vec<String>, sqlx::Error> {
    // R5：`unnest($1::text[], …)` 的参数要用 owned `String` 数组。
    let tables: Vec<String> = expected_columns.iter().map(|(t, _)| (*t).to_string()).collect();
    let columns: Vec<String> = expected_columns.iter().map(|(_, c)| (*c).to_string()).collect();

    // `query_as!` 不构造元组（R6 ⑤）⇒ 用 `query!` 按字段读再在 Rust 侧组装。
    // `unnest(...) AS t(tbl, col)` 的两列都来自函数结果集、无关系来源（R4 ①）⇒ 断言。
    let rows = sqlx::query!(
        r#"
        SELECT t.tbl AS "tbl!", t.col AS "col!"
        FROM unnest($1::text[], $2::text[]) AS t(tbl, col)
        JOIN information_schema.columns c ON c.table_schema = current_schema()
        AND c.table_name = t.tbl AND c.column_name = t.col
        "#,
        &tables,
        &columns
    )
    .fetch_all(pool)
    .await?;

    let existing_set: std::collections::HashSet<(String, String)> = rows.into_iter().map(|r| (r.tbl, r.col)).collect();
    let missing: Vec<String> = expected_columns
        .iter()
        .filter(|(t, c)| !existing_set.contains(&(t.to_string(), c.to_string())))
        .map(|(t, c)| format!("{t}.{c}"))
        .collect();

    Ok(missing)
}

/// 检查缺失（或类型不符）的核心完整性约束。
///
/// 一次查询取回目标表上的具名约束，再与清单逐条核对：约束存在但 `contype` 不符
/// （例如主键位置被一个外键占了）与"完全不存在"同型 —— 清单要的是这条约束的语义。
async fn check_missing_constraints(
    pool: &Pool<Postgres>,
    expected: &[(&str, &str, char)],
) -> Result<Vec<String>, sqlx::Error> {
    let tables: Vec<String> = expected.iter().map(|(t, _, _)| (*t).to_string()).collect();
    let names: Vec<String> = expected.iter().map(|(_, c, _)| (*c).to_string()).collect();

    // 三列均取自 `pg_class` / `pg_constraint`（catalog 名，永不为 NULL），但 Describe
    // 不透传 NOT NULL ⇒ 按 R4 断言。
    let rows = sqlx::query!(
        r#"
        SELECT t.relname AS "table_name!", c.conname AS "constraint_name!", c.contype::text AS "contype!"
        FROM pg_constraint c
        JOIN pg_class t ON t.oid = c.conrelid
        JOIN pg_namespace n ON n.oid = t.relnamespace
        WHERE n.nspname = current_schema()
          AND t.relname = ANY($1::text[])
          AND c.conname = ANY($2::text[])
        "#,
        &tables,
        &names
    )
    .fetch_all(pool)
    .await?;

    let existing: std::collections::HashSet<(String, String, String)> =
        rows.into_iter().map(|r| (r.table_name, r.constraint_name, r.contype)).collect();

    Ok(expected
        .iter()
        .filter(|(table, constraint, kind)| {
            !existing.contains(&((*table).to_string(), (*constraint).to_string(), (*kind).to_string()))
        })
        .map(|(table, constraint, kind)| format!("{table}.{constraint} (expected type '{kind}')"))
        .collect())
}

/// 检查核心列的可空性：列缺失或被放宽为可空都算问题。
///
/// `LEFT JOIN` 是刻意的：只做 `JOIN` 的话，"列整个缺失"在这里静默通过，而
/// [`check_missing_columns`] 只覆盖 [`CORE_COLUMNS`]（不是本清单的超集）。
async fn check_nullable_core_columns(
    pool: &Pool<Postgres>,
    expected: &[(&str, &str)],
) -> Result<Vec<String>, sqlx::Error> {
    let tables: Vec<String> = expected.iter().map(|(t, _)| (*t).to_string()).collect();
    let columns: Vec<String> = expected.iter().map(|(_, c)| (*c).to_string()).collect();

    // `is_nullable` 来自信息模式视图且经 LEFT JOIN，可能为 NULL ⇒ 不加 `!`。
    let rows = sqlx::query!(
        r#"
        SELECT t.tbl AS "tbl!", t.col AS "col!", c.is_nullable AS "is_nullable"
        FROM unnest($1::text[], $2::text[]) AS t(tbl, col)
        LEFT JOIN information_schema.columns c
          ON c.table_schema = current_schema()
         AND c.table_name = t.tbl
         AND c.column_name = t.col
        WHERE c.column_name IS NULL OR c.is_nullable = 'YES'
        "#,
        &tables,
        &columns
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| match r.is_nullable.as_deref() {
            Some("YES") => format!("{}.{} (nullable)", r.tbl, r.col),
            _ => format!("{}.{} (missing)", r.tbl, r.col),
        })
        .collect())
}

/// 检查缺失的索引
/// C-4: 批量查询——此前每组索引一条 SELECT。现在收集所有可接受名称
/// 一次性查询，在 Rust 侧判断每组是否有至少一个匹配。
async fn check_missing_indexes(
    pool: &Pool<Postgres>,
    expected_indexes: &[RequiredIndex],
) -> Result<Vec<String>, sqlx::Error> {
    // Collect all acceptable index names across all groups
    let all_names: Vec<String> =
        expected_indexes.iter().flat_map(|e| e.acceptable_names.iter().copied()).map(|n| n.to_string()).collect();

    // `pg_indexes` 同为系统视图（视图列不透传 NOT NULL），而 `indexname` 取自
    // `pg_class.relname`（catalog 名，永不为 NULL）⇒ 按 R4 断言。
    let existing: Vec<String> = sqlx::query_scalar!(
        r#"SELECT indexname AS "indexname!" FROM pg_indexes
           WHERE schemaname = current_schema() AND indexname = ANY($1)"#,
        &all_names
    )
    .fetch_all(pool)
    .await?;

    let existing_set: std::collections::HashSet<&str> = existing.iter().map(|s| s.as_str()).collect();
    let missing: Vec<String> = expected_indexes
        .iter()
        .filter(|e| !e.acceptable_names.iter().any(|name| existing_set.contains(*name)))
        .map(|e| e.display_name.to_string())
        .collect();

    Ok(missing)
}

/// 检查字段命名问题（警告级别）
/// B4.3（2026-10-15）：找出**半建/失效**的索引。
///
/// `CREATE INDEX CONCURRENTLY` 失败时 PostgreSQL 会保留该索引的目录项并置
/// `indisvalid = false`（`indisready` 可能仍为 true）—— 于是：
///   * 所有"按名字查索引在不在"的检查都会说"在"（`check_missing_indexes` 就是这种）；
///   * 优化器**不会**用它 ⇒ 相关查询退化成顺序扫描；
///   * 若是 UNIQUE 索引，**唯一性没有被强制** ⇒ 正确性问题，不只是性能问题。
///
/// 因此按 critical 处理（`passed = false`，启动路径 fail closed）。
///
/// 用 `current_schema()` 限定，与同文件其它检查一致。
async fn check_invalid_indexes(pool: &Pool<Postgres>) -> Result<Vec<String>, sqlx::Error> {
    // 单列输出（`relname || ...`）以便与同文件其它检查一样用 `query_scalar!`。
    // 按 R4 约定断言非空：`relname` 取自 `pg_class`（目录名，永不为 NULL），
    // 但经连接/表达式后 Describe 不透传 NOT NULL。
    let invalid: Vec<String> = sqlx::query_scalar!(
        r#"SELECT c.relname::text || ' (valid=false, ready=' || i.indisready::text || ')' AS "entry!"
           FROM pg_index i
           JOIN pg_class c ON c.oid = i.indexrelid
           JOIN pg_namespace n ON n.oid = c.relnamespace
           WHERE (NOT i.indisvalid OR NOT i.indisready)
             AND n.nspname = current_schema()
           ORDER BY c.relname"#
    )
    .fetch_all(pool)
    .await?;

    Ok(invalid)
}

async fn check_field_naming_issues(pool: &Pool<Postgres>) -> Result<Vec<String>, sqlx::Error> {
    let mut issues = Vec::new();

    // 检查 user_threepids 的旧字段名 (已修复，检查新字段是否存在)
    // `COUNT(*)` 无关系来源、Describe 不透传 NOT NULL（R4 ①）⇒ 断言（聚合计数永不为 NULL）。
    let has_validated_at: i64 = sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "count!" FROM information_schema.columns
           WHERE table_schema = current_schema() AND table_name = 'user_threepids' AND column_name = 'validated_at'"#
    )
    .fetch_one(pool)
    .await?;

    if has_validated_at == 0 {
        issues.push("user_threepids.validated_at - field missing (should be migrated from validated_ts)".to_string());
    }

    Ok(issues)
}

/// 详细验证报告
pub async fn detailed_report(pool: &Pool<Postgres>) -> Result<String, sqlx::Error> {
    let result = run_schema_health_check(pool, false).await?;
    Ok(format_detailed_report(&result))
}

/// 把一次检查结果渲染成 Markdown 报告。
///
/// 与 [`detailed_report`] 拆开的唯一理由是**可测**：报告的每一节都由
/// `if !vec.is_empty()` 控制，而要让真实数据库同时缺表、缺列、缺索引、缺迁移
/// 几乎不可能，这些分支在拆分前没有任何测试能走到。
fn format_detailed_report(result: &HealthCheckResult) -> String {
    let mut report = String::new();
    report.push_str("# Database Schema Health Report\n\n");

    report.push_str(&format!("## Status: {}\n\n", if result.passed { "PASSED" } else { "FAILED" }));

    report.push_str("## Metrics (DB-02)\n\n");
    let expected_physical =
        crate::baseline_tables::baseline_table_count() + crate::migration_checks::BASELINE_PARTITION_CHILD_TABLES;
    report.push_str(&format!(
        "| Metric | Value |\n|--------|-------|\n| Baseline table count | {} |\n| Actual table count | {} |\n| Baseline drift | {} |\n| Missing tables | {} |\n| Missing columns | {} |\n| Missing indexes | {} |\n| Missing constraints | {} |\n| Nullable core columns | {} |\n| Applied migrations | {} |\n| Missing migrations | {} |\n\n",
        expected_physical,
        expected_physical as i64 + result.baseline_drift,
        result.baseline_drift,
        result.missing_tables.len(),
        result.missing_columns.len(),
        result.missing_indexes.len(),
        result.missing_constraints.len(),
        result.nullable_core_columns.len(),
        result.applied_migration_count,
        result.missing_migrations.len()
    ));

    if !result.missing_tables.is_empty() {
        report.push_str("## Missing Tables\n");
        for table in &result.missing_tables {
            report.push_str(&format!("- {table}\n"));
        }
        report.push('\n');
    }

    if !result.missing_columns.is_empty() {
        report.push_str("## Missing Columns\n");
        for col in &result.missing_columns {
            report.push_str(&format!("- {col}\n"));
        }
        report.push('\n');
    }

    if !result.missing_indexes.is_empty() {
        report.push_str("## Missing Indexes\n");
        for idx in &result.missing_indexes {
            report.push_str(&format!("- {idx}\n"));
        }
        report.push('\n');
    }

    if !result.missing_constraints.is_empty() {
        report.push_str("## Missing Constraints\n");
        for constraint in &result.missing_constraints {
            report.push_str(&format!("- {constraint}\n"));
        }
        report.push('\n');
    }

    if !result.nullable_core_columns.is_empty() {
        report.push_str("## Nullable Core Columns\n");
        for column in &result.nullable_core_columns {
            report.push_str(&format!("- {column}\n"));
        }
        report.push('\n');
    }

    if !result.missing_migrations.is_empty() {
        report.push_str("## Missing Migrations\n");
        for v in &result.missing_migrations {
            report.push_str(&format!("- {v}\n"));
        }
        report.push('\n');
    }

    if !result.warnings.is_empty() {
        report.push_str("## Warnings\n");
        for warn in &result.warnings {
            report.push_str(&format!("- {warn}\n"));
        }
        report.push('\n');
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_health_check_result_default() {
        let result = HealthCheckResult::default();
        assert!(result.passed);
        assert!(result.missing_tables.is_empty());
    }

    #[test]
    fn test_health_check_result_with_issues() {
        let result = HealthCheckResult {
            passed: false,
            missing_tables: vec!["users".to_string()],
            missing_columns: vec!["events.room_id".to_string()],
            missing_indexes: vec!["idx_events_room".to_string()],
            missing_constraints: vec!["users.pk_users (expected type 'p')".to_string()],
            nullable_core_columns: vec!["events.content (nullable)".to_string()],
            invalid_indexes: vec!["idx_events_room_invalid (valid=false, ready=false)".to_string()],
            repaired_indexes: vec![],
            warnings: vec!["test warning".to_string()],
            baseline_drift: 3,
            applied_migration_count: 5,
            missing_migrations: vec![20240101000001],
        };

        assert!(!result.passed);
        assert_eq!(result.missing_tables.len(), 1);
        assert_eq!(result.invalid_indexes.len(), 1);
        assert_eq!(result.baseline_drift, 3);
        assert_eq!(result.applied_migration_count, 5);
        assert_eq!(result.missing_migrations, vec![20240101000001]);
    }

    /// 报告渲染是「有就写、没有就整节省略」，因此必须分别覆盖两端：
    /// 全部字段填充时每一节都要出现，空结果时任何一节都不许出现。
    #[test]
    fn test_format_detailed_report_renders_every_section_when_all_fields_are_populated() {
        let result = HealthCheckResult {
            passed: false,
            missing_tables: vec!["users".to_string()],
            missing_columns: vec!["events.room_id".to_string()],
            missing_indexes: vec!["idx_events_room".to_string()],
            missing_constraints: vec!["users.pk_users (expected type 'p')".to_string()],
            nullable_core_columns: vec!["events.content (nullable)".to_string()],
            invalid_indexes: vec![],
            repaired_indexes: vec![],
            warnings: vec!["test warning".to_string()],
            baseline_drift: 3,
            applied_migration_count: 5,
            missing_migrations: vec![20240101000001],
        };

        let report = format_detailed_report(&result);

        assert!(report.starts_with("# Database Schema Health Report\n\n"), "{report}");
        assert!(report.contains("## Status: FAILED"), "{report}");
        // metrics 表的「实际表数」= baseline + drift，两列都要写进同一行。
        let expected_actual = crate::baseline_tables::baseline_table_count() as i64
            + crate::migration_checks::BASELINE_PARTITION_CHILD_TABLES as i64
            + 3;
        assert!(report.contains(&format!("| Actual table count | {expected_actual} |")), "{report}");
        assert!(report.contains("| Baseline drift | 3 |"), "{report}");
        assert!(report.contains("| Missing tables | 1 |"), "{report}");
        assert!(report.contains("| Missing columns | 1 |"), "{report}");
        assert!(report.contains("| Missing indexes | 1 |"), "{report}");
        assert!(report.contains("| Missing constraints | 1 |"), "{report}");
        assert!(report.contains("| Nullable core columns | 1 |"), "{report}");
        assert!(report.contains("| Applied migrations | 5 |"), "{report}");
        assert!(report.contains("| Missing migrations | 1 |"), "{report}");
        // 各节内容（列表项）
        assert!(report.contains("## Missing Tables\n- users\n"), "{report}");
        assert!(report.contains("## Missing Columns\n- events.room_id\n"), "{report}");
        assert!(report.contains("## Missing Indexes\n- idx_events_room\n"), "{report}");
        assert!(report.contains("## Missing Constraints\n- users.pk_users (expected type 'p')\n"), "{report}");
        assert!(report.contains("## Nullable Core Columns\n- events.content (nullable)\n"), "{report}");
        assert!(report.contains("## Missing Migrations\n- 20240101000001\n"), "{report}");
        assert!(report.contains("## Warnings\n- test warning\n"), "{report}");
    }

    #[test]
    fn test_format_detailed_report_omits_empty_sections() {
        let report = format_detailed_report(&HealthCheckResult::default());

        assert!(report.contains("## Status: PASSED"), "{report}");
        assert!(report.contains("| Missing tables | 0 |"), "{report}");
        // 空集合不得留下空节 —— 否则报告会被一堆无内容的标题撑长。
        for heading in [
            "## Missing Tables",
            "## Missing Columns",
            "## Missing Indexes",
            "## Missing Constraints",
            "## Nullable Core Columns",
            "## Missing Migrations",
            "## Warnings",
        ] {
            assert!(!report.contains(heading), "{heading} 不该出现在空报告里：{report}");
        }
    }

    #[test]
    fn test_core_columns_defined() {
        assert!(CORE_COLUMNS.iter().any(|(t, c)| *t == "users" && *c == "user_id"));
        assert!(CORE_COLUMNS.iter().any(|(t, c)| *t == "events" && *c == "room_id"));
        assert!(CORE_COLUMNS.iter().any(|(t, c)| *t == "background_updates" && *c == "retry_count"));
        assert!(CORE_COLUMNS.iter().any(|(t, c)| *t == "room_retention_policies" && *c == "is_server_default"));
    }

    /// DB-02：核心表现在从 baseline schema 自动推导。
    /// 旧测试 `test_core_tables_defined` 检查 CORE_TABLES 常量，已被移除。
    /// 新测试验证 baseline 解析正确覆盖了 v10 的关键表。
    #[test]
    fn test_baseline_covers_known_core_tables() {
        let tables = baseline_tables();
        // 这些表在 v10 baseline 中必须出现。
        for required in &["users", "rooms", "events", "background_updates", "room_retention_policies"] {
            assert!(tables.contains(required), "baseline must contain '{required}' but it does not");
        }
    }

    /// 防复发守卫：`REQUIRED_INDEXES` 的每一组都必须至少有一个名字是 baseline
    /// **建出来且最终留着**的索引（`CREATE INDEX` 或具名 UNIQUE/PK 约束索引），
    /// 而不是"在任意一行里出现过"。
    ///
    /// 否则每个全新库启动时都会对不存在的索引打印虚假的 `Missing indexes`
    /// 警告（DB_REVIEW §14.5：`idx_events_room_id` 曾如此；同批发现的还有
    /// `idx_user_threepids_medium_address`，其真实名字是约束生成的
    /// `uq_user_threepids_medium_address`）。
    ///
    /// 为什么必须要求"留着"：baseline 不是只增不改的 —— 它在 `:3390` 声明
    /// `uq_room_invites_invite_code`，随后 v11-10 清理块把它 **DROP** 掉
    /// （DB_REVIEW §15.3 D6）。旧版守卫只比对"声明过"的集合：把该名字加进
    /// `REQUIRED_INDEXES` 时守卫会放行，而每个部署都会永远报缺索引。现在参考集来自
    /// `baseline_tables::baseline_index_names()`，它已扣掉 baseline 自己删掉的名字。
    #[test]
    fn required_indexes_are_created_and_kept_by_baseline() {
        let baseline = crate::baseline_tables::baseline_index_names();
        let unsatisfied: Vec<&str> = REQUIRED_INDEXES
            .iter()
            .filter(|required| !required.acceptable_names.iter().any(|name| baseline.contains(name)))
            .map(|required| required.display_name)
            .collect();
        assert!(
            unsatisfied.is_empty(),
            "REQUIRED_INDEXES lists indexes no deployment will have (spurious startup warnings): {unsatisfied:?}"
        );
    }

    /// 防复发守卫：`CORE_CONSTRAINTS` / `CORE_NOT_NULL_COLUMNS` 里的每个名字都必须
    /// 真的由 baseline 声明出来。
    ///
    /// 与 `required_indexes_are_created_and_kept_by_baseline` 同型：一个拼错的名字会让
    /// 每个部署启动时永久报"缺约束/列可空"，把真正的漂移淹没。文本检查只能拦拼写，
    /// "确实建出来"由 `db_tests` 的真 baseline 往返断言。
    #[test]
    fn core_constraints_are_created_by_baseline() {
        let missing: Vec<&str> = CORE_CONSTRAINTS
            .iter()
            .filter(|(_, name, _)| !crate::baseline_tables::baseline_sql_contains(name))
            .map(|(_, name, _)| *name)
            .collect();
        assert!(
            missing.is_empty(),
            "CORE_CONSTRAINTS lists names the baseline never declares (spurious startup failures): {missing:?}"
        );

        let missing_columns: Vec<String> = CORE_NOT_NULL_COLUMNS
            .iter()
            .filter(|(_, column)| !crate::baseline_tables::baseline_sql_contains(column))
            .map(|(table, column)| format!("{table}.{column}"))
            .collect();
        assert!(
            missing_columns.is_empty(),
            "CORE_NOT_NULL_COLUMNS lists columns the baseline never declares: {missing_columns:?}"
        );
    }

    #[test]
    fn test_core_constraints_structure() {
        assert!(!CORE_CONSTRAINTS.is_empty());
        for (table, name, kind) in CORE_CONSTRAINTS {
            assert!(!table.is_empty(), "CORE_CONSTRAINTS has an empty table name");
            assert!(!name.is_empty(), "CORE_CONSTRAINTS has an empty constraint name for {table}");
            assert!(matches!(*kind, 'p' | 'u' | 'f' | 'c'), "unexpected contype {kind} for {table}.{name}");
        }
        assert!(!CORE_NOT_NULL_COLUMNS.is_empty());
    }

    #[test]
    fn test_health_check_result_all_issues() {
        let result = HealthCheckResult {
            passed: false,
            missing_tables: vec!["users".to_string(), "rooms".to_string()],
            missing_columns: vec!["events.room_id".to_string(), "users.user_id".to_string()],
            missing_indexes: vec!["idx_events_room".to_string(), "uq_users_username".to_string()],
            missing_constraints: vec!["users.pk_users (expected type 'p')".to_string()],
            nullable_core_columns: vec!["events.content (nullable)".to_string()],
            invalid_indexes: vec![
                "idx_a_invalid (valid=false, ready=false)".to_string(),
                "idx_b_invalid (valid=false, ready=true)".to_string(),
            ],
            repaired_indexes: vec![],
            warnings: vec!["test warning 1".to_string(), "test warning 2".to_string()],
            baseline_drift: 5,
            applied_migration_count: 10,
            missing_migrations: vec![20240101000001, 20240102000001],
        };

        assert!(!result.passed);
        assert_eq!(result.missing_tables.len(), 2);
        assert_eq!(result.missing_columns.len(), 2);
        assert_eq!(result.missing_indexes.len(), 2);
        // B4.3：半建索引单独计数（`passed=false` 的 critical 来源之一）
        assert_eq!(result.invalid_indexes.len(), 2);
        assert_eq!(result.warnings.len(), 2);
        assert_eq!(result.baseline_drift, 5);
        assert_eq!(result.applied_migration_count, 10);
        assert_eq!(result.missing_migrations.len(), 2);
    }

    #[test]
    fn test_auto_repair_disabled_message() {
        assert!(!AUTO_REPAIR_DISABLED_MESSAGE.is_empty());
        assert!(AUTO_REPAIR_DISABLED_MESSAGE.contains("missing indexes"));
        assert!(AUTO_REPAIR_DISABLED_MESSAGE.contains("docker/db_migrate.sh"));
    }

    #[test]
    fn test_core_columns_table_counts() {
        // Verify that each core table has expected columns
        let users_columns: Vec<&str> = CORE_COLUMNS.iter().filter(|(t, _)| *t == "users").map(|(_, c)| *c).collect();
        assert!(users_columns.contains(&"user_id"));
        assert!(users_columns.contains(&"username"));
        assert!(users_columns.contains(&"password_hash"));

        let events_columns: Vec<&str> = CORE_COLUMNS.iter().filter(|(t, _)| *t == "events").map(|(_, c)| *c).collect();
        assert!(events_columns.contains(&"event_id"));
        assert!(events_columns.contains(&"room_id"));
        assert!(events_columns.contains(&"sender"));
    }

    #[test]
    fn test_required_indexes_structure() {
        // Verify REQUIRED_INDEXES has entries
        assert!(!REQUIRED_INDEXES.is_empty());

        // Verify each index has at least one acceptable name
        for idx in REQUIRED_INDEXES {
            assert!(!idx.acceptable_names.is_empty(), "Index {} has no acceptable names", idx.display_name);
            assert!(!idx.display_name.is_empty(), "Index has empty display_name");
        }
    }

    #[test]
    fn test_required_indexes_no_duplicates() {
        // Ensure no two REQUIRED_INDEXES entries have identical acceptable_names sets
        let names: Vec<&[&str]> = REQUIRED_INDEXES.iter().map(|idx| idx.acceptable_names).collect();
        for (i, a) in names.iter().enumerate() {
            for (j, b) in names.iter().enumerate() {
                if i != j {
                    assert_ne!(a, b, "Duplicate acceptable_names set at indices {} and {}", i, j);
                }
            }
        }
    }

    #[test]
    fn test_baseline_table_count_matches_parse() {
        let tables = baseline_tables();
        let count = crate::baseline_tables::baseline_table_count();
        assert_eq!(tables.len(), count, "baseline_tables length must match baseline_table_count");
    }

    #[test]
    fn test_baseline_table_count_is_positive() {
        let count = crate::baseline_tables::baseline_table_count();
        assert!(count > 0, "baseline_table_count must be positive");
        assert!(count >= 200, "baseline should have at least 200 tables, got {}", count);
    }
}

/// 真 baseline 上的健康检查往返（C44-0 补覆盖）。
///
/// 此前这些检查 SQL（`check_missing_tables` / `check_missing_columns` /
/// `check_missing_indexes` / `check_field_naming_issues`）**只有** CI 的
/// `schema_health_check` 二进制在跑，`cargo nextest` 侧一条都没有：模块里 12 条用例
/// 全是纯函数（结构、计数、索引清单去重），SQL 一次也不执行。R8 要的"该模块的真
/// baseline 往返"因此缺失，C44 的转换也就没有运行期证据。
///
/// STO-09 追加了 `check_missing_constraints` / `check_nullable_core_columns` 两条，
/// 这里断言的是**所有 missing/可空集合为空**（= 全部检查 SQL 的真实行为）。刻意**不**
/// 断言 `passed`：隔离 schema 是把 v12 基线直接 apply 出来的裸 schema，没有
/// `_sqlx_migrations` 记账，`check_migration_completeness` 会如实报告"缺迁移"并把
/// `passed` 置 false —— 那与本次要覆盖的表/列/索引/约束检查是两件事。
#[cfg(test)]
mod db_tests {
    use super::*;

    #[tokio::test]
    async fn baseline_satisfies_the_schema_health_checks() {
        let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
        let pool = isolated.pool();

        let result = run_schema_health_check(&pool, false).await.expect("health check must run");

        assert!(result.missing_tables.is_empty(), "baseline is missing tables: {:?}", result.missing_tables);
        assert!(result.missing_columns.is_empty(), "baseline is missing columns: {:?}", result.missing_columns);
        // D-80 修好后（`clone_table_chunk_statement` 的 phase 1e 还原 PK/UNIQUE/EXCLUDE 约束名，
        // `validate_clone` 也改为比索引名字集合），隔离 clone 与模板/`public` 同形，
        // 因此这里可以断言真正的不变量 —— 修复前这条断言必红（实测 5 组约束索引被改名）。
        assert!(result.missing_indexes.is_empty(), "baseline is missing indexes: {:?}", result.missing_indexes);
        // STO-09：完整性约束与 NOT NULL 也必须由真 baseline 全部满足，否则新检查只是空转。
        assert!(
            result.missing_constraints.is_empty(),
            "baseline is missing core constraints: {:?}",
            result.missing_constraints
        );
        assert!(
            result.nullable_core_columns.is_empty(),
            "baseline has nullable core columns: {:?}",
            result.nullable_core_columns
        );
        let expected_physical =
            baseline_tables().len() as i64 + crate::migration_checks::BASELINE_PARTITION_CHILD_TABLES as i64;
        assert!(
            result.baseline_drift.abs() <= 10,
            "baseline drift too large: {} (baseline {} vs actual {})",
            result.baseline_drift,
            expected_physical,
            result.baseline_drift + expected_physical
        );
    }

    /// 反向自证：换成一张不存在的表后必须**变红**（否则上面那条断言只是空转）。
    #[tokio::test]
    async fn missing_table_is_reported() {
        let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
        let pool = isolated.pool();

        let missing = check_missing_tables(&pool, &["definitely_not_a_table_xyz"]).await.expect("query must run");
        assert_eq!(missing, vec!["definitely_not_a_table_xyz".to_string()]);
    }

    /// STO-09 反向自证：不存在 / 类型不符的约束都必须被报出来，否则
    /// `missing_constraints` 恒为空。合成一条用例，避免新增重复的测试骨架。
    #[tokio::test]
    async fn constraint_checks_report_missing_and_wrong_type() {
        let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
        let pool = isolated.pool();

        let missing = check_missing_constraints(
            &pool,
            &[("users", "definitely_not_a_constraint_xyz", 'p'), ("users", "pk_users", 'f')],
        )
        .await
        .expect("query must run");
        assert_eq!(
            missing,
            vec![
                "users.definitely_not_a_constraint_xyz (expected type 'p')".to_string(),
                "users.pk_users (expected type 'f')".to_string(),
            ]
        );
    }

    /// STO-09 反向自证：可空列与被整列删掉都必须被识别（`LEFT JOIN` 分支不能静默通过）。
    #[tokio::test]
    async fn nullable_core_columns_report_nullable_and_missing() {
        let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
        let pool = isolated.pool();

        let issues =
            check_nullable_core_columns(&pool, &[("users", "password_hash"), ("users", "definitely_not_a_column_xyz")])
                .await
                .expect("query must run");
        assert_eq!(
            issues,
            vec![
                "users.password_hash (nullable)".to_string(),
                "users.definitely_not_a_column_xyz (missing)".to_string()
            ]
        );
    }
}
