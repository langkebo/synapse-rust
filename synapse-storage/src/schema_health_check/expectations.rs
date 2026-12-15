//! Schema 健康检查的期望清单（核心字段/约束/NOT NULL/必需索引）。
//!
//! 2026-12-15：按 CQ-04 从 `schema_health_check.rs` 拆出，纯数据表不含逻辑。

pub(super) const AUTO_REPAIR_DISABLED_MESSAGE: &str =
    "Schema health check detected missing indexes. Apply the managed migrations via docker/db_migrate.sh instead of repairing schema at runtime.";

/// 核心字段定义 (表名, 字段名)
///
/// 这些是必须在每张核心表中存在的业务关键字段。表名清单本身是从
/// baseline schema 自动推导的（见 [`crate::baseline_tables`]），但每张表的
/// 关键字段仍然需要手工维护——因为哪些列是"业务关键"是一个
/// 语义判断，不是 schema 结构问题。
pub(super) const CORE_COLUMNS: &[(&str, &str)] = &[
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
pub(super) const CORE_CONSTRAINTS: &[(&str, &str, char)] = &[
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
pub(super) const CORE_NOT_NULL_COLUMNS: &[(&str, &str)] = &[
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

pub(super) struct RequiredIndex {
    pub(super) display_name: &'static str,
    pub(super) acceptable_names: &'static [&'static str],
}

/// 必需索引定义。
///
/// `acceptable_names` 允许兼容旧迁移和约束自动生成的唯一索引名，
/// 避免数据库已经具备等价索引时仍然报“缺失索引”。
pub(super) const REQUIRED_INDEXES: &[RequiredIndex] = &[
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
