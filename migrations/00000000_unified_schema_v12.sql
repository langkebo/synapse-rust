-- 2026-09-17 DB review：下列 5 个 `*_id` 命名的外键曾被同一段 DO 块**重复添加**到
-- 已经存在同名同义约束的列上（`fk_devices_user` / `fk_access_tokens_user` /
-- `fk_refresh_tokens_user` / `fk_room_memberships_room` / `fk_room_memberships_user`
-- 已在 CREATE TABLE 内联声明）。同一列挂两个外键 = 两侧删除动作都会触发，
-- 且会让「约束是否存在」的意图检查失效（`fk_events_room` 的 NO ACTION 就是这样
-- 被 `fk_events_room_id` 的 CASCADE 静默压过的）。已全部删除，只保留内联约束。
-- 守卫：scripts/check_baseline_consolidation.py 的 duplicate_foreign_keys()。

-- ============================================================================
-- synapse-rust 统一数据库架构 v12.0.0
-- 创建日期: 2026-08-31（v11 复制自 v10；2026-09-16 升为 v12）
--
-- 版本历史:
--   v7.0.0 (2026-05-15): 初始 v7 基线
--   v8.0.0 (2026-06-04): 统一合并所有迁移变更，消除重复表定义
--   v9.0.0 (2026-06-07): 折入 post-v8 delta 修复
--   v10.0.0 (2026-06-07): 折入 TIMESTAMPTZ→BIGINT 统一修复
--   v11.0.0 (2026-08-31): v10 + Matrix 协议合规 + events 分区 + 触发器同步
--   v12.0.1 (2026-09-17): 修复 7 处 integer PK → BIGSERIAL (issue ⑦)；
--                         修复 fk_events_room ON DELETE NO ACTION → CASCADE (issue ⑤)；
--                         server_notices.user_id / widgets.room_id 改为 NOT NULL (issue ⑥)；
--                         新增 17 个 FK 列缺失索引 (issue ④)
--                         每个对象在文件中只保留一份定义
--   v12.0.2 (2026-11-06): idx_events_sync_covering 的 INCLUDE 去掉 content
--                         （BE-12：btree v4 单索引元组 2704B 上限让大事件写不进去）；
--                         旧定义在基线重放时由 DO 块重建
--   v12.0.3 (2026-11-12): idx_events_friend_list 改为 (room_id, state_key,
--                         origin_server_ts DESC) WHERE event_type='m.friends.list'
--                         （W5：好友列表按 shard 存储，旧定义缺 state_key 维度）；
--                         旧定义与 indisvalid=FALSE 残骸在基线重放时由 DO 块自愈重建。
--                         语义由 tests/unit/migration_consistency_tests.rs 守卫
--   v12.0.4 (2026-11-14): B7 新增 sliding_sync_rooms.room_type（取自 m.room.create 的
--                         content.type）；B9 把 sliding_sync_tokens 的唯一键从
--                         (user_id, device_id, COALESCE(conn_id,'')) 改为 token（每轮插新行）。
--                         两处都是"改既有表形态"，已部署库靠 ADD COLUMN IF NOT EXISTS
--                         与 DROP INDEX IF EXISTS 自愈（基线重放是 add-only）
--   v12.0.5 (2026-12-05): WEB-07 新增 saml_pending_bindings（一次性账号绑定令牌）；
--                         saml_user_mapping 增加 bound_via / bound_ts 与 user_id 索引。
--                         既有表靠 ADD COLUMN IF NOT EXISTS 自愈。
--   v12.0.6 (2026-12-13): 42 张表的 updated_ts 收敛为 NOT NULL + 默认值（存量库
--                         重放时由文件末尾的 DO 块自愈）；saml_logout_requests 补
--                         idp_entity_id / expires_at。见该段注释里的 500 事故。
--
-- 不变式（tests/unit/migration_consistency_tests.rs 守着前两条）:
--   - migrations/ 下只允许存在一个 `00000000_unified_schema_v*.sql` 基线
--   - 同一张表/同一个索引名在本文件中只能出现一次；重复段落在
--     `IF NOT EXISTS` 语义下整体空转，会让"文件多长"与"实际 schema"脱钩
--   - 约束类对象没有 IF NOT EXISTS，必须包在 DO $$ ... pg_constraint 判空里
--
-- 主要变更 (v10):
--   - key_rotation_log.rotated_at 改 BIGINT 毫秒
--   - key_rotation_state.rotated_at 改 BIGINT 毫秒
--   - megolm_key_shares.shared_at 改 BIGINT 毫秒
--   - schema_migrations.executed_at 改 BIGINT 毫秒
--
-- 主要变更 (v9):
--   - user_threepids.validated_ts -> validated_at (m-30)
--   - email_verification_tokens.expires_at/created_ts 改 BIGINT 毫秒 (m-28)
--   - burn_after_read_pending.delete_at -> delete_ts (m-29)
--   - push_device.last_used_at 改 BIGINT 毫秒 (m-27)
--   - idx_burn_pending_delete_at -> idx_burn_pending_delete_ts (跟随 m-29)
--
-- 主要变更 (v8):
--   - 移除 19 个已 DROP 的冗余表
--   - 移除 Folded Delta 中的重复表定义
--   - 所有 ALTER TABLE 变更内联到表定义
--   - voice_usage_stats 使用 20260517 版本
--   - user_privacy_settings 合并 visibility 列
--   - spam_check_results / third_party_rule_results 移除冗余列 (m-26)
--   - CAS 表使用 _at 后缀
--   - 新增 burn_after_read, key_rotation, megolm_session_keys 等表
--   - 整合所有索引、视图、外键、触发器、默认数据
--
-- 规范:
--   - NOT NULL 时间戳使用 _ts 后缀 (BIGINT 毫秒)
--   - 可空时间戳使用 _at 后缀 (BIGINT 毫秒)
--   - 布尔字段使用 is_ 前缀
--   - 所有 CREATE TABLE 使用 IF NOT EXISTS
--   - 所有 CREATE INDEX 使用 IF NOT EXISTS
-- ============================================================================
--no-transaction

SET TIME ZONE 'UTC';

-- ============================================================================
-- Extensions
-- ============================================================================

CREATE EXTENSION IF NOT EXISTS pgcrypto;
CREATE EXTENSION IF NOT EXISTS pg_trgm;

-- ============================================================================
-- Helper Functions
-- ============================================================================

CREATE OR REPLACE FUNCTION update_updated_ts_column()
RETURNS TRIGGER AS $$
BEGIN
    NEW.updated_ts = EXTRACT(EPOCH FROM NOW())::BIGINT * 1000;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- ============================================================================
-- Sequences
-- ============================================================================

CREATE SEQUENCE IF NOT EXISTS sliding_sync_pos_seq;
CREATE SEQUENCE IF NOT EXISTS to_device_stream_id_seq;
CREATE SEQUENCE IF NOT EXISTS events_stream_ordering_seq;
-- STO-34b 阶段 1：`room_memberships` 改为 HASH(room_id) 分区表后，`BIGSERIAL` 在分区
-- 父表上的行为依赖 PG 版本，因此显式建序列 + 列默认值（保持历史序列名不变，
-- 存量库重放基线时 `IF NOT EXISTS` 直接复用原 BIGSERIAL 创建的 `room_memberships_id_seq`）。
CREATE SEQUENCE IF NOT EXISTS room_memberships_id_seq;
-- 2026-10-29（UG-7 catch-up）：`room_sticky_events.revision` 的单调序列。
-- 用它而不是挂钟 `updated_ts` 作联邦补发位点：同一毫秒内的两次置顶、以及回拨的时钟
-- 都会让 `updated_ts` 并列或倒退，位点因此会漏发（详见 `StickyEventStorage` 的注释）。
CREATE SEQUENCE IF NOT EXISTS room_sticky_events_revision_seq;

-- ============================================================================
-- Part 1: Core User Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS users (
    user_id TEXT NOT NULL,
    username TEXT NOT NULL,
    password_hash TEXT,
    is_admin BOOLEAN DEFAULT FALSE,
    is_guest BOOLEAN DEFAULT FALSE,
    is_shadow_banned BOOLEAN DEFAULT FALSE,
    is_deactivated BOOLEAN DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    displayname TEXT,
    avatar_url TEXT,
    email TEXT,
    phone TEXT,
    generation BIGINT DEFAULT 0,
    consent_version TEXT,
    appservice_id TEXT,
    user_type TEXT,
    invalid_update_at BIGINT,
    migration_state TEXT,
    password_changed_ts BIGINT,
    failed_login_attempts INTEGER DEFAULT 0,
    locked_until BIGINT,
    CONSTRAINT pk_users PRIMARY KEY (user_id),
    CONSTRAINT uq_users_username UNIQUE (username)
);

CREATE TABLE IF NOT EXISTS user_threepids (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    medium TEXT NOT NULL,
    address TEXT NOT NULL,
    validated_at BIGINT,
    added_ts BIGINT NOT NULL,
    is_verified BOOLEAN DEFAULT FALSE,
    verification_token TEXT,
    verification_expires_at BIGINT,
    CONSTRAINT pk_user_threepids PRIMARY KEY (id),
    CONSTRAINT uq_user_threepids_medium_address UNIQUE (medium, address),
    CONSTRAINT fk_user_threepids_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS devices (
    device_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    display_name TEXT,
    device_key JSONB,
    last_seen_ts BIGINT,
    last_seen_ip TEXT,
    created_ts BIGINT NOT NULL,
    first_seen_ts BIGINT NOT NULL,
    user_agent TEXT,
    appservice_id TEXT,
    ignored_user_list TEXT,
    CONSTRAINT pk_devices PRIMARY KEY (user_id, device_id),
    CONSTRAINT fk_devices_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS access_tokens (
    id BIGSERIAL,
    token_hash TEXT NOT NULL,
    token TEXT,
    user_id TEXT NOT NULL,
    device_id TEXT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    last_used_ts BIGINT,
    user_agent TEXT,
    ip_address TEXT,
    is_revoked BOOLEAN DEFAULT FALSE,
    CONSTRAINT pk_access_tokens PRIMARY KEY (id),
    CONSTRAINT uq_access_tokens_token_hash UNIQUE (token_hash),
    CONSTRAINT fk_access_tokens_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE,
    CONSTRAINT fk_access_tokens_device FOREIGN KEY (user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE NOT VALID
);

CREATE TABLE IF NOT EXISTS refresh_tokens (
    id BIGSERIAL,
    token_hash TEXT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT,
    access_token_id TEXT,
    scope TEXT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    last_used_ts BIGINT,
    use_count INTEGER DEFAULT 0,
    is_revoked BOOLEAN DEFAULT FALSE,
    revoked_reason TEXT,
    client_info JSONB,
    ip_address TEXT,
    user_agent TEXT,
    CONSTRAINT pk_refresh_tokens PRIMARY KEY (id),
    CONSTRAINT uq_refresh_tokens_token_hash UNIQUE (token_hash),
    CONSTRAINT fk_refresh_tokens_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE,
    CONSTRAINT fk_refresh_tokens_device FOREIGN KEY (user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE NOT VALID
);

CREATE TABLE IF NOT EXISTS token_blacklist (
    id BIGSERIAL,
    token_hash TEXT NOT NULL,
    token TEXT,
    token_type TEXT DEFAULT 'access',
    user_id TEXT,
    is_revoked BOOLEAN DEFAULT TRUE,
    reason TEXT,
    expires_at BIGINT,
    CONSTRAINT pk_token_blacklist PRIMARY KEY (id),
    CONSTRAINT uq_token_blacklist_token_hash UNIQUE (token_hash),
    CONSTRAINT fk_token_blacklist_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE SET NULL NOT VALID
);

CREATE TABLE IF NOT EXISTS user_privacy_settings (
    user_id VARCHAR(255) NOT NULL PRIMARY KEY,
    profile_visibility TEXT NOT NULL DEFAULT 'public',
    avatar_visibility TEXT NOT NULL DEFAULT 'public',
    displayname_visibility TEXT NOT NULL DEFAULT 'public',
    presence_visibility TEXT NOT NULL DEFAULT 'contacts',
    room_membership_visibility TEXT NOT NULL DEFAULT 'contacts',
    id BIGSERIAL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT
);

CREATE TABLE IF NOT EXISTS user_settings (
    user_id TEXT PRIMARY KEY,
    theme TEXT,
    language TEXT,
    time_zone TEXT,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT fk_user_settings_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS rooms (
    room_id TEXT NOT NULL,
    creator TEXT,
    is_public BOOLEAN DEFAULT FALSE,
    room_version TEXT DEFAULT '6',
    created_ts BIGINT NOT NULL,
    last_activity_ts BIGINT,
    is_federated BOOLEAN DEFAULT TRUE,
    has_guest_access BOOLEAN DEFAULT FALSE,
    join_rules TEXT DEFAULT 'invite',
    history_visibility TEXT DEFAULT 'shared',
    name TEXT,
    topic TEXT,
    avatar_url TEXT,
    canonical_alias TEXT,
    visibility TEXT DEFAULT 'private',
    CONSTRAINT pk_rooms PRIMARY KEY (room_id),
    CONSTRAINT ck_rooms_join_rules_valid
        CHECK (join_rules IS NULL OR join_rules IN ('invite', 'public', 'knock', 'restricted')),
    CONSTRAINT ck_rooms_history_visibility_valid
        CHECK (history_visibility IS NULL OR history_visibility IN ('shared', 'invited', 'joined', 'world_readable')),
    CONSTRAINT ck_rooms_visibility_valid
        CHECK (visibility IS NULL OR visibility IN ('public', 'private')),
    -- Digits/dot form instead of a hard-coded 1..11 whitelist: the capability map
    -- (`synapse-common/src/room_versions.rs`) marks v12/v13 as joinable/federatable
    -- (`stable_parse_only`), and a federated join writes the remote room version
    -- straight into `rooms.room_version`
    -- (`synapse-services/src/room/membership/federation.rs`: make_join -> create_room).
    -- A 1..11 whitelist therefore rejects a legitimate v12+ join with a CHECK
    -- violation. Folded from the deleted
    -- `20260904050000_extend_room_version_check.sql`; the `_v2` constraint name was
    -- NOT kept (unreleased project, no compatibility residue).
    CONSTRAINT ck_rooms_room_version_valid
        CHECK (room_version IS NULL OR room_version ~ '^[0-9]+(\.[0-9]+)*$'),
    CONSTRAINT ck_rooms_timestamps_nonneg
        CHECK (created_ts >= 0 AND (last_activity_ts IS NULL OR last_activity_ts >= 0))
);

CREATE TABLE IF NOT EXISTS user_directory (
    user_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    visibility TEXT NOT NULL DEFAULT 'private',
    added_by TEXT,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_user_directory PRIMARY KEY (user_id, room_id),
    CONSTRAINT fk_user_directory_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE,
    CONSTRAINT fk_user_directory_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);


CREATE TABLE IF NOT EXISTS account_validity (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    is_valid BOOLEAN DEFAULT TRUE,
    last_check_at BIGINT,
    expiration_at BIGINT,
    renewal_token TEXT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_account_validity PRIMARY KEY (id),
    CONSTRAINT uq_account_validity_user UNIQUE (user_id)
);

-- ============================================================================
-- Part 2: Room Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS room_memberships (
    id BIGINT NOT NULL DEFAULT nextval('room_memberships_id_seq'::regclass),
    room_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    membership TEXT NOT NULL,
    joined_ts BIGINT,
    invited_ts BIGINT,
    left_ts BIGINT,
    banned_ts BIGINT,
    sender TEXT,
    reason TEXT,
    event_id TEXT,
    event_type TEXT,
    display_name TEXT,
    avatar_url TEXT,
    is_banned BOOLEAN DEFAULT FALSE,
    invite_token TEXT,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    join_reason TEXT,
    banned_by TEXT,
    ban_reason TEXT,
    CONSTRAINT pk_room_memberships PRIMARY KEY (room_id, id),
    CONSTRAINT uq_room_memberships_room_user UNIQUE (room_id, user_id),
    CONSTRAINT fk_room_memberships_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
    CONSTRAINT fk_room_memberships_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
) PARTITION BY HASH (room_id);

-- STO-34b 阶段 1：`room_memberships` 的 16 个 HASH 分区。
-- 只在父表确实是分区表（relkind='p'）时才建分区：存量库里的 `room_memberships`
-- 仍是普通表（relkind='r'），此时跳过而不是报错；存量库改分区走
-- `scripts/migration/partition_room_memberships.sql`（重建表后重放基线即可）。
DO $$
DECLARE
    part_no INT;
BEGIN
    IF EXISTS (
        SELECT 1
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'room_memberships'
          AND c.relkind = 'p'
          AND n.nspname = current_schema()
    ) THEN
        FOR part_no IN 0..15 LOOP
            EXECUTE format(
                'CREATE TABLE IF NOT EXISTS room_memberships_p%s PARTITION OF room_memberships '
                'FOR VALUES WITH (MODULUS 16, REMAINDER %s)',
                part_no, part_no
            );
        END LOOP;
    END IF;
END $$;

CREATE TABLE IF NOT EXISTS events (
    event_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    event_type TEXT NOT NULL,
    content JSONB NOT NULL,
    origin_server_ts BIGINT NOT NULL,
    state_key TEXT,
    is_redacted BOOLEAN DEFAULT FALSE,
    redacted_at BIGINT,
    redacted_by TEXT,
    transaction_id TEXT,
    depth BIGINT,
    prev_events JSONB,
    auth_events JSONB,
    signatures JSONB,
    hashes JSONB,
    unsigned JSONB DEFAULT '{}',
    processed_at BIGINT,
    not_before BIGINT DEFAULT 0,
    status TEXT,
    origin TEXT,
    user_id TEXT,
    redacts TEXT,
    stream_ordering BIGINT DEFAULT nextval('events_stream_ordering_seq'),
    CONSTRAINT pk_events PRIMARY KEY (event_id),
    -- DB-04-b: replaced CASCADE with NO ACTION to avoid AccessExclusiveLock
    -- on events during room deletion. Rust layer (RoomStorage::delete_room)
    -- is responsible for batched cleanup in 1000-row chunks.
    -- 显式 NO ACTION：**不是**遗漏，而是 DB-04-b 的设计前提。
    -- Fix issue ⑤: `ON DELETE NO ACTION` → `ON DELETE CASCADE`.
    -- NO ACTION required `RoomStorage::delete_room` to batch-delete all events
    -- (1000-row batches) before removing the room, to avoid an AccessExclusiveLock
    -- on the full events table blocking reads/writes — and even then the CASCADE
    -- semantics had to be manually replicated in Rust code. With CASCADE the
    -- database guarantees the same consistency; delete_room no longer needs the
    -- batch loop. See docs/audit/DB_REVIEW_2026-09-17.md §5.
    CONSTRAINT fk_events_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
) PARTITION BY HASH (event_id);
ALTER SEQUENCE events_stream_ordering_seq OWNED BY events.stream_ordering;

-- STO-34b 阶段 2：`events` 按 HASH(event_id) 16 分区。
--   * `PK(event_id)` 天然包含分区键，HASH 分区下合法；
--   * 4 个入向外键（state_groups / event_to_state_groups / state_group_state /
--     event_search）与自引用 `fk_events_redacted_by` 均不受影响；
--   * 生产侧 `ON CONFLICT (event_id)` 的冲突目标含分区键，仍可用；
--   * 代价：房间时间线按 `room_id` 查询会跨 16 分区走 MergeAppend。
-- 新库在此直接建成分区表；存量普通表由
-- `scripts/migration/partition_events.sql` 一次性转换（PostgreSQL 不支持
-- `ALTER TABLE ... PARTITION BY`）。
--
-- 守卫与 room_memberships 一致：只有父表已是分区表（relkind='p'）时才创建子分区，
-- 这样在尚未转换的存量库上重放基线不会报错。
DO $$
DECLARE part_no INT;
BEGIN
    IF EXISTS (
        SELECT 1 FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'events'
          AND c.relkind = 'p'
          AND n.nspname = current_schema()
    ) THEN
        FOR part_no IN 0..15 LOOP
            EXECUTE format(
                'CREATE TABLE IF NOT EXISTS events_p%s PARTITION OF events '
                'FOR VALUES WITH (MODULUS 16, REMAINDER %s)',
                part_no, part_no
            );
        END LOOP;
    END IF;
END $$;

-- B-8: soft-fail flag for duplicate events (folded from
-- `20260906010000_add_events_soft_failed.sql`).
--
-- Replaces the hard-delete pattern in txn_dedup.rs, where losing duplicates
-- from concurrent client txn_id races were physically deleted, risking FK
-- violations, broken prev_events DAG chains, and audit/compliance loss.
-- Consumer read paths filter `WHERE soft_failed = FALSE`; the row and its FK
-- children are retained so a retention job can purge them later.
--
-- NOTE: `20260906010000` also issues `CREATE INDEX CONCURRENTLY IF NOT EXISTS
-- idx_events_stream_ordering ON events (room_id, stream_ordering DESC) WHERE
-- soft_failed = FALSE`, but this baseline already defines
-- `idx_events_stream_ordering` as `ON events(stream_ordering)` further below,
-- so that partial index is silently never created on a baseline-built database
-- (IF NOT EXISTS matches the existing name). The name is therefore NOT repeated
-- here; the hot path is covered by `idx_events_room_stream_ordering_not_redacted`
-- plus the soft-fail filter.
ALTER TABLE events ADD COLUMN IF NOT EXISTS soft_failed BOOLEAN NOT NULL DEFAULT FALSE;

-- Partial index for the soft-fail aware consumer read path:
--   `SELECT ... FROM events WHERE room_id = $1 AND soft_failed = FALSE ORDER BY ...`
CREATE INDEX IF NOT EXISTS idx_events_room_soft_failed
    ON events (room_id, soft_failed)
    WHERE soft_failed = FALSE;

CREATE TABLE IF NOT EXISTS event_relations (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    relates_to_event_id TEXT NOT NULL,
    relation_type TEXT NOT NULL,
    sender TEXT NOT NULL,
    origin_server_ts BIGINT NOT NULL,
    content JSONB NOT NULL DEFAULT '{}',
    is_redacted BOOLEAN NOT NULL DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    CONSTRAINT fk_event_relations_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS room_summaries (
    id BIGSERIAL,
    room_id TEXT NOT NULL,
    room_type TEXT,
    name TEXT,
    topic TEXT,
    avatar_url TEXT,
    canonical_alias TEXT,
    join_rules TEXT NOT NULL DEFAULT 'invite',
    history_visibility TEXT NOT NULL DEFAULT 'shared',
    guest_access TEXT NOT NULL DEFAULT 'forbidden',
    is_direct BOOLEAN NOT NULL DEFAULT FALSE,
    is_space BOOLEAN NOT NULL DEFAULT FALSE,
    is_encrypted BOOLEAN NOT NULL DEFAULT FALSE,
    member_count BIGINT DEFAULT 0,
    joined_member_count BIGINT DEFAULT 0,
    invited_member_count BIGINT DEFAULT 0,
    hero_users JSONB NOT NULL DEFAULT '[]',
    last_event_id TEXT,
    last_event_ts BIGINT,
    last_message_ts BIGINT,
    unread_notifications BIGINT NOT NULL DEFAULT 0,
    unread_highlight BIGINT NOT NULL DEFAULT 0,
    updated_ts BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_room_summaries PRIMARY KEY (room_id),
    CONSTRAINT uq_room_summaries_id UNIQUE (id),
    CONSTRAINT fk_room_summaries_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
    CONSTRAINT ck_room_summaries_join_rules_valid
        CHECK (join_rules IN ('invite', 'public', 'knock', 'restricted')),
    CONSTRAINT ck_room_summaries_history_visibility_valid
        CHECK (history_visibility IN ('shared', 'invited', 'joined', 'world_readable')),
    CONSTRAINT ck_room_summaries_guest_access_valid
        CHECK (guest_access IN ('can_join', 'forbidden')),
    CONSTRAINT ck_room_summaries_member_count_nonneg
        CHECK (member_count >= 0 AND joined_member_count >= 0 AND invited_member_count >= 0),
    CONSTRAINT ck_room_summaries_unread_nonneg
        CHECK (unread_notifications >= 0 AND unread_highlight >= 0)
);

CREATE TABLE IF NOT EXISTS room_summary_members (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    display_name TEXT,
    avatar_url TEXT,
    membership TEXT NOT NULL,
    is_hero BOOLEAN NOT NULL DEFAULT FALSE,
    last_active_ts BIGINT,
    updated_ts BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT uq_room_summary_members_room_user UNIQUE (room_id, user_id),
    -- P0-2: removed DEFERRABLE INITIALLY DEFERRED on these FKs. The deferred
    -- check hid data drift between room_memberships and room_summary_members:
    -- the service layer was writing both tables via independent auto-commits,
    -- and the FK check fired only at COMMIT (which never happened for the
    -- summary table). Removing DEFERRABLE makes violations surface immediately
    -- so the application layer can react — see the matching
    -- `20260831070000_room_summary_members_fk_not_deferred.sql` migration
    -- for the runtime change.
    CONSTRAINT fk_room_summary_members_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
    CONSTRAINT fk_room_summary_members_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS room_summary_state (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    state_key TEXT NOT NULL,
    event_id TEXT,
    content JSONB NOT NULL DEFAULT '{}',
    updated_ts BIGINT NOT NULL,
    CONSTRAINT uq_room_summary_state_room_type_state UNIQUE (room_id, event_type, state_key),
    CONSTRAINT fk_room_summary_state_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS room_summary_stats (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL UNIQUE,
    total_events BIGINT NOT NULL DEFAULT 0,
    total_state_events BIGINT NOT NULL DEFAULT 0,
    total_messages BIGINT NOT NULL DEFAULT 0,
    total_media BIGINT NOT NULL DEFAULT 0,
    storage_size BIGINT NOT NULL DEFAULT 0,
    last_updated_ts BIGINT NOT NULL,
    CONSTRAINT fk_room_summary_stats_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS room_summary_update_queue (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    state_key TEXT,
    priority INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    created_ts BIGINT NOT NULL,
    processed_ts BIGINT,
    error_message TEXT,
    retry_count INTEGER NOT NULL DEFAULT 0,
    CONSTRAINT fk_room_summary_update_queue_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS room_directory (
    id BIGSERIAL,
    room_id TEXT NOT NULL,
    is_public BOOLEAN DEFAULT TRUE,
    is_searchable BOOLEAN DEFAULT TRUE,
    app_service_id TEXT,
    added_ts BIGINT NOT NULL,
    CONSTRAINT pk_room_directory PRIMARY KEY (id),
    CONSTRAINT uq_room_directory_room UNIQUE (room_id),
    CONSTRAINT fk_room_directory_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS room_aliases (
    room_alias TEXT NOT NULL,
    room_id TEXT NOT NULL,
    server_name TEXT NOT NULL DEFAULT '',
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_room_aliases PRIMARY KEY (room_alias),
    CONSTRAINT fk_room_aliases_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS room_events (
    id BIGSERIAL PRIMARY KEY,
    event_id VARCHAR(255) NOT NULL,
    room_id VARCHAR(255) NOT NULL,
    sender VARCHAR(255) NOT NULL,
    event_type VARCHAR(255) NOT NULL,
    state_key VARCHAR(255),
    content JSONB NOT NULL DEFAULT '{}',
    prev_event_id VARCHAR(255),
    origin_server_ts BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT uq_room_events_event UNIQUE (event_id)
);

CREATE TABLE IF NOT EXISTS room_invites (
    id BIGSERIAL,
    room_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    invite_code TEXT,
    inviter_user_id TEXT,
    invitee_email TEXT,
    invitee_user_id TEXT,
    is_used BOOLEAN NOT NULL DEFAULT FALSE,
    is_revoked BOOLEAN NOT NULL DEFAULT FALSE,
    used_ts BIGINT,
    revoked_at BIGINT,
    revoked_reason TEXT,
    CONSTRAINT pk_room_invites PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS room_invite_blocklist (
    id BIGSERIAL,
    room_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_room_invite_blocklist PRIMARY KEY (id),
    CONSTRAINT uq_room_invite_blocklist_room_user UNIQUE (room_id, user_id),
    CONSTRAINT fk_room_invite_blocklist_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS room_invite_allowlist (
    id BIGSERIAL,
    room_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_room_invite_allowlist PRIMARY KEY (id),
    CONSTRAINT uq_room_invite_allowlist_room_user UNIQUE (room_id, user_id),
    CONSTRAINT fk_room_invite_allowlist_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS global_invite_blocklist (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    -- Q1（2026-10-16）：per-user 端点（`POST …/invite/blocklist/{user_id}`）的审计归因。
    -- 两列**可空**：整体替换端点与存量行都不写它们 ⇒ 老数据零迁移成本。
    reason TEXT,
    created_by TEXT,
    CONSTRAINT pk_global_invite_blocklist PRIMARY KEY (id),
    CONSTRAINT uq_global_invite_blocklist_user UNIQUE (user_id)
);

CREATE TABLE IF NOT EXISTS global_invite_allowlist (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    -- 同 blocklist：per-user 端点的审计归因（可空）。
    reason TEXT,
    created_by TEXT,
    CONSTRAINT pk_global_invite_allowlist PRIMARY KEY (id),
    CONSTRAINT uq_global_invite_allowlist_user UNIQUE (user_id)
);

-- ⚠️ 上面两条 `CREATE TABLE IF NOT EXISTS` 对**已存在**这两张表的库（本机 public、老库）
-- **不会**加列，所以必须再补一次幂等 ALTER —— 否则老库重放基线后，per-user 端点会报
-- `column "reason" does not exist`。全新库上这四条是 no-op。
ALTER TABLE global_invite_blocklist ADD COLUMN IF NOT EXISTS reason TEXT;
ALTER TABLE global_invite_blocklist ADD COLUMN IF NOT EXISTS created_by TEXT;
ALTER TABLE global_invite_allowlist ADD COLUMN IF NOT EXISTS reason TEXT;
ALTER TABLE global_invite_allowlist ADD COLUMN IF NOT EXISTS created_by TEXT;

CREATE TABLE IF NOT EXISTS room_tags (
    id BIGSERIAL PRIMARY KEY,
    user_id VARCHAR(255) NOT NULL,
    room_id VARCHAR(255) NOT NULL,
    tag VARCHAR(255) NOT NULL,
    order_value DOUBLE PRECISION,
    created_ts BIGINT NOT NULL,
    CONSTRAINT uq_room_tags_user_room_tag UNIQUE (user_id, room_id, tag)
);

CREATE TABLE IF NOT EXISTS room_sticky_events (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    is_sticky BOOLEAN NOT NULL DEFAULT TRUE,
    -- MSC4354 / 上游 changelog 20324：置顶是可**过期**的。
    --   `sticky_duration_ms` 是客户端请求的置顶时长（上限 1h，见
    --   `StickyEventStorage::MAX_STICKY_DURATION_MS`）；`expires_at` 是服务端
    --   实际追踪的失效时刻（= 写入时刻 + duration）。
    --   NULL 语义：`sticky_duration_ms IS NULL` ⇒ 调用方未请求过期；
    --   `expires_at IS NULL` ⇒ 永不过期。两者必须同时为 NULL 或同时非 NULL
    --   （由 `ck_room_sticky_events_expiry_pair` 强制），否则会出现
    --   「上报了时长却永不失效」这种上报值与追踪值不一致的状态 —— 那正是 20324 修的缺陷。
    sticky_duration_ms BIGINT,
    expires_at BIGINT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    -- 联邦补发位点（UG-7 catch-up #20165）：每次写入（含清除）都递增，配对
    -- `room_sticky_event_destinations.last_revision` 构成 per-destination 游标。
    revision BIGINT NOT NULL DEFAULT nextval('room_sticky_events_revision_seq'),
    CONSTRAINT uq_room_sticky_events_room_user_type UNIQUE (room_id, user_id, event_type),
    CONSTRAINT ck_room_sticky_events_expiry_pair CHECK (
        (sticky_duration_ms IS NULL) = (expires_at IS NULL)
    ),
    CONSTRAINT ck_room_sticky_events_duration_positive CHECK (
        sticky_duration_ms IS NULL OR sticky_duration_ms > 0
    ),
    -- ⚠️ `user_id` **不**外键到 `users`（2026-10-29，UG-7）：远端置顶以 origin
    --   服务器名（裸 server name，不带 `@`）作为 `user_id` 写入**房级行**，那种值
    --   在 `users` 里不存在。旧 `fk_room_sticky_events_user` 会把这类行判成外键违约
    --   直接拒绝 ⇒ 远端置顶**从未落库**（只剩 `federation_inbound_sticky_event_error_total`）。
    --   判据：`user_id LIKE '@%'` ⇒ 用户行；否则 ⇒ 房级行（见 `StickyEventStorage` 读路径）。
    --   代价：删用户不再级联清理其置顶行，改由 `UserStorage::delete_user` 显式删。
    CONSTRAINT fk_room_sticky_events_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

-- 2026-10-29（UG-7 catch-up #20165 / #20233）：per-destination 补发游标。
--
-- 为什么需要一张表：sticky 置顶靠**增量 EDU 推送**传播，而 EDU 本身没有位点 ——
-- 远端断连期间或新成员入房时漏掉的置顶没有任何东西能补。`federation_queue` 只保住
-- 「发送失败且没被 10k 上限淘汰」的事务，既不知道"对方到底收到了哪些"，也不覆盖
-- 「当时还没加入」的服务器。
--
-- 契约：
--   * `last_revision = 0` ⇒ 该 destination 需要**全量补发**（新入房、或首次建游标）；
--   * 对账取 `room_sticky_events.revision > last_revision` 的行（含 `is_sticky = false`
--     的墓碑，否则远端会把已清除的置顶留在原处）；
--   * 只有**确实同步发出**才推进游标；batch 模式 / 未配置联邦 client 时返回
--     "未发送"，游标不动，留给下一轮。
CREATE TABLE IF NOT EXISTS room_sticky_event_destinations (
    room_id TEXT NOT NULL,
    -- 远端 server name（不带 `@`），与 `room_memberships.user_id` 的服务器段对齐。
    destination TEXT NOT NULL,
    -- 已确认送达的最高 `room_sticky_events.revision`；0 表示"要全量补发"。
    last_revision BIGINT NOT NULL DEFAULT 0,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT pk_room_sticky_event_destinations PRIMARY KEY (room_id, destination),
    CONSTRAINT fk_room_sticky_event_destinations_room
        FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);


CREATE TABLE IF NOT EXISTS room_retention_policies (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    max_lifetime BIGINT,
    min_lifetime BIGINT NOT NULL DEFAULT 0,
    is_expire_on_clients BOOLEAN NOT NULL DEFAULT FALSE,
    is_server_default BOOLEAN NOT NULL DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT uq_room_retention_policies_room UNIQUE (room_id),
    CONSTRAINT fk_room_retention_policies_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);


CREATE TABLE IF NOT EXISTS blocked_rooms (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL UNIQUE,
    blocked_at BIGINT NOT NULL,
    blocked_by TEXT NOT NULL,
    reason TEXT
);

-- One-time invite tokens (B-9 vendor extension).
--
-- Only the SHA-256 hash of the token is persisted: the plaintext token exists
-- solely inside the shareable link handed to the invitee, so a database dump
-- cannot be replayed into a room. `claimed_by`/`claimed_at` are written in the
-- same atomic UPDATE that consumes the token, which is what makes the invite
-- single-use under concurrent claims.
CREATE TABLE IF NOT EXISTS one_time_invites (
    token_hash TEXT NOT NULL,
    creator TEXT NOT NULL,
    room_config JSONB NOT NULL DEFAULT '{}'::jsonb,
    expires_at BIGINT NOT NULL,
    claimed_by TEXT,
    claimed_at BIGINT,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_one_time_invites PRIMARY KEY (token_hash),
    CONSTRAINT ck_one_time_invites_claim_pair CHECK ((claimed_by IS NULL) = (claimed_at IS NULL)),
    CONSTRAINT fk_one_time_invites_creator FOREIGN KEY (creator) REFERENCES users(user_id) ON DELETE CASCADE
);

-- ============================================================================
-- Part 3: E2EE Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS device_keys (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    algorithm TEXT NOT NULL,
    key_id TEXT NOT NULL,
    public_key TEXT NOT NULL,
    key_data TEXT,
    signatures JSONB,
    added_ts BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    ts_updated_ms BIGINT,
    is_verified BOOLEAN DEFAULT FALSE,
    is_blocked BOOLEAN DEFAULT FALSE,
    is_fallback BOOLEAN NOT NULL DEFAULT FALSE,
    fallback_used BOOLEAN NOT NULL DEFAULT FALSE,
    display_name TEXT,
    CONSTRAINT pk_device_keys PRIMARY KEY (id),
    CONSTRAINT uq_device_keys_user_device_key UNIQUE (user_id, device_id, key_id)
);

CREATE TABLE IF NOT EXISTS cross_signing_keys (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    key_type TEXT NOT NULL,
    key_data TEXT NOT NULL,
    signatures JSONB,
    binding_token TEXT,
    binding_ts BIGINT,
    added_ts BIGINT NOT NULL,
    CONSTRAINT pk_cross_signing_keys PRIMARY KEY (id),
    CONSTRAINT uq_cross_signing_keys_user_type UNIQUE (user_id, key_type)
);

CREATE TABLE IF NOT EXISTS key_signatures (
    id BIGSERIAL PRIMARY KEY,
    target_user_id TEXT NOT NULL,
    target_key_id TEXT NOT NULL,
    signing_user_id TEXT NOT NULL,
    signing_key_id TEXT NOT NULL,
    signature TEXT NOT NULL,
    added_ts BIGINT NOT NULL,
    CONSTRAINT uq_key_signatures_signature UNIQUE (target_user_id, target_key_id, signing_user_id, signing_key_id)
);

CREATE TABLE IF NOT EXISTS key_rotation_log (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    room_id TEXT,
    rotation_type TEXT NOT NULL,
    old_key_id TEXT,
    new_key_id TEXT,
    reason TEXT,
    rotated_at BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS megolm_sessions (
    id UUID DEFAULT gen_random_uuid(),
    session_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    sender_key TEXT NOT NULL,
    session_key TEXT NOT NULL,
    algorithm TEXT NOT NULL,
    message_index BIGINT NOT NULL DEFAULT 0,
    created_ts BIGINT NOT NULL,
    last_used_ts BIGINT,
    expires_at BIGINT,
    CONSTRAINT pk_megolm_sessions PRIMARY KEY (id),
    CONSTRAINT uq_megolm_sessions_session UNIQUE (session_id)
);

CREATE TABLE IF NOT EXISTS event_signatures (
    id UUID DEFAULT gen_random_uuid(),
    event_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    signature TEXT NOT NULL,
    key_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_event_signatures PRIMARY KEY (id),
    CONSTRAINT uq_event_signatures_event_user_device_key UNIQUE (event_id, user_id, device_id, key_id)
);

CREATE TABLE IF NOT EXISTS device_signatures (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    target_user_id TEXT NOT NULL,
    target_device_id TEXT NOT NULL,
    algorithm TEXT NOT NULL,
    signature TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_device_signatures PRIMARY KEY (id),
    CONSTRAINT uq_device_signatures_unique UNIQUE (user_id, device_id, target_user_id, target_device_id, algorithm)
);

CREATE TABLE IF NOT EXISTS key_backups (
    backup_id BIGSERIAL,
    user_id TEXT NOT NULL,
    backup_id_text TEXT,
    algorithm TEXT NOT NULL,
    auth_data JSONB,
    auth_key TEXT,
    mgmt_key TEXT,
    version BIGINT NOT NULL DEFAULT 1,
    etag TEXT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_key_backups PRIMARY KEY (backup_id),
    CONSTRAINT uq_key_backups_user_version UNIQUE (user_id, version)
);

CREATE TABLE IF NOT EXISTS backup_keys (
    id BIGSERIAL,
    backup_id BIGINT NOT NULL,
    room_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    session_data JSONB NOT NULL,
    first_message_index BIGINT NOT NULL DEFAULT 0,
    forwarded_count BIGINT NOT NULL DEFAULT 0,
    is_verified BOOLEAN NOT NULL DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_backup_keys PRIMARY KEY (id),
    CONSTRAINT fk_backup_keys_backup FOREIGN KEY (backup_id) REFERENCES key_backups(backup_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS olm_accounts (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    identity_key TEXT NOT NULL,
    serialized_account TEXT NOT NULL,
    is_one_time_keys_published BOOLEAN DEFAULT FALSE,
    is_fallback_key_published BOOLEAN DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT uq_olm_accounts_user_device UNIQUE (user_id, device_id)
);

CREATE TABLE IF NOT EXISTS olm_sessions (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    sender_key TEXT NOT NULL,
    receiver_key TEXT NOT NULL,
    serialized_state TEXT NOT NULL,
    message_index INTEGER NOT NULL DEFAULT 0,
    created_ts BIGINT NOT NULL,
    last_used_ts BIGINT NOT NULL,
    expires_at BIGINT,
    CONSTRAINT uq_olm_sessions_session UNIQUE (session_id)
);

CREATE TABLE IF NOT EXISTS e2ee_key_requests (
    id BIGSERIAL PRIMARY KEY,
    request_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    algorithm TEXT NOT NULL,
    action TEXT NOT NULL,
    is_fulfilled BOOLEAN DEFAULT FALSE,
    fulfilled_by_device TEXT,
    fulfilled_ts BIGINT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT uq_e2ee_key_requests_request UNIQUE (request_id)
);

CREATE TABLE IF NOT EXISTS one_time_keys (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    algorithm TEXT NOT NULL,
    key_id TEXT NOT NULL,
    key_data TEXT NOT NULL,
    is_used BOOLEAN DEFAULT FALSE,
    used_ts BIGINT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    CONSTRAINT pk_one_time_keys PRIMARY KEY (id),
    CONSTRAINT uq_one_time_keys_user_device_algorithm UNIQUE (user_id, device_id, algorithm, key_id),
    CONSTRAINT fk_one_time_keys_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS dehydrated_devices (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL UNIQUE,
    device_data JSONB NOT NULL DEFAULT '{}',
    algorithm TEXT NOT NULL,
    account JSONB,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    expires_at BIGINT
);

CREATE TABLE IF NOT EXISTS e2ee_audit_log (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT,
    event_id TEXT,
    room_id TEXT,
    details JSONB NOT NULL DEFAULT '{}',
    operation TEXT NOT NULL,
    key_id TEXT,
    ip_address TEXT,
    created_ts BIGINT NOT NULL
);

-- 2026-10-01 实测（A1 让集成测试真正连库跑之后暴露）：
-- `device_id` 必须可空 —— 用户级操作（`verify_all_devices` 等）本来就没有单一设备，
-- `synapse-services/src/e2ee_audit/audit_service.rs` 明确传 `device_id: None`，
-- 而 `E2eeAuditStorage::log_key_operation` 直接绑定 `event.device_id: Option<String>`。
-- 在 `NOT NULL` 下这条写入报 23502，错误冒泡成 `verify_user_devices` 的
-- "Failed to log key operation" —— 即**整个"验证全部设备"功能不可用**，不只是审计行没落库。
-- 下面的 ALTER 让早于本修复建的库也能跟上（幂等，且与表定义同源）。
ALTER TABLE e2ee_audit_log ALTER COLUMN device_id DROP NOT NULL;

-- 2026-09-26（D-73）：审计动作列收敛为**一列**。
-- 该表曾同时有 `action TEXT NOT NULL` 与 `operation TEXT`（可空），而唯一的写入者
-- `E2eeAuditStorage::log_key_operation` 把同一个值**同时**写进两列，读取路径只用
-- `operation`（`get_operations_by_type` 等）⇒ `action` 是**恒等值的零读者冗余列**
-- （只被自己的索引 `idx_e2ee_audit_log_action` 引用），属铁律 1/2 的清理对象；
-- 而 `operation` 可空 + 行类型字段非 `Option` 让查询宏必须写 `AS "operation!"` 断言（R4）。
-- 修法：把 `operation` 收紧为 `NOT NULL` 并删掉 `action`（保留 `operation`，因为它是
-- `KeyAuditEntry.operation` 的序列化键，改它才是对外形状变更）。
-- 幂等性：本文件会被 `scripts/init_test_public_schema.sh`（`RESET_PUBLIC=0`）**重复执行**，
-- 因此先用 `DO` 块判断旧列是否还在再回填 —— 直接 `UPDATE … SET operation = action` 在
-- 第二次运行时会因 42703（列不存在）而整段失败。
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'e2ee_audit_log'
          AND column_name = 'action'
    ) THEN
        -- `action` 是 NOT NULL，用它回填历史上的 NULL `operation`，
        -- 下面的 SET NOT NULL 才能在任何既有库上成立。
        EXECUTE 'UPDATE e2ee_audit_log SET operation = action WHERE operation IS NULL';
    END IF;
END $$;
ALTER TABLE e2ee_audit_log ALTER COLUMN operation SET NOT NULL;
DROP INDEX IF EXISTS idx_e2ee_audit_log_action;
ALTER TABLE e2ee_audit_log DROP COLUMN IF EXISTS action;

CREATE TABLE IF NOT EXISTS e2ee_secret_storage_keys (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    key_name TEXT NOT NULL,
    key_id TEXT NOT NULL UNIQUE,
    algorithm TEXT NOT NULL,
    key_data BYTEA NOT NULL,
    encrypted_key TEXT,
    public_key TEXT,
    signatures JSONB,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE
);

CREATE TABLE IF NOT EXISTS e2ee_stored_secrets (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    secret_name TEXT NOT NULL,
    secret_data BYTEA NOT NULL,
    key_key_id TEXT NOT NULL,
    encrypted_secret TEXT,
    key_id TEXT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS secure_key_backups (
    user_id TEXT NOT NULL,
    backup_id TEXT NOT NULL,
    version TEXT NOT NULL,
    algorithm TEXT NOT NULL,
    auth_data TEXT NOT NULL,
    key_count BIGINT NOT NULL DEFAULT 0,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_secure_key_backups PRIMARY KEY (user_id, backup_id),
    CONSTRAINT fk_secure_key_backups_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS secure_backup_session_keys (
    user_id TEXT NOT NULL,
    backup_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    encrypted_key TEXT NOT NULL,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_secure_backup_session_keys PRIMARY KEY (user_id, backup_id, room_id, session_id),
    CONSTRAINT fk_secure_backup_session_keys_backup FOREIGN KEY (user_id, backup_id) REFERENCES secure_key_backups(user_id, backup_id) ON DELETE CASCADE
);

-- ============================================================================
-- Part 4: Media Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS media_metadata (
    media_id TEXT NOT NULL,
    server_name TEXT NOT NULL,
    content_type TEXT NOT NULL,
    file_name TEXT,
    size BIGINT NOT NULL,
    uploader_user_id TEXT,
    created_ts BIGINT NOT NULL,
    last_accessed_at BIGINT,
    quarantine_status TEXT,
    content_hash TEXT,
    CONSTRAINT pk_media_metadata PRIMARY KEY (media_id)
);

CREATE TABLE IF NOT EXISTS thumbnails (
    id BIGSERIAL,
    media_id TEXT NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    method TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    is_animated BOOLEAN NOT NULL DEFAULT FALSE,
    CONSTRAINT pk_thumbnails PRIMARY KEY (id),
    CONSTRAINT fk_thumbnails_media FOREIGN KEY (media_id) REFERENCES media_metadata(media_id) ON DELETE CASCADE
);

-- 既有库补列：is_animated 用于区分动图缩略图与静态缩略图（同一 media_id + 尺寸 + method 可各存一份）
ALTER TABLE thumbnails ADD COLUMN IF NOT EXISTS is_animated BOOLEAN NOT NULL DEFAULT FALSE;

CREATE TABLE IF NOT EXISTS media_quota (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    max_bytes BIGINT DEFAULT 1073741824,
    used_bytes BIGINT DEFAULT 0,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_media_quota PRIMARY KEY (id),
    CONSTRAINT uq_media_quota_user UNIQUE (user_id),
    CONSTRAINT fk_media_quota_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS user_media_quota (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    max_bytes BIGINT DEFAULT 1073741824,
    used_bytes BIGINT DEFAULT 0,
    file_count INTEGER DEFAULT 0,
    quota_config_id BIGINT,
    custom_max_storage_bytes BIGINT,
    custom_max_file_size_bytes BIGINT,
    custom_max_files_count INTEGER,
    current_storage_bytes BIGINT NOT NULL DEFAULT 0,
    current_files_count INTEGER NOT NULL DEFAULT 0,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_user_media_quota PRIMARY KEY (id),
    CONSTRAINT uq_user_media_quota_user UNIQUE (user_id),
    CONSTRAINT fk_user_media_quota_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS media_quota_config (
    id BIGSERIAL,
    config_name TEXT NOT NULL DEFAULT '',
    max_file_size BIGINT DEFAULT 10485760,
    max_upload_rate BIGINT,
    allowed_content_types TEXT[] DEFAULT ARRAY['image/jpeg', 'image/png', 'image/gif', 'video/mp4', 'audio/ogg'],
    retention_days INTEGER DEFAULT 90,
    is_enabled BOOLEAN DEFAULT TRUE,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    name TEXT NOT NULL DEFAULT 'default',
    description TEXT,
    max_storage_bytes BIGINT NOT NULL DEFAULT 10737418240,
    max_file_size_bytes BIGINT NOT NULL DEFAULT 10485760,
    max_files_count INTEGER NOT NULL DEFAULT 10000,
    allowed_mime_types JSONB NOT NULL DEFAULT '[]'::jsonb,
    blocked_mime_types JSONB NOT NULL DEFAULT '[]'::jsonb,
    is_default BOOLEAN NOT NULL DEFAULT FALSE,
    CONSTRAINT pk_media_quota_config PRIMARY KEY (id),
    CONSTRAINT uq_media_quota_config_name UNIQUE (config_name)
);

CREATE TABLE IF NOT EXISTS media_usage_log (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    media_id TEXT NOT NULL,
    file_size_bytes BIGINT NOT NULL,
    mime_type TEXT,
    operation TEXT NOT NULL,
    timestamp BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS media_quota_alerts (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    alert_type TEXT NOT NULL,
    threshold_percent INTEGER NOT NULL,
    current_usage_bytes BIGINT NOT NULL,
    quota_limit_bytes BIGINT NOT NULL,
    message TEXT,
    is_read BOOLEAN NOT NULL DEFAULT FALSE,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::BIGINT * 1000)
);

CREATE TABLE IF NOT EXISTS server_media_quota (
    id BIGSERIAL PRIMARY KEY,
    max_storage_bytes BIGINT,
    max_file_size_bytes BIGINT,
    max_files_count INTEGER,
    current_storage_bytes BIGINT NOT NULL DEFAULT 0,
    current_files_count INTEGER NOT NULL DEFAULT 0,
    alert_threshold_percent INTEGER NOT NULL DEFAULT 80,
    updated_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS upload_progress (
    upload_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    filename TEXT,
    content_type TEXT,
    total_size BIGINT,
    uploaded_size BIGINT NOT NULL DEFAULT 0,
    total_chunks INTEGER NOT NULL,
    uploaded_chunks INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    expires_at BIGINT NOT NULL,
    CONSTRAINT fk_upload_progress_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS upload_chunks (
    upload_id TEXT NOT NULL,
    chunk_index INTEGER NOT NULL,
    chunk_data BYTEA NOT NULL,
    chunk_size BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_upload_chunks PRIMARY KEY (upload_id, chunk_index),
    CONSTRAINT fk_upload_chunks_upload FOREIGN KEY (upload_id) REFERENCES upload_progress(upload_id) ON DELETE CASCADE
);


CREATE TABLE IF NOT EXISTS voice_usage_stats (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    room_id TEXT,
    media_id TEXT NOT NULL,
    content_type TEXT NOT NULL,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    size_bytes BIGINT NOT NULL DEFAULT 0,
    created_ts BIGINT NOT NULL
);

-- ============================================================================
-- Part 5: Auth Tables (CAS/SAML/OIDC)
-- ============================================================================

CREATE TABLE IF NOT EXISTS cas_tickets (
    id BIGSERIAL,
    ticket_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    service_url TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL,
    consumed_at BIGINT,
    consumed_by TEXT,
    is_valid BOOLEAN DEFAULT TRUE,
    CONSTRAINT pk_cas_tickets PRIMARY KEY (id),
    CONSTRAINT uq_cas_tickets_ticket UNIQUE (ticket_id)
);

CREATE TABLE IF NOT EXISTS cas_proxy_tickets (
    id BIGSERIAL,
    proxy_ticket_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    service_url TEXT NOT NULL,
    pgt_url TEXT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL,
    consumed_at BIGINT,
    is_valid BOOLEAN DEFAULT TRUE,
    CONSTRAINT pk_cas_proxy_tickets PRIMARY KEY (id),
    CONSTRAINT uq_cas_proxy_tickets_ticket UNIQUE (proxy_ticket_id)
);

CREATE TABLE IF NOT EXISTS cas_proxy_granting_tickets (
    id BIGSERIAL,
    pgt_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    service_url TEXT NOT NULL,
    iou TEXT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL,
    is_valid BOOLEAN DEFAULT TRUE,
    CONSTRAINT pk_cas_proxy_granting_tickets PRIMARY KEY (id),
    CONSTRAINT uq_cas_proxy_granting_tickets_pgt UNIQUE (pgt_id)
);

CREATE TABLE IF NOT EXISTS cas_services (
    id BIGSERIAL,
    service_id TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT,
    service_url_pattern TEXT NOT NULL,
    allowed_attributes JSONB DEFAULT '[]',
    allowed_proxy_callbacks JSONB DEFAULT '[]',
    is_enabled BOOLEAN DEFAULT TRUE,
    is_require_secure BOOLEAN DEFAULT TRUE,
    is_single_logout BOOLEAN DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_cas_services PRIMARY KEY (id),
    CONSTRAINT uq_cas_services_service UNIQUE (service_id)
);

CREATE TABLE IF NOT EXISTS cas_user_attributes (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    attribute_name TEXT NOT NULL,
    attribute_value TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_cas_user_attributes PRIMARY KEY (id),
    CONSTRAINT uq_cas_user_attributes_user_name UNIQUE (user_id, attribute_name)
);

CREATE TABLE IF NOT EXISTS cas_slo_sessions (
    id BIGSERIAL,
    session_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    service_url TEXT NOT NULL,
    ticket_id TEXT,
    created_ts BIGINT NOT NULL,
    logout_sent_at BIGINT,
    CONSTRAINT pk_cas_slo_sessions PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS saml_sessions (
    id BIGSERIAL,
    session_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    name_id TEXT,
    issuer TEXT,
    session_index TEXT,
    attributes JSONB DEFAULT '{}',
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL,
    last_used_ts BIGINT NOT NULL,
    status TEXT DEFAULT 'active',
    CONSTRAINT pk_saml_sessions PRIMARY KEY (id),
    CONSTRAINT uq_saml_sessions_session UNIQUE (session_id)
);

CREATE TABLE IF NOT EXISTS saml_user_mapping (
    id BIGSERIAL,
    name_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    issuer TEXT NOT NULL,
    first_seen_ts BIGINT NOT NULL,
    last_authenticated_ts BIGINT NOT NULL,
    authentication_count INTEGER DEFAULT 1,
    attributes JSONB DEFAULT '{}',
    bound_via TEXT,
    bound_ts BIGINT,
    CONSTRAINT pk_saml_user_mapping PRIMARY KEY (id),
    CONSTRAINT uq_saml_user_mapping_name_issuer UNIQUE (name_id, issuer)
);

-- 已部署库自愈：CREATE TABLE IF NOT EXISTS 对既有表整体空转，新增列靠 ALTER 补上
ALTER TABLE saml_user_mapping ADD COLUMN IF NOT EXISTS bound_via TEXT;
ALTER TABLE saml_user_mapping ADD COLUMN IF NOT EXISTS bound_ts BIGINT;

CREATE INDEX IF NOT EXISTS idx_saml_user_mapping_user ON saml_user_mapping(user_id);

-- WEB-07：SAML 账号绑定挑战（一次性令牌）。令牌仅存哈希，绑定成功后原子消费。
CREATE TABLE IF NOT EXISTS saml_pending_bindings (
    id BIGSERIAL,
    token_hash TEXT NOT NULL,
    user_id TEXT NOT NULL,
    name_id TEXT NOT NULL,
    issuer TEXT NOT NULL,
    device_id TEXT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL,
    consumed_at BIGINT,
    CONSTRAINT pk_saml_pending_bindings PRIMARY KEY (id),
    CONSTRAINT uq_saml_pending_bindings_token UNIQUE (token_hash),
    CONSTRAINT fk_saml_pending_bindings_user
        FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_saml_pending_bindings_active
    ON saml_pending_bindings(user_id, issuer)
    WHERE consumed_at IS NULL;

CREATE TABLE IF NOT EXISTS saml_identity_providers (
    id BIGSERIAL,
    entity_id TEXT NOT NULL,
    display_name TEXT,
    description TEXT,
    metadata_url TEXT,
    metadata_xml TEXT,
    is_enabled BOOLEAN DEFAULT TRUE,
    priority INTEGER DEFAULT 100,
    attribute_mapping JSONB DEFAULT '{}',
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    last_metadata_refresh_at BIGINT,
    metadata_valid_until_at BIGINT,
    CONSTRAINT pk_saml_identity_providers PRIMARY KEY (id),
    CONSTRAINT uq_saml_identity_providers_entity UNIQUE (entity_id)
);

CREATE TABLE IF NOT EXISTS saml_auth_events (
    id BIGSERIAL,
    session_id TEXT,
    user_id TEXT,
    name_id TEXT,
    issuer TEXT,
    event_type TEXT NOT NULL,
    status TEXT NOT NULL,
    error_message TEXT,
    ip_address TEXT,
    user_agent TEXT,
    request_id TEXT,
    attributes JSONB DEFAULT '{}',
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_saml_auth_events PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS saml_logout_requests (
    id BIGSERIAL,
    request_id TEXT NOT NULL,
    session_id TEXT,
    user_id TEXT,
    name_id TEXT,
    issuer TEXT,
    idp_entity_id TEXT,
    reason TEXT,
    status TEXT DEFAULT 'pending',
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    processed_at BIGINT,
    CONSTRAINT pk_saml_logout_requests PRIMARY KEY (id),
    CONSTRAINT uq_saml_logout_requests_request UNIQUE (request_id)
);

CREATE INDEX IF NOT EXISTS idx_saml_logout_requests_pending
    ON saml_logout_requests(status, created_ts)
    WHERE status = 'pending';

CREATE TABLE IF NOT EXISTS saml_config_overrides (
    config_key TEXT NOT NULL,
    config_value JSONB NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT pk_saml_config_overrides PRIMARY KEY (config_key)
);

CREATE TABLE IF NOT EXISTS oidc_user_mapping (
    id BIGSERIAL,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    user_id TEXT NOT NULL,
    first_seen_ts BIGINT NOT NULL,
    last_authenticated_ts BIGINT NOT NULL,
    authentication_count INTEGER NOT NULL DEFAULT 1,
    CONSTRAINT pk_oidc_user_mapping PRIMARY KEY (id),
    CONSTRAINT uq_oidc_user_mapping_issuer_subject UNIQUE (issuer, subject)
);

CREATE TABLE IF NOT EXISTS email_verification_tokens (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT,
    email TEXT NOT NULL,
    token TEXT NOT NULL UNIQUE,
    expires_at BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    is_used BOOLEAN NOT NULL DEFAULT FALSE,
    session_data JSONB
);

-- ============================================================================
-- Part 6: Captcha Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS registration_captcha (
    id BIGSERIAL,
    captcha_id TEXT NOT NULL,
    captcha_type TEXT NOT NULL,
    target TEXT NOT NULL,
    code TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL,
    used_at BIGINT,
    verified_at BIGINT,
    ip_address TEXT,
    user_agent TEXT,
    attempt_count INTEGER DEFAULT 0,
    max_attempts INTEGER DEFAULT 3,
    status TEXT DEFAULT 'pending',
    metadata JSONB DEFAULT '{}',
    CONSTRAINT pk_registration_captcha PRIMARY KEY (id),
    CONSTRAINT uq_registration_captcha_id UNIQUE (captcha_id)
);

CREATE TABLE IF NOT EXISTS captcha_send_log (
    id BIGSERIAL,
    captcha_id TEXT,
    captcha_type TEXT NOT NULL,
    target TEXT NOT NULL,
    sent_ts BIGINT NOT NULL,
    ip_address TEXT,
    user_agent TEXT,
    is_success BOOLEAN DEFAULT TRUE,
    error_message TEXT,
    provider TEXT,
    provider_response TEXT,
    CONSTRAINT pk_captcha_send_log PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS captcha_template (
    id BIGSERIAL,
    template_name TEXT NOT NULL,
    captcha_type TEXT NOT NULL,
    subject TEXT,
    content TEXT NOT NULL,
    variables JSONB DEFAULT '{}',
    is_default BOOLEAN DEFAULT FALSE,
    is_enabled BOOLEAN DEFAULT TRUE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_captcha_template PRIMARY KEY (id),
    CONSTRAINT uq_captcha_template_name UNIQUE (template_name)
);

CREATE TABLE IF NOT EXISTS captcha_config (
    id BIGSERIAL,
    config_key TEXT NOT NULL,
    config_value TEXT NOT NULL,
    description TEXT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_captcha_config PRIMARY KEY (id),
    CONSTRAINT uq_captcha_config_key UNIQUE (config_key)
);

-- ============================================================================
-- Part 7: Push Notification Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS push_rules (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    rule_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    conditions JSONB DEFAULT '[]',
    actions JSONB DEFAULT '[]',
    pattern TEXT,
    is_default BOOLEAN DEFAULT FALSE,
    is_enabled BOOLEAN DEFAULT TRUE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_push_rules PRIMARY KEY (id),
    CONSTRAINT uq_push_rules_user_scope_kind_rule UNIQUE (user_id, scope, kind, rule_id)
);

CREATE TABLE IF NOT EXISTS pushers (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    pushkey TEXT NOT NULL,
    pushkey_ts BIGINT NOT NULL,
    kind TEXT NOT NULL,
    app_id TEXT NOT NULL,
    app_display_name TEXT NOT NULL,
    device_display_name TEXT NOT NULL,
    profile_tag TEXT,
    lang TEXT DEFAULT 'en',
    data JSONB DEFAULT '{}',
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    created_ts BIGINT NOT NULL,
    is_enabled BOOLEAN DEFAULT TRUE,
    CONSTRAINT pk_pushers PRIMARY KEY (id),
    CONSTRAINT uq_pushers_user_device_pushkey UNIQUE (user_id, device_id, pushkey)
);

CREATE TABLE IF NOT EXISTS push_device (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    push_token TEXT NOT NULL,
    push_type TEXT NOT NULL,
    app_id TEXT,
    platform TEXT,
    platform_version TEXT,
    app_version TEXT,
    locale TEXT,
    timezone TEXT,
    is_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    last_used_at BIGINT,
    last_error TEXT,
    error_count INTEGER NOT NULL DEFAULT 0,
    metadata JSONB NOT NULL DEFAULT '{}',
    CONSTRAINT uq_push_device_user_device UNIQUE (user_id, device_id),
    CONSTRAINT fk_push_device_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS push_notification_queue (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    event_id TEXT,
    room_id TEXT,
    notification_type TEXT,
    content JSONB DEFAULT '{}',
    is_processed BOOLEAN DEFAULT FALSE,
    processed_at BIGINT,
    created_ts BIGINT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 3,
    next_attempt_at BIGINT,
    sent_at BIGINT,
    error_message TEXT,
    CONSTRAINT pk_push_notification_queue PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS push_notification_log (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    pushkey TEXT,
    status TEXT,
    error_message TEXT,
    retry_count INTEGER DEFAULT 0,
    last_attempt_at BIGINT,
    created_ts BIGINT NOT NULL,
    event_id TEXT,
    room_id TEXT,
    notification_type TEXT,
    push_type TEXT,
    sent_at BIGINT,
    is_success BOOLEAN,
    provider_response TEXT,
    response_time_ms INTEGER,
    metadata JSONB NOT NULL DEFAULT '{}',
    CONSTRAINT pk_push_notification_log PRIMARY KEY (id)
);

-- Global push provider configuration: one row per key, consumed by
-- `PushNotificationService::initialize_providers` and written through the admin
-- config endpoint. Deliberately has no per-user/device dimension — nothing ever
-- read those columns, and requiring a valid `user_id` (the generated
-- `ck_*_user_id_format` check) forced operators to invent a fake user just to
-- store a global provider credential.
CREATE TABLE IF NOT EXISTS push_config (
    config_key TEXT NOT NULL,
    config_value TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_push_config PRIMARY KEY (config_key)
);

CREATE TABLE IF NOT EXISTS notifications (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    event_id TEXT,
    room_id TEXT,
    ts BIGINT NOT NULL,
    notification_type VARCHAR(50) DEFAULT 'message',
    profile_tag VARCHAR(255),
    is_read BOOLEAN DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_notifications PRIMARY KEY (id),
    CONSTRAINT fk_notifications_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
    CONSTRAINT fk_notifications_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

-- ============================================================================
-- Part 8: Space Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS space_children (
    id BIGSERIAL,
    space_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    is_suggested BOOLEAN DEFAULT FALSE,
    via_servers JSONB DEFAULT '[]',
    added_ts BIGINT NOT NULL,
    CONSTRAINT pk_space_children PRIMARY KEY (id),
    CONSTRAINT uq_space_children_space_room UNIQUE (space_id, room_id)
);

CREATE TABLE IF NOT EXISTS spaces (
    space_id TEXT NOT NULL PRIMARY KEY,
    room_id TEXT NOT NULL,
    name TEXT,
    creator TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    is_public BOOLEAN DEFAULT FALSE,
    is_private BOOLEAN DEFAULT TRUE,
    member_count BIGINT DEFAULT 0,
    topic TEXT,
    avatar_url TEXT,
    canonical_alias TEXT,
    history_visibility TEXT DEFAULT 'shared',
    join_rule TEXT DEFAULT 'invite',
    visibility TEXT DEFAULT 'private',
    parent_space_id TEXT,
    room_type TEXT DEFAULT 'm.space',
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT uq_spaces_room_id UNIQUE (room_id),
    CONSTRAINT ck_spaces_space_id_is_room_id CHECK (space_id = room_id)
);

CREATE TABLE IF NOT EXISTS space_members (
    id BIGSERIAL PRIMARY KEY,
    space_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    membership TEXT NOT NULL DEFAULT 'join',
    joined_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    left_ts BIGINT,
    inviter TEXT,
    CONSTRAINT uq_space_members_space_user UNIQUE (space_id, user_id)
);

CREATE TABLE IF NOT EXISTS space_summaries (
    id BIGSERIAL PRIMARY KEY,
    space_id TEXT NOT NULL UNIQUE,
    summary JSONB DEFAULT '{}',
    children_count BIGINT DEFAULT 0,
    member_count BIGINT DEFAULT 0,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT fk_space_summary_space FOREIGN KEY (space_id) REFERENCES spaces(space_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS space_statistics (
    space_id TEXT PRIMARY KEY,
    name TEXT,
    is_public BOOLEAN NOT NULL DEFAULT FALSE,
    child_room_count BIGINT DEFAULT 0,
    member_count BIGINT DEFAULT 0,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT
);

CREATE TABLE IF NOT EXISTS space_events (
    event_id TEXT NOT NULL PRIMARY KEY,
    space_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    sender TEXT NOT NULL,
    content JSONB NOT NULL,
    state_key TEXT,
    origin_server_ts BIGINT NOT NULL,
    processed_ts BIGINT,
    CONSTRAINT fk_space_events_space FOREIGN KEY (space_id) REFERENCES spaces(space_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS space_hierarchy (
    id BIGSERIAL PRIMARY KEY,
    space_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    parent_space_id TEXT,
    depth INTEGER DEFAULT 0,
    children TEXT[],
    via_servers TEXT[],
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT uq_space_hierarchy UNIQUE (space_id, room_id)
);

-- ============================================================================
-- Part 9: Federation Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS federation_servers (
    id BIGSERIAL,
    server_name TEXT NOT NULL,
    is_blocked BOOLEAN DEFAULT FALSE,
    blocked_at BIGINT,
    blocked_reason TEXT,
    last_successful_connect_at BIGINT,
    last_failed_connect_at BIGINT,
    failure_count INTEGER DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'active',
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_federation_servers PRIMARY KEY (id),
    CONSTRAINT uq_federation_servers_name UNIQUE (server_name)
);

CREATE TABLE IF NOT EXISTS federation_blacklist (
    id BIGSERIAL,
    server_name TEXT NOT NULL,
    reason TEXT,
    added_ts BIGINT NOT NULL,
    added_by TEXT,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    block_type TEXT NOT NULL DEFAULT 'manual',
    blocked_by TEXT,
    created_ts BIGINT,
    expires_at BIGINT,
    is_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    metadata JSONB NOT NULL DEFAULT '{}',
    CONSTRAINT pk_federation_blacklist PRIMARY KEY (id),
    CONSTRAINT uq_federation_blacklist_name UNIQUE (server_name)
);


CREATE TABLE IF NOT EXISTS federation_blacklist_log (
    id BIGSERIAL PRIMARY KEY,
    server_name TEXT NOT NULL,
    action TEXT NOT NULL,
    old_status TEXT,
    new_status TEXT,
    reason TEXT,
    performed_by TEXT NOT NULL,
    performed_ts BIGINT NOT NULL,
    ip_address TEXT,
    user_agent TEXT,
    metadata JSONB NOT NULL DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS federation_blacklist_rule (
    id BIGSERIAL PRIMARY KEY,
    rule_name TEXT NOT NULL,
    rule_type TEXT NOT NULL,
    pattern TEXT NOT NULL,
    action TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 0,
    is_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    description TEXT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    created_by TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS federation_queue (
    id BIGSERIAL,
    destination TEXT NOT NULL,
    event_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    room_id TEXT,
    content JSONB NOT NULL,
    created_ts BIGINT NOT NULL,
    sent_at BIGINT,
    retry_count INTEGER DEFAULT 0,
    status TEXT DEFAULT 'pending',
    CONSTRAINT pk_federation_queue PRIMARY KEY (id)
);


CREATE TABLE IF NOT EXISTS federation_signing_keys (
    server_name TEXT NOT NULL,
    key_id TEXT NOT NULL,
    secret_key TEXT NOT NULL,
    public_key TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL,
    key_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    ts_added_ms BIGINT NOT NULL,
    ts_valid_until_ms BIGINT NOT NULL,
    PRIMARY KEY (server_name, key_id)
);

CREATE TABLE IF NOT EXISTS federation_access_stats (
    id BIGSERIAL PRIMARY KEY,
    server_name TEXT NOT NULL UNIQUE,
    total_requests BIGINT NOT NULL DEFAULT 0,
    successful_requests BIGINT NOT NULL DEFAULT 0,
    failed_requests BIGINT NOT NULL DEFAULT 0,
    last_request_ts BIGINT,
    last_success_ts BIGINT,
    last_failure_ts BIGINT,
    average_response_time_ms DOUBLE PRECISION NOT NULL DEFAULT 0,
    error_rate DOUBLE PRECISION NOT NULL DEFAULT 0,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL
);

-- STO-26：`average_response_time_ms` 原先按 `(旧均值 + 新值) / 2` 递推，是指数移动
-- 平均而不是均值。补两列累计耗时与计时样本数，才能算真正的加权均值。升级前的历史
-- 样本不回填（迁移仅 DDL），新列的统计从部署后开始累积。
ALTER TABLE federation_access_stats ADD COLUMN IF NOT EXISTS total_response_time_ms DOUBLE PRECISION NOT NULL DEFAULT 0;
ALTER TABLE federation_access_stats ADD COLUMN IF NOT EXISTS timed_requests BIGINT NOT NULL DEFAULT 0;

-- STO-23：`enable_auto_blacklist` / `auto_blacklist_threshold` /
-- `auto_blacklist_window_minutes` 原先没有持久化后端，`get_config*` 恒返回调用方
-- 默认值（自动拉黑无法关闭）。与 `captcha_config` 同构的键值表，运维可直接调参。
CREATE TABLE IF NOT EXISTS federation_blacklist_config (
    config_key TEXT PRIMARY KEY,
    config_value TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS federation_cache (
    id BIGSERIAL PRIMARY KEY,
    key TEXT NOT NULL UNIQUE,
    value TEXT,
    expiry_ts BIGINT,
    created_ts BIGINT NOT NULL DEFAULT 0
);

-- STO-34a：`event_edges` 已删除。DAG 邻接关系以 `events.prev_events`（JSONB，
-- 保真源，保留原始数组顺序）为唯一来源，反向查询由 `idx_events_prev_events_gin` 服务。
-- 旧库残留的表由文件尾部「废弃表清理」段的 `DROP TABLE IF EXISTS event_edges` 收敛。


-- ============================================================================
-- Part 10: Account Data Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS filters (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    filter_id TEXT NOT NULL,
    content JSONB NOT NULL DEFAULT '{}',
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_filters PRIMARY KEY (id),
    CONSTRAINT uq_filters_user_filter UNIQUE (user_id, filter_id)
);

CREATE TABLE IF NOT EXISTS user_filters (
    id BIGSERIAL PRIMARY KEY,
    user_id VARCHAR(255) NOT NULL,
    filter_id VARCHAR(255) NOT NULL,
    filter_json JSONB NOT NULL DEFAULT '{}',
    created_ts BIGINT NOT NULL,
    CONSTRAINT uq_user_filters_user_filter UNIQUE (user_id, filter_id)
);

CREATE TABLE IF NOT EXISTS openid_tokens (
    id BIGSERIAL,
    token TEXT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL,
    is_valid BOOLEAN DEFAULT TRUE,
    CONSTRAINT pk_openid_tokens PRIMARY KEY (id),
    CONSTRAINT uq_openid_tokens_token UNIQUE (token),
    CONSTRAINT fk_openid_tokens_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS account_data (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    data_type TEXT NOT NULL,
    content JSONB NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT pk_account_data PRIMARY KEY (id),
    CONSTRAINT uq_account_data_user_type UNIQUE (user_id, data_type)
);

CREATE TABLE IF NOT EXISTS room_account_data (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    data_type TEXT NOT NULL,
    data JSONB NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT pk_room_account_data PRIMARY KEY (id),
    CONSTRAINT uq_room_account_data_user_room_type UNIQUE (user_id, room_id, data_type)
);


CREATE TABLE IF NOT EXISTS account_data_callbacks (
    id BIGSERIAL,
    callback_name TEXT NOT NULL,
    is_enabled BOOLEAN DEFAULT TRUE,
    data_types TEXT[] DEFAULT '{}',
    config JSONB DEFAULT '{}',
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_account_data_callbacks PRIMARY KEY (id),
    CONSTRAINT uq_account_data_callbacks_name UNIQUE (callback_name)
);

CREATE TABLE IF NOT EXISTS threepid_validation_session (
    id BIGSERIAL PRIMARY KEY,
    session_id TEXT NOT NULL UNIQUE,
    medium TEXT NOT NULL,
    address TEXT NOT NULL,
    client_secret TEXT NOT NULL,
    token TEXT NOT NULL,
    send_attempt INT NOT NULL DEFAULT 0,
    next_link TEXT,
    is_validated BOOLEAN NOT NULL DEFAULT FALSE,
    validated_at BIGINT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL
);

-- ============================================================================
-- Part 11: Background Task Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS background_updates (
    id BIGSERIAL,
    update_name TEXT NOT NULL,
    job_name TEXT,
    job_type TEXT,
    description TEXT,
    table_name TEXT,
    column_name TEXT,
    is_running BOOLEAN DEFAULT FALSE,
    status TEXT DEFAULT 'pending',
    progress JSONB DEFAULT '{}',
    total_items INTEGER DEFAULT 0,
    processed_items INTEGER DEFAULT 0,
    created_ts BIGINT,
    started_ts BIGINT,
    completed_ts BIGINT,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    error_message TEXT,
    retry_count INTEGER DEFAULT 0,
    max_retries INTEGER DEFAULT 3,
    batch_size INTEGER DEFAULT 100,
    sleep_ms INTEGER DEFAULT 100,
    depends_on JSONB DEFAULT '[]',
    metadata JSONB DEFAULT '{}',
    CONSTRAINT pk_background_updates PRIMARY KEY (id),
    CONSTRAINT uq_background_updates_name UNIQUE (update_name)
);

CREATE TABLE IF NOT EXISTS background_update_locks (
    lock_name TEXT PRIMARY KEY,
    owner TEXT,
    acquired_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS background_update_history (
    id BIGSERIAL PRIMARY KEY,
    job_name TEXT NOT NULL,
    execution_start_ts BIGINT NOT NULL,
    execution_end_ts BIGINT,
    status TEXT NOT NULL,
    items_processed INTEGER NOT NULL DEFAULT 0,
    error_message TEXT,
    metadata JSONB
);

CREATE TABLE IF NOT EXISTS background_update_stats (
    id BIGSERIAL PRIMARY KEY,
    job_name TEXT NOT NULL,
    total_updates INTEGER NOT NULL DEFAULT 0,
    completed_updates INTEGER NOT NULL DEFAULT 0,
    failed_updates INTEGER NOT NULL DEFAULT 0,
    last_run_ts BIGINT,
    next_run_ts BIGINT,
    average_duration_ms BIGINT NOT NULL DEFAULT 0,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT
);

CREATE TABLE IF NOT EXISTS workers (
    id BIGSERIAL,
    worker_id TEXT NOT NULL,
    worker_name TEXT NOT NULL,
    worker_type TEXT NOT NULL,
    host TEXT NOT NULL DEFAULT 'localhost',
    port INTEGER NOT NULL DEFAULT 8080,
    status TEXT NOT NULL DEFAULT 'starting',
    last_heartbeat_ts BIGINT,
    started_ts BIGINT NOT NULL,
    stopped_ts BIGINT,
    config JSONB DEFAULT '{}',
    metadata JSONB DEFAULT '{}',
    version TEXT,
    is_enabled BOOLEAN DEFAULT TRUE,
    CONSTRAINT pk_workers PRIMARY KEY (id),
    CONSTRAINT uq_workers_id UNIQUE (worker_id)
);

CREATE TABLE IF NOT EXISTS worker_commands (
    id BIGSERIAL,
    command_id TEXT NOT NULL,
    target_worker_id TEXT NOT NULL,
    source_worker_id TEXT,
    command_type TEXT NOT NULL,
    command_data JSONB DEFAULT '{}',
    priority INTEGER DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    created_ts BIGINT NOT NULL,
    sent_ts BIGINT,
    completed_ts BIGINT,
    error_message TEXT,
    retry_count INTEGER DEFAULT 0,
    max_retries INTEGER DEFAULT 3,
    next_retry_ts BIGINT,
    CONSTRAINT pk_worker_commands PRIMARY KEY (id),
    CONSTRAINT uq_worker_commands_id UNIQUE (command_id)
);

CREATE SEQUENCE IF NOT EXISTS worker_events_stream_id_seq;
CREATE TABLE IF NOT EXISTS worker_events (
    id BIGSERIAL,
    event_id TEXT NOT NULL,
    stream_id BIGINT NOT NULL DEFAULT nextval('worker_events_stream_id_seq'),
    event_type TEXT NOT NULL,
    room_id TEXT,
    sender TEXT,
    event_data JSONB DEFAULT '{}',
    created_ts BIGINT NOT NULL,
    processed_by JSONB DEFAULT '[]',
    CONSTRAINT pk_worker_events PRIMARY KEY (id),
    CONSTRAINT uq_worker_events_id UNIQUE (event_id)
);

CREATE TABLE IF NOT EXISTS worker_statistics (
    id BIGSERIAL,
    worker_id TEXT NOT NULL,
    total_messages_sent BIGINT DEFAULT 0,
    total_messages_received BIGINT DEFAULT 0,
    total_errors BIGINT DEFAULT 0,
    last_message_ts BIGINT,
    last_error_ts BIGINT,
    avg_processing_time_ms BIGINT,
    uptime_seconds BIGINT DEFAULT 0,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT pk_worker_statistics PRIMARY KEY (id)
);

-- Worker load metrics reported through the heartbeat payload (`load_stats`).
-- Written by `WorkerStorage::upsert_statistics`; all six are nullable because a
-- heartbeat may report only a subset. Added via idempotent ALTER so the single
-- consolidated baseline can be re-applied over an existing schema.
-- No FK to `workers(worker_id)` on purpose: a heartbeat may arrive before (or
-- without) registration, and a FK would turn that into a 500. The semantics are
-- "reported ⇒ recorded".
ALTER TABLE worker_statistics ADD COLUMN IF NOT EXISTS cpu_usage REAL;
ALTER TABLE worker_statistics ADD COLUMN IF NOT EXISTS memory_usage BIGINT;
ALTER TABLE worker_statistics ADD COLUMN IF NOT EXISTS active_connections INTEGER;
ALTER TABLE worker_statistics ADD COLUMN IF NOT EXISTS requests_per_second REAL;
ALTER TABLE worker_statistics ADD COLUMN IF NOT EXISTS average_latency_ms REAL;
ALTER TABLE worker_statistics ADD COLUMN IF NOT EXISTS queue_depth INTEGER;
ALTER TABLE worker_statistics ADD COLUMN IF NOT EXISTS last_heartbeat_ts BIGINT;
-- Required by `INSERT … ON CONFLICT (worker_id) DO UPDATE` (the heartbeat
-- upsert): without a unique constraint every heartbeat would append a duplicate
-- counter row. Declared as a CONSTRAINT, not a `CREATE UNIQUE INDEX uq_…`:
-- the v11-10 cleanup DO block below deliberately drops every explicit `uq_*`
-- index that is not constraint-backed, and it *did* drop this one on the first
-- run (NOTICE: "Dropped redundant UNIQUE INDEX: …uq_worker_statistics_worker_id"),
-- which would have broken ON CONFLICT at runtime. The `pg_constraint` guard is
-- the file's established idempotency pattern (constraints have no
-- `IF NOT EXISTS`); cf. `pk_typing` below.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conrelid = 'worker_statistics'::regclass
          AND conname = 'uq_worker_statistics_worker_id'
    ) THEN
        ALTER TABLE worker_statistics ADD CONSTRAINT uq_worker_statistics_worker_id UNIQUE (worker_id);
    END IF;
END $$;

CREATE TABLE IF NOT EXISTS worker_task_assignments (
    id BIGSERIAL PRIMARY KEY,
    task_id TEXT NOT NULL UNIQUE,
    task_type TEXT NOT NULL,
    task_data JSONB NOT NULL DEFAULT '{}',
    priority INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    assigned_worker_id TEXT,
    assigned_ts BIGINT,
    created_ts BIGINT NOT NULL,
    completed_ts BIGINT,
    result JSONB,
    error_message TEXT,
    retry_count INTEGER NOT NULL DEFAULT 0,
    max_retries INTEGER NOT NULL DEFAULT 3,
    next_retry_ts BIGINT,
    CONSTRAINT fk_worker_task_assignments_worker FOREIGN KEY (assigned_worker_id) REFERENCES workers(worker_id) ON DELETE SET NULL
);

CREATE TABLE IF NOT EXISTS replication_positions (
    id BIGSERIAL PRIMARY KEY,
    worker_id TEXT NOT NULL,
    stream_name TEXT NOT NULL,
    stream_position BIGINT NOT NULL DEFAULT 0,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT uq_replication_positions_worker_stream UNIQUE (worker_id, stream_name),
    CONSTRAINT fk_replication_positions_worker FOREIGN KEY (worker_id) REFERENCES workers(worker_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS sync_stream_id (
    id BIGSERIAL,
    stream_type TEXT,
    last_id BIGINT DEFAULT 0,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_sync_stream_id PRIMARY KEY (id),
    CONSTRAINT uq_sync_stream_id_type UNIQUE (stream_type)
);

-- ============================================================================
-- Part 12: Module Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS modules (
    id BIGSERIAL,
    module_name TEXT NOT NULL,
    module_type TEXT NOT NULL,
    is_enabled BOOLEAN DEFAULT TRUE,
    config JSONB DEFAULT '{}',
    priority INTEGER DEFAULT 0,
    version TEXT NOT NULL DEFAULT '1.0.0',
    last_executed_ts BIGINT,
    execution_count INTEGER NOT NULL DEFAULT 0,
    error_count INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    description TEXT,
    CONSTRAINT pk_modules PRIMARY KEY (id),
    CONSTRAINT uq_modules_name UNIQUE (module_name)
);

-- Password auth providers registered through the admin API
-- (`/_synapse/admin/v1/password_auth_providers`). The table was missing while the routes,
-- the `PasswordAuthProvider` model and the storage methods already existed — the storage
-- methods were stubs (`Err(RowNotFound)` / `Ok(vec![])`), so POST always failed and GET was
-- always empty (D-40). `provider_name` is unique so POST is an idempotent create-or-update:
-- it is the only write path for this table (no PUT/DELETE route is registered).
CREATE TABLE IF NOT EXISTS password_auth_providers (
    id BIGSERIAL,
    provider_name TEXT NOT NULL,
    provider_type TEXT NOT NULL,
    config JSONB DEFAULT '{}',
    is_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    priority INTEGER NOT NULL DEFAULT 0,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT pk_password_auth_providers PRIMARY KEY (id),
    CONSTRAINT uq_password_auth_providers_name UNIQUE (provider_name)
);

CREATE TABLE IF NOT EXISTS module_execution_logs (
    id BIGSERIAL,
    module_id BIGINT,
    execution_type TEXT NOT NULL DEFAULT 'module_execution',
    input_data JSONB,
    output_data JSONB,
    is_success BOOLEAN NOT NULL DEFAULT TRUE,
    error_message TEXT,
    execution_time_ms BIGINT,
    module_name TEXT NOT NULL DEFAULT '',
    module_type TEXT NOT NULL DEFAULT '',
    event_id TEXT,
    room_id TEXT,
    metadata JSONB,
    executed_ts BIGINT NOT NULL,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT,
    CONSTRAINT pk_module_execution_logs PRIMARY KEY (id),
    CONSTRAINT fk_module_execution_logs_module FOREIGN KEY (module_id) REFERENCES modules(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS spam_check_results (
    id BIGSERIAL PRIMARY KEY,
    event_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    event_type TEXT NOT NULL,
    content JSONB,
    result TEXT NOT NULL,
    score INTEGER NOT NULL DEFAULT 0,
    reason TEXT,
    checker_module TEXT NOT NULL,
    checked_ts BIGINT NOT NULL,
    action_taken TEXT,
    created_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS third_party_rule_results (
    id BIGSERIAL PRIMARY KEY,
    event_id TEXT,
    room_id TEXT,
    sender TEXT NOT NULL,
    event_type TEXT NOT NULL,
    rule_name TEXT NOT NULL,
    is_allowed BOOLEAN DEFAULT TRUE,
    reason TEXT,
    modified_content JSONB,
    checked_ts BIGINT NOT NULL,
    created_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS media_callbacks (
    id BIGSERIAL,
    callback_name TEXT NOT NULL,
    callback_type TEXT NOT NULL,
    is_enabled BOOLEAN DEFAULT TRUE,
    url TEXT NOT NULL,
    headers JSONB DEFAULT '{}',
    method TEXT NOT NULL DEFAULT 'POST',
    timeout_ms INTEGER NOT NULL DEFAULT 5000,
    retry_count INTEGER NOT NULL DEFAULT 3,
    updated_ts BIGINT NOT NULL,
    media_id TEXT NOT NULL DEFAULT '',
    user_id TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending',
    result JSONB,
    completed_ts BIGINT,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_media_callbacks PRIMARY KEY (id),
    CONSTRAINT uq_media_callbacks_name UNIQUE (callback_name)
);

-- ============================================================================
-- Part 13: Additional Tables (burn_after_read, key_rotation, etc.)
-- ============================================================================

CREATE TABLE IF NOT EXISTS burn_after_read_settings (
    user_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    is_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    burn_after_ms BIGINT NOT NULL DEFAULT 60000,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    PRIMARY KEY (user_id, room_id)
);

CREATE TABLE IF NOT EXISTS burn_after_read_pending (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    delete_ts BIGINT NOT NULL,
    is_processed BOOLEAN NOT NULL DEFAULT FALSE,
    retry_count INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    is_dead_letter BOOLEAN NOT NULL DEFAULT FALSE,
    next_retry_ts BIGINT NOT NULL DEFAULT 0,
    UNIQUE(user_id, room_id, event_id)
);

-- P1-3：finalize 因 DB 抖动失败后，按 retry_count 写入指数退避的下次重试
-- 时刻；到期扫描按该列过滤，避免每 5s 对同一批行做无效重试。
ALTER TABLE burn_after_read_pending
    ADD COLUMN IF NOT EXISTS next_retry_ts BIGINT NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS burn_after_read_log (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    burned_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS burn_after_read_user_defaults (
    user_id TEXT NOT NULL PRIMARY KEY,
    default_burn_ms BIGINT NOT NULL DEFAULT 60000,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT
);

CREATE TABLE IF NOT EXISTS key_rotation_pending (
    room_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    triggered_by_user_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    PRIMARY KEY (room_id, triggered_by_user_id)
);

CREATE TABLE IF NOT EXISTS key_rotation_state (
    user_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    is_rotated BOOLEAN NOT NULL DEFAULT FALSE,
    rotated_at BIGINT,
    PRIMARY KEY (user_id, room_id)
);

CREATE TABLE IF NOT EXISTS megolm_key_shares (
    room_id            TEXT   NOT NULL,
    session_id         TEXT   NOT NULL,
    recipient_user_id  TEXT   NOT NULL,
    share_reason       TEXT   NOT NULL,
    shared_at          BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::BIGINT * 1000),
    PRIMARY KEY (room_id, session_id, recipient_user_id)
);

CREATE TABLE IF NOT EXISTS key_rotation_config (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS megolm_session_keys (
    id UUID DEFAULT gen_random_uuid(),
    user_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    encrypted_key TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    CONSTRAINT pk_megolm_session_keys PRIMARY KEY (id),
    CONSTRAINT uq_megolm_session_keys UNIQUE (user_id, session_id)
);

-- ============================================================================
-- Part 14: Security Tables
-- ============================================================================


CREATE TABLE IF NOT EXISTS rate_limits (
    user_id TEXT PRIMARY KEY,
    messages_per_second DOUBLE PRECISION,
    burst_count INTEGER,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT fk_rate_limits_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS event_reports (
    id BIGSERIAL,
    event_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    reporter_user_id TEXT NOT NULL,
    reported_user_id TEXT,
    event_json JSONB,
    reason TEXT,
    description TEXT,
    status TEXT DEFAULT 'open',
    score INTEGER DEFAULT 0,
    received_ts BIGINT NOT NULL,
    resolved_at BIGINT,
    resolved_by TEXT,
    resolution_reason TEXT,
    CONSTRAINT pk_event_reports PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS report_rate_limits (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    report_count INTEGER DEFAULT 0,
    is_blocked BOOLEAN DEFAULT FALSE,
    blocked_until_at BIGINT,
    block_reason TEXT,
    last_report_at BIGINT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_report_rate_limits PRIMARY KEY (id),
    CONSTRAINT uq_report_rate_limits_user UNIQUE (user_id),
    CONSTRAINT fk_report_rate_limits_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID
);

CREATE TABLE IF NOT EXISTS audit_events (
    event_id TEXT PRIMARY KEY,
    actor_id TEXT NOT NULL,
    action TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    result TEXT NOT NULL,
    request_id TEXT NOT NULL,
    details JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_ts BIGINT NOT NULL
);

-- Append-only guard for `audit_events`. Only the retention cleanup path may
-- delete rows, and it must opt in per transaction with
-- `SELECT set_config('synapse.allow_audit_delete','true',true)`
-- (`synapse-storage/src/audit.rs::delete_events_before` already does this).
-- Folded from the deleted `20260710190001_audit_log_append_only.sql`.
CREATE OR REPLACE FUNCTION prevent_audit_delete()
RETURNS TRIGGER AS $$
BEGIN
    IF current_setting('synapse.allow_audit_delete', true) IS DISTINCT FROM 'true' THEN
        RAISE EXCEPTION 'audit_events is append-only: deletes are forbidden';
    END IF;
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

DO $$
BEGIN
    -- `tgrelid` is REQUIRED: `pg_trigger` is a cluster-wide catalog, so matching on
    -- `tgname` alone makes this guard skip when any OTHER schema (e.g. a leftover
    -- `test_isolation_template_*` template) already owns a trigger with this name —
    -- the same schema-blind bug class fixed for `pg_constraint` guards earlier.
    -- `'audit_events'::regclass` resolves through the active `search_path`.
    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgname = 'trg_prevent_audit_delete' AND tgrelid = 'audit_events'::regclass
    ) THEN
        CREATE TRIGGER trg_prevent_audit_delete
            BEFORE DELETE ON audit_events
            FOR EACH ROW EXECUTE FUNCTION prevent_audit_delete();
    END IF;
END $$;

CREATE TABLE IF NOT EXISTS feature_flags (
    flag_key TEXT PRIMARY KEY,
    target_scope TEXT NOT NULL,
    rollout_percent INTEGER NOT NULL DEFAULT 0,
    expires_at BIGINT,
    reason TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'draft',
    created_by TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS feature_flag_targets (
    id BIGSERIAL PRIMARY KEY,
    flag_key TEXT NOT NULL,
    subject_type TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT fk_feature_flag_targets_flag_key
        FOREIGN KEY (flag_key) REFERENCES feature_flags(flag_key) ON DELETE CASCADE,
    CONSTRAINT uq_feature_flag_targets UNIQUE (flag_key, subject_type, subject_id)
);

-- ============================================================================
-- Part 15: State Group Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS state_groups (
    id BIGSERIAL,
    room_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    state_hash TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_state_groups PRIMARY KEY (id),
    CONSTRAINT uq_state_groups_hash UNIQUE (state_hash),
    CONSTRAINT fk_state_groups_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
    CONSTRAINT fk_state_groups_event FOREIGN KEY (event_id) REFERENCES events(event_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS state_group_edges (
    state_group_id BIGINT NOT NULL,
    prev_state_group_id BIGINT NOT NULL,
    CONSTRAINT pk_state_group_edges PRIMARY KEY (state_group_id, prev_state_group_id),
    CONSTRAINT fk_state_group_edges_from FOREIGN KEY (state_group_id) REFERENCES state_groups(id) ON DELETE CASCADE,
    CONSTRAINT fk_state_group_edges_to FOREIGN KEY (prev_state_group_id) REFERENCES state_groups(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS event_to_state_groups (
    event_id TEXT NOT NULL,
    state_group_id BIGINT NOT NULL,
    CONSTRAINT pk_event_to_state_groups PRIMARY KEY (event_id),
    CONSTRAINT fk_event_to_state_groups_event FOREIGN KEY (event_id) REFERENCES events(event_id) ON DELETE CASCADE,
    CONSTRAINT fk_event_to_state_groups_sg FOREIGN KEY (state_group_id) REFERENCES state_groups(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS state_group_state (
    state_group_id BIGINT NOT NULL,
    event_type TEXT NOT NULL,
    state_key TEXT NOT NULL,
    event_id TEXT NOT NULL,
    CONSTRAINT pk_state_group_state PRIMARY KEY (state_group_id, event_type, state_key),
    CONSTRAINT fk_state_group_state_sg FOREIGN KEY (state_group_id) REFERENCES state_groups(id) ON DELETE CASCADE,
    CONSTRAINT fk_state_group_state_event FOREIGN KEY (event_id) REFERENCES events(event_id) ON DELETE CASCADE
);

-- ============================================================================
-- Part 16: Token Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS refresh_token_usage (
    id BIGSERIAL,
    refresh_token_id BIGINT NOT NULL,
    user_id TEXT NOT NULL,
    old_access_token_id TEXT,
    new_access_token_id TEXT,
    used_ts BIGINT NOT NULL,
    ip_address TEXT,
    user_agent TEXT,
    is_success BOOLEAN DEFAULT TRUE,
    error_message TEXT,
    CONSTRAINT pk_refresh_token_usage PRIMARY KEY (id),
    CONSTRAINT fk_refresh_token_usage_token FOREIGN KEY (refresh_token_id) REFERENCES refresh_tokens(id) ON DELETE CASCADE NOT VALID,
    CONSTRAINT fk_refresh_token_usage_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID
);

CREATE TABLE IF NOT EXISTS refresh_token_families (
    id BIGSERIAL,
    family_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT,
    created_ts BIGINT NOT NULL,
    last_refresh_ts BIGINT,
    refresh_count INTEGER DEFAULT 0,
    is_compromised BOOLEAN DEFAULT FALSE,
    compromised_at BIGINT,
    CONSTRAINT pk_refresh_token_families PRIMARY KEY (id),
    CONSTRAINT uq_refresh_token_families_id UNIQUE (family_id),
    CONSTRAINT fk_refresh_token_families_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID,
    CONSTRAINT fk_refresh_token_families_device FOREIGN KEY (user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE NOT VALID
);

CREATE TABLE IF NOT EXISTS refresh_token_rotations (
    id BIGSERIAL,
    family_id TEXT NOT NULL,
    old_token_hash TEXT,
    new_token_hash TEXT NOT NULL,
    rotated_ts BIGINT NOT NULL,
    rotation_reason TEXT,
    CONSTRAINT pk_refresh_token_rotations PRIMARY KEY (id),
    CONSTRAINT fk_refresh_token_rotations_family FOREIGN KEY (family_id) REFERENCES refresh_token_families(family_id) ON DELETE CASCADE NOT VALID
);

CREATE TABLE IF NOT EXISTS registration_tokens (
    id BIGSERIAL,
    token TEXT NOT NULL,
    token_type TEXT DEFAULT 'single_use',
    description TEXT,
    max_uses INTEGER DEFAULT 0,
    uses_count INTEGER DEFAULT 0,
    is_used BOOLEAN DEFAULT FALSE,
    is_enabled BOOLEAN DEFAULT TRUE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    expires_at BIGINT,
    last_used_ts BIGINT,
    created_by TEXT,
    allowed_email_domains TEXT[],
    allowed_user_ids TEXT[],
    auto_join_rooms TEXT[],
    display_name TEXT,
    email TEXT,
    CONSTRAINT pk_registration_tokens PRIMARY KEY (id),
    CONSTRAINT uq_registration_tokens_token UNIQUE (token)
);

CREATE TABLE IF NOT EXISTS registration_token_usage (
    id BIGSERIAL,
    token_id BIGINT,
    user_id TEXT NOT NULL,
    used_ts BIGINT NOT NULL,
    token TEXT,
    username TEXT,
    email TEXT,
    ip_address TEXT,
    user_agent TEXT,
    is_success BOOLEAN NOT NULL DEFAULT TRUE,
    error_message TEXT,
    CONSTRAINT pk_registration_token_usage PRIMARY KEY (id),
    CONSTRAINT fk_registration_token_usage_token FOREIGN KEY (token_id) REFERENCES registration_tokens(id) ON DELETE CASCADE,
    CONSTRAINT fk_registration_token_usage_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID
);

CREATE TABLE IF NOT EXISTS registration_token_batches (
    id BIGSERIAL PRIMARY KEY,
    batch_id TEXT NOT NULL UNIQUE,
    description TEXT,
    token_count INTEGER NOT NULL,
    tokens_used INTEGER NOT NULL DEFAULT 0,
    created_by TEXT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    is_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    allowed_email_domains TEXT[],
    auto_join_rooms TEXT[]
);

-- ============================================================================
-- Part 17: Application Service Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS application_services (
    id BIGSERIAL,
    as_id TEXT NOT NULL,
    -- 2026-10-14: `url` 改为可空 —— 对齐上游 20273，`url: null` 的 appservice
    -- （bridge 双傀儡注册）没有推送端点，服务器不得为它排队事件/临时数据。
    -- ⚠️ 存量库靠文件尾部的幂等 `ALTER ... DROP NOT NULL` 摘约束
    -- （`CREATE TABLE IF NOT EXISTS` 对已存在的表是 no-op）。
    url TEXT,
    as_token TEXT NOT NULL,
    hs_token TEXT NOT NULL,
    sender_localpart TEXT NOT NULL,
    is_enabled BOOLEAN DEFAULT FALSE,
    is_rate_limited BOOLEAN DEFAULT TRUE,
    protocols TEXT[] DEFAULT '{}',
    namespaces JSONB DEFAULT '{}',
    api_key TEXT,
    config JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    description TEXT,
    CONSTRAINT pk_application_services PRIMARY KEY (id),
    CONSTRAINT uq_application_services_id UNIQUE (as_id)
);

CREATE TABLE IF NOT EXISTS application_service_state (
    id BIGSERIAL,
    as_id TEXT NOT NULL,
    state_key TEXT NOT NULL,
    value JSONB NOT NULL,
    state_value TEXT,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT pk_application_service_state PRIMARY KEY (id),
    CONSTRAINT uq_application_service_state_as_key UNIQUE (as_id, state_key),
    CONSTRAINT fk_application_service_state_as FOREIGN KEY (as_id) REFERENCES application_services(as_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS application_service_transactions (
    id BIGSERIAL,
    as_id TEXT NOT NULL,
    txn_id TEXT NOT NULL,
    data JSONB DEFAULT '{}',
    is_processed BOOLEAN DEFAULT FALSE,
    processed_ts BIGINT,
    created_ts BIGINT NOT NULL,
    transaction_id TEXT,
    events JSONB,
    sent_ts BIGINT,
    completed_ts BIGINT,
    retry_count INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    CONSTRAINT pk_application_service_transactions PRIMARY KEY (id),
    CONSTRAINT uq_application_service_transactions_as_txn UNIQUE (as_id, txn_id)
);

CREATE TABLE IF NOT EXISTS application_service_events (
    id BIGSERIAL,
    as_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    room_id TEXT,
    event_type TEXT,
    is_processed BOOLEAN DEFAULT FALSE,
    processed_ts BIGINT,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_application_service_events PRIMARY KEY (id),
    CONSTRAINT uq_application_service_events_event UNIQUE (event_id)
);

CREATE TABLE IF NOT EXISTS application_service_user_namespaces (
    id BIGSERIAL,
    as_id TEXT NOT NULL,
    namespace TEXT NOT NULL,
    is_exclusive BOOLEAN DEFAULT TRUE,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_application_service_user_namespaces PRIMARY KEY (id),
    CONSTRAINT fk_application_service_user_namespaces_as FOREIGN KEY (as_id) REFERENCES application_services(as_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS application_service_room_alias_namespaces (
    id BIGSERIAL,
    as_id TEXT NOT NULL,
    namespace TEXT NOT NULL,
    is_exclusive BOOLEAN DEFAULT TRUE,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_application_service_room_alias_namespaces PRIMARY KEY (id),
    CONSTRAINT fk_application_service_room_alias_namespaces_as FOREIGN KEY (as_id) REFERENCES application_services(as_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS application_service_room_namespaces (
    id BIGSERIAL,
    as_id TEXT NOT NULL,
    namespace TEXT NOT NULL,
    is_exclusive BOOLEAN DEFAULT TRUE,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_application_service_room_namespaces PRIMARY KEY (id),
    CONSTRAINT fk_application_service_room_namespaces_as FOREIGN KEY (as_id) REFERENCES application_services(as_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS application_service_users (
    as_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    displayname TEXT,
    avatar_url TEXT,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_application_service_users PRIMARY KEY (as_id, user_id),
    CONSTRAINT fk_application_service_users_as FOREIGN KEY (as_id) REFERENCES application_services(as_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS application_service_statistics (
    id BIGSERIAL PRIMARY KEY,
    as_id TEXT NOT NULL UNIQUE,
    name TEXT,
    is_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    is_rate_limited BOOLEAN NOT NULL DEFAULT TRUE,
    virtual_user_count BIGINT NOT NULL DEFAULT 0,
    pending_event_count BIGINT NOT NULL DEFAULT 0,
    pending_transaction_count BIGINT NOT NULL DEFAULT 0,
    last_seen_ts BIGINT,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT fk_application_service_statistics_as FOREIGN KEY (as_id) REFERENCES application_services(as_id) ON DELETE CASCADE
);

-- ============================================================================
-- Part 18: Sliding Sync Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS sliding_sync_lists (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    conn_id TEXT,
    list_key TEXT NOT NULL,
    sort JSONB DEFAULT '[]',
    filters JSONB DEFAULT '{}',
    room_subscription JSONB DEFAULT '{}',
    ranges JSONB DEFAULT '[]',
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL
);

-- B9: 每条连接保留有界的一批 token（见 `SlidingSyncStorage::create_or_update_token`）。
--
-- 对齐上游 Synapse `SlidingSyncConnectionStore` 语义：只要 pos 仍落在该连接最近
-- N 个已签发 pos 内就允许续传，只有 truly unknown（或已过期）才回
-- `M_UNKNOWN_POS`。因此这里每轮同步**插入新行**而不是原地覆盖，
-- 唯一键因此落在 `token` 上（见 `idx_sliding_sync_tokens_token`）。
CREATE TABLE IF NOT EXISTS sliding_sync_tokens (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    conn_id TEXT,
    token TEXT NOT NULL,
    pos BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    -- S14: 增量同步 timeline 水位线（events.stream_ordering 快照）。
    -- 续传旧 pos 必须用该 pos 自己那一行的水位线，否则
    -- [旧 pos, 最新水位线] 之间的 timeline 事件会被永久跳过。
    event_stream_pos BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS sliding_sync_rooms (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    conn_id TEXT,
    list_key TEXT,
    bump_stamp BIGINT DEFAULT 0,
    highlight_count INTEGER DEFAULT 0,
    notification_count INTEGER DEFAULT 0,
    is_dm BOOLEAN DEFAULT FALSE,
    is_encrypted BOOLEAN DEFAULT FALSE,
    is_tombstoned BOOLEAN DEFAULT FALSE,
    is_invited BOOLEAN DEFAULT FALSE,
    -- B7 / MSC3575: 房间 `m.room.create` 事件的 `type`（space ⇒ 'm.space'，
    -- 普通房间 ⇒ NULL）。物化时从 `events` 投影，客户端自定义类型也原样保存。
    room_type TEXT,
    name TEXT,
    avatar TEXT,
    timestamp BIGINT DEFAULT 0,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL
);

-- 基线重放是 add-only：`CREATE TABLE IF NOT EXISTS` 对**已部署**的
-- `sliding_sync_rooms` 整体空转，不会补上新增的 `room_type` 列
-- （2026-11-14 实测：部署后 `information_schema.columns` 里 room_type 计数仍为 0，
--  而 B7 的物化路径会写这一列 ⇒ 线上 upsert 直接 42703 column does not exist）。
-- 因此新增列必须自带一条幂等 ALTER，新库由上面的 CREATE TABLE 覆盖。
ALTER TABLE sliding_sync_rooms ADD COLUMN IF NOT EXISTS room_type TEXT;

-- ============================================================================
-- Part 19: Thread Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS thread_roots (
    id BIGSERIAL,
    room_id TEXT NOT NULL,
    root_event_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    thread_id TEXT,
    reply_count BIGINT DEFAULT 0,
    last_reply_event_id TEXT,
    last_reply_sender TEXT,
    last_reply_ts BIGINT,
    participants JSONB DEFAULT '[]',
    is_fetched BOOLEAN DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_thread_roots PRIMARY KEY (id),
    CONSTRAINT uq_thread_roots_room_root_event UNIQUE (room_id, root_event_id),
    CONSTRAINT fk_thread_roots_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS thread_replies (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    root_event_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    in_reply_to_event_id TEXT,
    content JSONB NOT NULL DEFAULT '{}',
    origin_server_ts BIGINT NOT NULL,
    is_edited BOOLEAN NOT NULL DEFAULT FALSE,
    is_redacted BOOLEAN NOT NULL DEFAULT FALSE,
    redaction_reason TEXT,
    created_ts BIGINT NOT NULL,
    CONSTRAINT uq_thread_replies_room_event UNIQUE (room_id, event_id),
    CONSTRAINT fk_thread_replies_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

-- ⚠️ 同 global_invite_blocklist 的先例：`CREATE TABLE IF NOT EXISTS` 对已存在
-- `thread_replies` 的库不会加列，必须再补一次幂等 ALTER（全新库上是 no-op）。
ALTER TABLE thread_replies ADD COLUMN IF NOT EXISTS redaction_reason TEXT;

CREATE TABLE IF NOT EXISTS thread_relations (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    relates_to_event_id TEXT NOT NULL,
    relation_type TEXT NOT NULL,
    thread_id TEXT,
    is_falling_back BOOLEAN NOT NULL DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    CONSTRAINT uq_thread_relations_room_event_type UNIQUE (room_id, event_id, relation_type),
    CONSTRAINT fk_thread_relations_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS thread_subscriptions (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    notification_level TEXT DEFAULT 'all',
    is_muted BOOLEAN DEFAULT FALSE,
    is_pinned BOOLEAN DEFAULT FALSE,
    subscribed_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT uq_thread_subscriptions UNIQUE (room_id, thread_id, user_id),
    CONSTRAINT fk_thread_subscriptions_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
    CONSTRAINT fk_thread_subscriptions_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

-- STO-16：存量库补外键。`thread_read_receipts` 早已有 CASCADE 外键，而
-- `thread_subscriptions` 没有，房间/用户删除后留下孤儿订阅行。新库由上面的
-- CREATE TABLE 直接带上约束；存量库在这里以 NOT VALID 追加，避免长表全量校验
-- 阻塞启动，随后由 `scripts/migration/cleanup_thread_orphans.sql` 清理孤儿并
-- VALIDATE。
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_thread_subscriptions_room') THEN
        ALTER TABLE thread_subscriptions
            ADD CONSTRAINT fk_thread_subscriptions_room
            FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE NOT VALID;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_thread_subscriptions_user') THEN
        ALTER TABLE thread_subscriptions
            ADD CONSTRAINT fk_thread_subscriptions_user
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID;
    END IF;
END $$;

CREATE TABLE IF NOT EXISTS thread_read_receipts (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    last_read_event_id TEXT,
    last_read_ts BIGINT NOT NULL DEFAULT 0,
    unread_count INTEGER NOT NULL DEFAULT 0,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT uq_thread_read_receipts_room_thread_user UNIQUE (room_id, thread_id, user_id),
    CONSTRAINT fk_thread_read_receipts_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
    CONSTRAINT fk_thread_read_receipts_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

-- ============================================================================
-- Part 20: Misc Tables
-- ============================================================================

CREATE TABLE IF NOT EXISTS typing (
    user_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    is_typing BOOLEAN DEFAULT FALSE,
    last_active_ts BIGINT NOT NULL,
    CONSTRAINT pk_typing PRIMARY KEY (user_id, room_id)
);

CREATE TABLE IF NOT EXISTS to_device_messages (
    id BIGSERIAL PRIMARY KEY,
    sender_user_id VARCHAR(255) NOT NULL,
    sender_device_id VARCHAR(255) NOT NULL,
    recipient_user_id VARCHAR(255) NOT NULL,
    recipient_device_id VARCHAR(255) NOT NULL,
    event_type VARCHAR(255) NOT NULL,
    content JSONB NOT NULL DEFAULT '{}',
    message_id VARCHAR(255),
    stream_id BIGINT NOT NULL,
    created_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS to_device_transactions (
    id BIGSERIAL PRIMARY KEY,
    transaction_id TEXT,
    message_id TEXT,
    sender_user_id TEXT NOT NULL,
    sender_device_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT uq_to_device_transactions_txn UNIQUE (transaction_id, sender_user_id, sender_device_id)
);

CREATE TABLE IF NOT EXISTS device_lists_changes (
    id BIGSERIAL PRIMARY KEY,
    user_id VARCHAR(255) NOT NULL,
    device_id VARCHAR(255),
    change_type VARCHAR(50) NOT NULL,
    stream_id BIGINT NOT NULL,
    created_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS device_lists_stream (
    stream_id BIGSERIAL PRIMARY KEY,
    user_id VARCHAR(255) NOT NULL,
    device_id VARCHAR(255),
    created_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS room_ephemeral (
    id BIGSERIAL PRIMARY KEY,
    room_id VARCHAR(255) NOT NULL,
    event_type VARCHAR(255) NOT NULL,
    user_id VARCHAR(255) NOT NULL,
    content JSONB NOT NULL DEFAULT '{}',
    stream_id BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    CONSTRAINT uq_room_ephemeral_room_event_user UNIQUE (room_id, event_type, user_id)
);

CREATE TABLE IF NOT EXISTS lazy_loaded_members (
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    member_user_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    -- 上游 #20289 同族修复（B1）：记录「承载该成员的那次 `/sync` 响应的 `next_batch` 位置」。
    -- 客户端只有**处理过**该响应之后才会带着 ≥ 该位置的 token 回来，所以位置晚于本次请求
    -- `since` 的条目属于「客户端没收到」，加载时必须忽略（下次重发）。
    -- **可空**：`NULL` = 未记录（本列引入前的存量行）⇒ 一律按「可能未送达」处理、不参与
    -- 抑制；存量行会在下次重发该成员时被 `DO UPDATE` 覆盖为真实位置，因此自愈。
    -- 不用 `DEFAULT 0` 是因为真实位置**可以是 0**（空房/静默房的 `next_batch`），
    -- 两者必须能区分。
    last_sent_position BIGINT,
    CONSTRAINT pk_lazy_loaded_members PRIMARY KEY (user_id, device_id, room_id, member_user_id)
);

-- ⚠️ 上面这条 `CREATE TABLE IF NOT EXISTS` 对**已存在**该表的库（本机 public、老库）不生效，
-- 必须显式补列（幂等）。可空列 ⇒ 存量行零迁移成本，且 PG 不需要重写表。
ALTER TABLE lazy_loaded_members ADD COLUMN IF NOT EXISTS last_sent_position BIGINT;

CREATE TABLE IF NOT EXISTS presence (
    user_id TEXT NOT NULL,
    status_msg TEXT,
    presence TEXT NOT NULL DEFAULT 'offline',
    last_active_ts BIGINT NOT NULL DEFAULT 0,
    status_from TEXT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT pk_presence PRIMARY KEY (user_id),
    CONSTRAINT fk_presence_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS presence_subscriptions (
    subscriber_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_presence_subscriptions PRIMARY KEY (subscriber_id, target_id),
    CONSTRAINT fk_presence_subscriptions_subscriber FOREIGN KEY (subscriber_id) REFERENCES users(user_id) ON DELETE CASCADE,
    CONSTRAINT fk_presence_subscriptions_target FOREIGN KEY (target_id) REFERENCES users(user_id) ON DELETE CASCADE
);


CREATE TABLE IF NOT EXISTS event_receipts (
    id BIGSERIAL,
    event_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    receipt_type TEXT NOT NULL,
    ts BIGINT NOT NULL,
    data JSONB DEFAULT '{}',
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT pk_event_receipts PRIMARY KEY (id),
    CONSTRAINT uq_event_receipts_event_room_user_type UNIQUE (event_id, room_id, user_id, receipt_type),
    CONSTRAINT fk_event_receipts_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
    CONSTRAINT fk_event_receipts_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

-- 回执的**流日志**（对应上游 Synapse 的 `receipts_linearized`）。
-- `event_receipts` 只保存每个 (event, room, user, receipt_type) 的**当前**状态：
-- 更新会重写同一行、`id` **不会**前移，因此它不能当位置游标用（按 `id` 订阅
-- 必然漏掉"同一行被更新"的那些变更）。应用服务（MSC2409）是按位置游标喂数据的，
-- 所以每次回执写入都在同一事务内往这里追加一行。
CREATE TABLE IF NOT EXISTS event_receipts_stream (
    stream_id BIGSERIAL,
    room_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    receipt_type TEXT NOT NULL,
    ts BIGINT NOT NULL,
    data JSONB NOT NULL DEFAULT '{}',
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_event_receipts_stream PRIMARY KEY (stream_id),
    CONSTRAINT fk_event_receipts_stream_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
    CONSTRAINT fk_event_receipts_stream_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

-- 2-R1：存量库补 room/user 外键。`CREATE TABLE IF NOT EXISTS` 对已存在的表不会追加
-- 约束，因此这里以 NOT VALID 幂等补加，避免长表全量校验阻塞启动；历史孤儿由
-- `scripts/migration/cleanup_receipt_notifications_orphans.sql` 清理后再 VALIDATE。
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_event_receipts_room') THEN
        ALTER TABLE event_receipts
            ADD CONSTRAINT fk_event_receipts_room
            FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE NOT VALID;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_event_receipts_user') THEN
        ALTER TABLE event_receipts
            ADD CONSTRAINT fk_event_receipts_user
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_event_receipts_stream_room') THEN
        ALTER TABLE event_receipts_stream
            ADD CONSTRAINT fk_event_receipts_stream_room
            FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE NOT VALID;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_event_receipts_stream_user') THEN
        ALTER TABLE event_receipts_stream
            ADD CONSTRAINT fk_event_receipts_stream_user
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_notifications_room') THEN
        ALTER TABLE notifications
            ADD CONSTRAINT fk_notifications_room
            FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE NOT VALID;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_notifications_user') THEN
        ALTER TABLE notifications
            ADD CONSTRAINT fk_notifications_user
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID;
    END IF;
END $$;

CREATE TABLE IF NOT EXISTS read_markers (
    id BIGSERIAL,
    room_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    marker_type TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    origin_server_ts BIGINT,
    CONSTRAINT pk_read_markers PRIMARY KEY (id),
    CONSTRAINT uq_read_markers_room_user_type UNIQUE (room_id, user_id, marker_type)
);

CREATE TABLE IF NOT EXISTS friends (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    friend_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_friends PRIMARY KEY (id),
    CONSTRAINT uq_friends_user_friend UNIQUE (user_id, friend_id),
    CONSTRAINT fk_friends_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE,
    CONSTRAINT fk_friends_friend FOREIGN KEY (friend_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS friend_requests (
    id BIGSERIAL,
    sender_id TEXT NOT NULL,
    receiver_id TEXT NOT NULL,
    message TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_friend_requests PRIMARY KEY (id),
    CONSTRAINT uq_friend_requests_sender_receiver UNIQUE (sender_id, receiver_id),
    CONSTRAINT fk_friend_requests_sender FOREIGN KEY (sender_id) REFERENCES users(user_id) ON DELETE CASCADE,
    CONSTRAINT fk_friend_requests_receiver FOREIGN KEY (receiver_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS friend_categories (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    name TEXT NOT NULL,
    color TEXT NOT NULL DEFAULT '#000000',
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_friend_categories PRIMARY KEY (id),
    CONSTRAINT fk_friend_categories_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS blocked_users (
    id BIGSERIAL,
    user_id TEXT NOT NULL,
    blocked_id TEXT NOT NULL,
    reason TEXT,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_blocked_users PRIMARY KEY (id),
    CONSTRAINT uq_blocked_users_user_blocked UNIQUE (user_id, blocked_id),
    CONSTRAINT fk_blocked_users_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE,
    CONSTRAINT fk_blocked_users_blocked FOREIGN KEY (blocked_id) REFERENCES users(user_id) ON DELETE CASCADE
);


CREATE TABLE IF NOT EXISTS server_retention_policy (
    id BIGSERIAL,
    max_lifetime BIGINT,
    min_lifetime BIGINT NOT NULL DEFAULT 0,
    is_expire_on_clients BOOLEAN NOT NULL DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    CONSTRAINT pk_server_retention_policy PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS schema_migrations (
    id BIGSERIAL,
    version TEXT NOT NULL,
    name TEXT,
    checksum TEXT,
    applied_ts BIGINT,
    execution_time_ms BIGINT,
    is_success BOOLEAN NOT NULL DEFAULT TRUE,
    description TEXT,
    -- ⚠️ 必须与 `docker/db_migrate.sh` / `docker/deploy/scripts/init-db.sql` /
    -- `synapse-services/src/database_initializer/mod.rs` 的表达式一致：**先乘再取整**。
    -- 原写法 `EXTRACT(EPOCH FROM NOW())::BIGINT * 1000` 先把秒截成整数再乘 1000
    -- ⇒ 毫秒恒为 `000`（实测 `…011000` vs `…011206`），丢精度；而这四处里
    -- **引导路径总是先建表**（迁移器要先有账本表才能记录迁移），所以基线这句
    -- 在实践上从不生效 —— 正因如此，这种不一致才长期没被发现。
    executed_at BIGINT DEFAULT ((EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT),
    CONSTRAINT pk_schema_migrations PRIMARY KEY (id),
    CONSTRAINT uq_schema_migrations_version UNIQUE (version)
);

CREATE TABLE IF NOT EXISTS db_metadata (
    id BIGSERIAL PRIMARY KEY,
    key TEXT NOT NULL UNIQUE,
    value TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL
);


CREATE TABLE IF NOT EXISTS delayed_events (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    event_id TEXT NOT NULL UNIQUE,
    event_type TEXT NOT NULL,
    state_key TEXT,
    content JSONB NOT NULL DEFAULT '{}',
    delay_ms BIGINT NOT NULL,
    scheduled_ts BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    retry_count INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    -- MSC4354 sticky duration requested at scheduling time, applied to the event's
    -- `unsigned` when the dispatcher finally sends it (upstream PR #19354 stores it
    -- the same way: ``sticky_duration_ms`` on ``delayed_events``).
    sticky_duration_ms BIGINT
);

-- Accounts whose joined-room parting is still owed after deactivation.
-- Same table as upstream Synapse's `user_pending_deactivations`: deactivation
-- writes a row and returns, and the background parting loop drains it. That
-- keeps a huge account (thousands of rooms) from blocking the deactivation
-- request, and lets a restart resume the unfinished work.
CREATE TABLE IF NOT EXISTS user_pending_deactivations (
    user_id TEXT NOT NULL PRIMARY KEY,
    created_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS rendezvous_session (
    id BIGSERIAL,
    session_id TEXT NOT NULL,
    user_id TEXT,
    device_id TEXT,
    intent TEXT,
    transport TEXT,
    transport_data JSONB,
    key TEXT,
    content JSONB NOT NULL DEFAULT '{}',
    status TEXT DEFAULT 'pending',
    expires_at BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT pk_rendezvous_session PRIMARY KEY (id),
    CONSTRAINT uq_rendezvous_session_id UNIQUE (session_id)
);

CREATE TABLE IF NOT EXISTS rendezvous_messages (
    id BIGSERIAL,
    session_id TEXT NOT NULL,
    direction TEXT NOT NULL,
    message_type TEXT NOT NULL,
    content JSONB NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_rendezvous_messages PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS qr_login_transactions (
    transaction_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT,
    status TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    expires_at BIGINT NOT NULL,
    CONSTRAINT fk_qr_login_transactions_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);


CREATE TABLE IF NOT EXISTS user_notification_settings (
    user_id TEXT PRIMARY KEY,
    is_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT fk_user_notification_settings_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS server_notices (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    event_id TEXT,
    content TEXT,
    sent_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT fk_server_notices_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS widgets (
    id BIGSERIAL PRIMARY KEY,
    widget_id TEXT NOT NULL UNIQUE,
    room_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    widget_type TEXT NOT NULL,
    url TEXT NOT NULL,
    name TEXT NOT NULL,
    data JSONB NOT NULL DEFAULT '{}',
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    CONSTRAINT fk_widgets_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
    CONSTRAINT fk_widgets_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS widget_permissions (
    id BIGSERIAL PRIMARY KEY,
    widget_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    permissions JSONB NOT NULL DEFAULT '[]',
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT uq_widget_permissions_widget_user UNIQUE (widget_id, user_id),
    CONSTRAINT fk_widget_permissions_widget FOREIGN KEY (widget_id) REFERENCES widgets(widget_id) ON DELETE CASCADE,
    CONSTRAINT fk_widget_permissions_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS widget_sessions (
    id BIGSERIAL PRIMARY KEY,
    session_id TEXT NOT NULL UNIQUE,
    widget_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT,
    created_ts BIGINT NOT NULL,
    last_active_ts BIGINT,
    expires_at BIGINT,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    CONSTRAINT fk_widget_sessions_widget FOREIGN KEY (widget_id) REFERENCES widgets(widget_id) ON DELETE CASCADE,
    CONSTRAINT fk_widget_sessions_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS server_notifications (
    id BIGSERIAL PRIMARY KEY,
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    notification_type TEXT NOT NULL DEFAULT 'info',
    priority INTEGER NOT NULL DEFAULT 0,
    target_audience TEXT NOT NULL DEFAULT 'all',
    target_user_ids JSONB NOT NULL DEFAULT '[]',
    starts_at BIGINT,
    expires_at BIGINT,
    is_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    is_dismissable BOOLEAN NOT NULL DEFAULT TRUE,
    action_url TEXT,
    action_text TEXT,
    created_by TEXT,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT
);

CREATE TABLE IF NOT EXISTS user_notification_status (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL,
    notification_id BIGINT NOT NULL,
    is_read BOOLEAN NOT NULL DEFAULT FALSE,
    is_dismissed BOOLEAN NOT NULL DEFAULT FALSE,
    read_ts BIGINT,
    dismissed_ts BIGINT,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT uq_user_notification_status_user_notification UNIQUE (user_id, notification_id),
    CONSTRAINT fk_user_notification_status_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE,
    CONSTRAINT fk_user_notification_status_notification FOREIGN KEY (notification_id) REFERENCES server_notifications(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS notification_templates (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    title_template TEXT NOT NULL,
    content_template TEXT NOT NULL,
    notification_type TEXT NOT NULL DEFAULT 'info',
    variables JSONB NOT NULL DEFAULT '[]',
    is_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT
);

CREATE TABLE IF NOT EXISTS scheduled_notifications (
    id BIGSERIAL PRIMARY KEY,
    notification_id BIGINT NOT NULL,
    scheduled_for BIGINT NOT NULL,
    is_sent BOOLEAN NOT NULL DEFAULT FALSE,
    sent_ts BIGINT,
    created_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    CONSTRAINT fk_scheduled_notifications_notification FOREIGN KEY (notification_id) REFERENCES server_notifications(id) ON DELETE CASCADE
);

-- OpenClaw / AI Integration Tables


-- Beacon / Call / MatrixRTC Tables
CREATE TABLE IF NOT EXISTS beacon_info (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    event_id TEXT NOT NULL UNIQUE,
    state_key TEXT NOT NULL,
    sender TEXT NOT NULL,
    description TEXT,
    timeout BIGINT NOT NULL,
    is_live BOOLEAN NOT NULL DEFAULT TRUE,
    asset_type TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    expires_at BIGINT
);

CREATE TABLE IF NOT EXISTS beacon_locations (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    beacon_info_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    uri TEXT NOT NULL,
    description TEXT,
    timestamp BIGINT NOT NULL,
    accuracy BIGINT,
    created_ts BIGINT NOT NULL,
    CONSTRAINT fk_beacon_locations_info FOREIGN KEY (beacon_info_id) REFERENCES beacon_info(event_id) ON DELETE CASCADE
);

-- STO-21：存量库补外键（同 STO-16 的 NOT VALID 策略），并为按 beacon 查询/级联
-- 删除补索引。孤儿行由 `scripts/migration/cleanup_beacon_orphans.sql` 清理后 VALIDATE。
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_beacon_locations_info') THEN
        ALTER TABLE beacon_locations
            ADD CONSTRAINT fk_beacon_locations_info
            FOREIGN KEY (beacon_info_id) REFERENCES beacon_info(event_id) ON DELETE CASCADE NOT VALID;
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_beacon_locations_info ON beacon_locations(beacon_info_id);

CREATE TABLE IF NOT EXISTS call_sessions (
    id BIGSERIAL PRIMARY KEY,
    call_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    caller_id TEXT NOT NULL,
    callee_id TEXT,
    state TEXT NOT NULL,
    offer_sdp TEXT,
    answer_sdp TEXT,
    lifetime BIGINT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    ended_ts BIGINT
);

CREATE TABLE IF NOT EXISTS call_candidates (
    id BIGSERIAL PRIMARY KEY,
    call_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    sender_id TEXT NOT NULL,
    candidate JSONB NOT NULL,
    created_ts BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS matrixrtc_sessions (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    application TEXT NOT NULL,
    call_id TEXT,
    creator TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    config JSONB NOT NULL
);

CREATE TABLE IF NOT EXISTS matrixrtc_memberships (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    membership_id TEXT NOT NULL,
    application TEXT NOT NULL,
    call_id TEXT,
    created_ts BIGINT NOT NULL,
    updated_ts BIGINT NOT NULL,
    expires_at BIGINT,
    foci_active TEXT,
    foci_preferred JSONB,
    application_data JSONB,
    is_active BOOLEAN NOT NULL DEFAULT TRUE
);

CREATE TABLE IF NOT EXISTS matrixrtc_encryption_keys (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    key_index INTEGER NOT NULL,
    key TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    sender_user_id TEXT NOT NULL,
    sender_device_id TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_matrixrtc_sessions_room_session ON matrixrtc_sessions(room_id, session_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_matrixrtc_memberships_room_session_user_device ON matrixrtc_memberships(room_id, session_id, user_id, device_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_matrixrtc_encryption_keys_room_session_idx ON matrixrtc_encryption_keys(room_id, session_id, key_index);

-- ============================================================================
-- Indexes (Consolidated)
-- ============================================================================

-- Users
CREATE INDEX IF NOT EXISTS idx_users_email ON users(email);
CREATE INDEX IF NOT EXISTS idx_users_is_admin ON users(is_admin);
CREATE INDEX IF NOT EXISTS idx_users_created_ts ON users(created_ts DESC);
CREATE INDEX IF NOT EXISTS idx_users_locked ON users(locked_until) WHERE locked_until IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_users_lower_username ON users(LOWER(username));
CREATE INDEX IF NOT EXISTS idx_users_lower_displayname ON users(LOWER(COALESCE(displayname, '')));
CREATE INDEX IF NOT EXISTS idx_users_lower_email ON users(LOWER(COALESCE(email, '')));
CREATE INDEX IF NOT EXISTS idx_users_username_trgm ON users USING GIN (username gin_trgm_ops);
CREATE INDEX IF NOT EXISTS idx_users_displayname_trgm ON users USING GIN (displayname gin_trgm_ops);
CREATE INDEX IF NOT EXISTS idx_users_user_id_trgm ON users USING GIN (user_id gin_trgm_ops);
CREATE INDEX IF NOT EXISTS idx_users_email_trgm ON users USING GIN (email gin_trgm_ops);

-- User threepids
CREATE INDEX IF NOT EXISTS idx_user_threepids_user ON user_threepids(user_id);

-- Devices
CREATE INDEX IF NOT EXISTS idx_devices_user_id ON devices(user_id);
CREATE INDEX IF NOT EXISTS idx_devices_last_seen ON devices(last_seen_ts DESC);
-- D20：主键改为 `(user_id, device_id)` 后，不再有以 `device_id` 打头的索引；
-- 但按 device_id 单独反查的路径仍在（如房间兼容接口的 `get_devices_by_id`、
-- 批量校验的 `device_exists`），补一个单列索引避免整表扫描。
CREATE INDEX IF NOT EXISTS idx_devices_device_id ON devices(device_id);

-- Access tokens
CREATE INDEX IF NOT EXISTS idx_access_tokens_user_id ON access_tokens(user_id);
CREATE INDEX IF NOT EXISTS idx_access_tokens_valid ON access_tokens(is_revoked) WHERE is_revoked = FALSE;
CREATE INDEX IF NOT EXISTS idx_access_tokens_user_revoked ON access_tokens(user_id, is_revoked) WHERE is_revoked = FALSE;
CREATE INDEX IF NOT EXISTS idx_access_tokens_device_id ON access_tokens(device_id) WHERE device_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_access_tokens_expires ON access_tokens(expires_at) WHERE is_revoked = FALSE;

-- Refresh tokens
CREATE INDEX IF NOT EXISTS idx_refresh_tokens_user_id ON refresh_tokens(user_id);
CREATE INDEX IF NOT EXISTS idx_refresh_tokens_revoked ON refresh_tokens(is_revoked) WHERE is_revoked = FALSE;
CREATE INDEX IF NOT EXISTS idx_refresh_tokens_device_id ON refresh_tokens(device_id) WHERE device_id IS NOT NULL;

-- Token blacklist
CREATE INDEX IF NOT EXISTS idx_token_blacklist_user_id ON token_blacklist(user_id) WHERE user_id IS NOT NULL;

-- Rooms
CREATE INDEX IF NOT EXISTS idx_rooms_creator ON rooms(creator) WHERE creator IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_rooms_is_public ON rooms(is_public) WHERE is_public = TRUE;
CREATE INDEX IF NOT EXISTS idx_rooms_last_activity ON rooms(last_activity_ts DESC) WHERE last_activity_ts IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_rooms_name_trgm ON rooms USING GIN (name gin_trgm_ops);
CREATE INDEX IF NOT EXISTS idx_rooms_canonical_alias_trgm ON rooms USING GIN (canonical_alias gin_trgm_ops);
-- PERF-03：`/publicRooms` 与用户房间搜索都对 `topic` 做 ILIKE；缺这条索引则整表扫描。
CREATE INDEX IF NOT EXISTS idx_rooms_topic_trgm ON rooms USING GIN (topic gin_trgm_ops);

-- Room memberships
CREATE INDEX IF NOT EXISTS idx_room_memberships_room ON room_memberships(room_id);
CREATE INDEX IF NOT EXISTS idx_room_memberships_user ON room_memberships(user_id);
CREATE INDEX IF NOT EXISTS idx_room_memberships_membership ON room_memberships(membership);
CREATE INDEX IF NOT EXISTS idx_room_memberships_user_membership ON room_memberships(user_id, membership);
CREATE INDEX IF NOT EXISTS idx_room_memberships_joined ON room_memberships(user_id, room_id) WHERE membership = 'join';
CREATE INDEX IF NOT EXISTS idx_room_memberships_user_status ON room_memberships(user_id, membership, joined_ts DESC);
CREATE INDEX IF NOT EXISTS idx_room_memberships_room_status ON room_memberships(room_id, membership);
CREATE INDEX IF NOT EXISTS idx_memberships_user_room ON room_memberships(user_id, room_id);
-- PRF-03: `/sync` 同步房间枚举（`get_sync_rooms_page`）按 `updated_ts DESC, room_id ASC`
-- 游标分页取每用户前 N 个房间；缺这条索引时每次同步要跨 `room_memberships` 的 16 个
-- HASH(room_id) 分区全扫并排序。索引顺序与查询的 ORDER BY 完全一致，使分页退化为
-- 范围扫描 + LIMIT。
CREATE INDEX IF NOT EXISTS idx_room_memberships_user_updated ON room_memberships(user_id, updated_ts DESC, room_id);

-- Events
CREATE INDEX IF NOT EXISTS idx_events_sender ON events(sender);
CREATE INDEX IF NOT EXISTS idx_events_type ON events(event_type);
CREATE INDEX IF NOT EXISTS idx_events_origin_server_ts ON events(origin_server_ts DESC);
-- PERF-02: composite index for `get_daily_message_count`
-- (`synapse-storage/src/event/basic.rs`), which filters on `event_type` equality
-- plus an `origin_server_ts` range. The single-column `idx_events_type` forces a
-- heap fetch + filter for the timestamp predicate; this covers both predicates.
CREATE INDEX IF NOT EXISTS idx_events_type_origin_ts ON events(event_type, origin_server_ts DESC);
CREATE INDEX IF NOT EXISTS idx_events_not_redacted ON events(room_id, origin_server_ts DESC) WHERE is_redacted = FALSE;
CREATE INDEX IF NOT EXISTS idx_events_room_time ON events(room_id, origin_server_ts DESC);
-- PRF-04：未读/高亮计数（`synapse-storage/src/event/unread.rs`）是"本房间 + 读水位线之后 +
-- 非状态事件 + 未软删"的范围聚合。`idx_events_room_time` 虽含 (room_id, origin_server_ts)，
-- 但缺 `soft_failed`/`state_key` 谓词，仍需逐行回表过滤；这条部分索引把扫描面收敛到
-- 真正参与计数的行（状态事件与软删事件不进索引）。
CREATE INDEX IF NOT EXISTS idx_events_room_unread
    ON events(room_id, origin_server_ts)
    WHERE soft_failed = FALSE AND state_key IS NULL;
-- Keyset (cursor) deep-page index for `get_room_events_paginated_cursor`
-- (`synapse-storage/src/event/pagination.rs`): room equality plus the exact
-- `(origin_server_ts, stream_ordering)` order the row-value cursor predicate
-- needs, so the planner can walk the index instead of Bitmap+Sort.
-- Measured 2026-09-19 with the DB-backed gate (`scripts/ci/pagination_perf_gate.sh`):
-- the pre-fix OR-form predicate scanned 2 999 rows into a top-N heapsort
-- (`index_scan=0`, gain 1.44x); with this index and the row-value predicate the
-- plan is `Index Scan` + incremental sort over ~101 rows (0.7 ms).
CREATE INDEX IF NOT EXISTS idx_events_room_ts_stream ON events(room_id, origin_server_ts DESC, stream_ordering DESC);
CREATE INDEX IF NOT EXISTS idx_events_sender_type ON events(sender, event_type);
CREATE INDEX IF NOT EXISTS idx_events_content_gin ON events USING GIN (content jsonb_path_ops);
-- PERF-04：消息搜索用 `content::text ILIKE '%term%'`（含 m.room.name/topic），
-- `jsonb_path_ops` 只服务 `@>`，匹配子串必须走 trgm 表达式索引。
CREATE INDEX IF NOT EXISTS idx_events_content_trgm ON events USING GIN ((content::text) gin_trgm_ops);
CREATE INDEX IF NOT EXISTS idx_events_type_state ON events(room_id, event_type, state_key) WHERE event_type LIKE 'm.room.%';
CREATE INDEX IF NOT EXISTS idx_events_sender_time ON events(sender, origin_server_ts DESC);
CREATE INDEX IF NOT EXISTS idx_events_stream_ordering ON events(stream_ordering);
CREATE INDEX IF NOT EXISTS idx_events_room_stream_ordering ON events(room_id, stream_ordering DESC);
CREATE INDEX IF NOT EXISTS idx_events_room_stream_ordering_not_redacted ON events(room_id, stream_ordering DESC) WHERE is_redacted = FALSE;
-- SEC-06 / MSC3916：按 mxc 媒体 id 反查「媒体是否被房间引用」
-- （`synapse-storage/src/media/room_access.rs` 的 `MediaRoomAccessStorage::lookup`）。
-- 表达式必须与查询中逐字一致（同样的 `SUBSTRING(... FROM 7)` + `SPLIT_PART(..., '/', 2)`），
-- 否则规划器用不上这条索引；部分谓词把范围收敛到会携带 `content.url` 的消息 / 贴纸事件。
CREATE INDEX IF NOT EXISTS idx_events_media_id
    ON events (SPLIT_PART(SUBSTRING(content->>'url' FROM 7), '/', 2))
    WHERE event_type IN ('m.room.message', 'm.sticker');
-- BE-12（2026-11-06）：覆盖索引曾把 `content` 放进 INCLUDE，于是它成了写入的硬前提 ——
-- PostgreSQL btree v4 单个索引元组上限 2704 字节（压缩后），好友数到 34
-- （`m.friends.list` 整份快照）或不可压缩正文 ≳2.6KB 时 INSERT 直接报
--   index row size ... exceeds btree version 4 maximum 2704（SQLSTATE 54000），
-- 整条事件写不进去。INCLUDE 只省一次回表，不该让写不进去 ⇒ 去掉 `content`：
-- Sync 仍用索引键定位事件，content 回表读取。旧库的旧定义在基线重放时重建一次。
DO $$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM pg_index i
        JOIN pg_class c ON c.oid = i.indexrelid
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'idx_events_sync_covering'
          AND n.nspname = current_schema()
          AND pg_get_indexdef(i.indexrelid) LIKE '%INCLUDE%content%'
    ) THEN
        EXECUTE format('DROP INDEX %I.%I', current_schema(), 'idx_events_sync_covering');
    END IF;
END $$;
-- 并发建索引失败会留下 indisvalid=FALSE 的残骸，`IF NOT EXISTS` 之后会永久跳过它，
-- 因此重放前先清掉（删无效索引是纯元数据操作，可放在 DO 块内）。
DO $$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM pg_index i
        JOIN pg_class c ON c.oid = i.indexrelid
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'idx_events_sync_covering'
          AND n.nspname = current_schema()
          AND NOT i.indisvalid
    ) THEN
        EXECUTE format('DROP INDEX %I.%I', current_schema(), 'idx_events_sync_covering');
    END IF;
END $$;
-- STO-34b 阶段 2：events 已是分区表，而 PostgreSQL 不支持在分区表上
-- `CREATE INDEX CONCURRENTLY`（ERROR: cannot create index on partitioned table
-- concurrently）。因此改为普通 `CREATE INDEX`：新库是空表，代价可忽略；
-- 存量库必须先跑 `scripts/migration/partition_events.sql`（脚本内部在新表上
-- 同步建好全部索引），之后重放基线走 `IF NOT EXISTS` 空转，不会持 SHARE 锁。
CREATE INDEX IF NOT EXISTS idx_events_sync_covering ON events(room_id, stream_ordering DESC) INCLUDE (event_id, sender, event_type, origin_server_ts);
CREATE INDEX IF NOT EXISTS idx_events_friend_room ON events(sender, room_id, origin_server_ts DESC) WHERE event_type = 'm.room.create' AND content->>'type' = 'm.friends';
-- 好友列表改成按 shard 维度索引（W5 分片写路径修复后，好友不再只落 legacy `""`）：
-- 旧定义只覆盖 `state_key=''` 且缺 state_key 维度，28 个 shard 的等值查询无索引可用。
DO $$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM pg_index i
        JOIN pg_class c ON c.oid = i.indexrelid
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'idx_events_friend_list'
          AND n.nspname = current_schema()
          -- 旧定义的谓词是 `state_key = ''`，state_key 不是索引键列（只在 WHERE 里）；
          -- 不能靠子串匹配判断（新旧定义都含 "state_key"），必须看真正的键列。
          AND NOT ('state_key' = ANY (
              ARRAY(
                  SELECT a.attname
                  FROM unnest(i.indkey::smallint[]) WITH ORDINALITY AS k(attnum, ord)
                  JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                  WHERE k.ord <= i.indnkeyatts
              )
          ))
    ) THEN
        EXECUTE format('DROP INDEX %I.%I', current_schema(), 'idx_events_friend_list');
    END IF;
END $$;
-- 并发建索引失败会留下 indisvalid=FALSE 的残骸，`IF NOT EXISTS` 之后会永久跳过它。
DO $$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM pg_index i
        JOIN pg_class c ON c.oid = i.indexrelid
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'idx_events_friend_list'
          AND n.nspname = current_schema()
          AND NOT i.indisvalid
    ) THEN
        EXECUTE format('DROP INDEX %I.%I', current_schema(), 'idx_events_friend_list');
    END IF;
END $$;
-- 同 idx_events_sync_covering：分区表不支持 CONCURRENTLY，新库为空表，直接用普通建索引。
CREATE INDEX IF NOT EXISTS idx_events_friend_list ON events(room_id, state_key, origin_server_ts DESC) WHERE event_type = 'm.friends.list';
CREATE INDEX IF NOT EXISTS idx_events_redacts ON events(redacts) WHERE redacts IS NOT NULL;

-- Event relations
CREATE UNIQUE INDEX IF NOT EXISTS idx_event_relations_unique ON event_relations(event_id, relation_type, sender);
CREATE INDEX IF NOT EXISTS idx_event_relations_room_event ON event_relations(room_id, relates_to_event_id, relation_type);
CREATE INDEX IF NOT EXISTS idx_event_relations_sender ON event_relations(sender, relation_type);
CREATE INDEX IF NOT EXISTS idx_event_relations_origin_ts ON event_relations(room_id, origin_server_ts DESC);
-- Relations pagination index: supports keyset (ts, event_id) cursor, eliminates Sort node for large event batches
CREATE INDEX IF NOT EXISTS idx_event_relations_room_rel_ts_evt
    ON event_relations (room_id, relates_to_event_id, origin_server_ts DESC, event_id DESC);

-- Room summaries
CREATE INDEX IF NOT EXISTS idx_room_summaries_last_event_ts ON room_summaries(last_event_ts DESC);
CREATE INDEX IF NOT EXISTS idx_room_summaries_space ON room_summaries(is_space) WHERE is_space = TRUE;

-- Room summary members
CREATE INDEX IF NOT EXISTS idx_room_summary_members_user_membership_room ON room_summary_members(user_id, membership, room_id);
CREATE INDEX IF NOT EXISTS idx_room_summary_members_room_membership_hero_active ON room_summary_members(room_id, membership, is_hero DESC, last_active_ts DESC);
CREATE INDEX IF NOT EXISTS idx_room_summary_members_room_hero_user ON room_summary_members(room_id, is_hero DESC, user_id);

-- Room summary state
CREATE INDEX IF NOT EXISTS idx_room_summary_state_room ON room_summary_state(room_id);

-- Room summary update queue
CREATE INDEX IF NOT EXISTS idx_room_summary_update_queue_status_priority_created ON room_summary_update_queue(status, priority DESC, created_ts ASC);

-- Room directory
CREATE INDEX IF NOT EXISTS idx_room_directory_public ON room_directory(is_public) WHERE is_public = TRUE;

-- Room aliases
CREATE INDEX IF NOT EXISTS idx_room_aliases_room_id ON room_aliases(room_id);

-- Room invites
CREATE INDEX IF NOT EXISTS idx_room_invites_room ON room_invites(room_id);
CREATE UNIQUE INDEX IF NOT EXISTS uq_room_invites_invite_code ON room_invites(invite_code) WHERE invite_code IS NOT NULL;

-- Room invite blocklist/allowlist
CREATE INDEX IF NOT EXISTS idx_room_invite_blocklist_room ON room_invite_blocklist(room_id);
CREATE INDEX IF NOT EXISTS idx_room_invite_blocklist_user ON room_invite_blocklist(user_id);
CREATE INDEX IF NOT EXISTS idx_room_invite_allowlist_room ON room_invite_allowlist(room_id);
CREATE INDEX IF NOT EXISTS idx_room_invite_allowlist_user ON room_invite_allowlist(user_id);

-- Room tags
CREATE INDEX IF NOT EXISTS idx_room_tags_user ON room_tags(user_id);
CREATE INDEX IF NOT EXISTS idx_room_tags_user_room ON room_tags(user_id, room_id);

-- Room sticky events
CREATE INDEX IF NOT EXISTS idx_room_sticky_events_user_sticky ON room_sticky_events(user_id, is_sticky, room_id);

-- Room parents

-- Room retention policies
CREATE INDEX IF NOT EXISTS idx_room_retention_policies_server_default ON room_retention_policies(is_server_default) WHERE is_server_default = TRUE;

-- One-time invites
CREATE INDEX IF NOT EXISTS idx_one_time_invites_creator ON one_time_invites(creator);
CREATE INDEX IF NOT EXISTS idx_one_time_invites_unclaimed_expiry ON one_time_invites(expires_at) WHERE claimed_by IS NULL;

-- Room stats current

-- Device keys
CREATE INDEX IF NOT EXISTS idx_device_keys_user_device ON device_keys(user_id, device_id);
CREATE INDEX IF NOT EXISTS idx_device_keys_fallback ON device_keys(user_id, device_id) WHERE is_fallback = TRUE AND fallback_used = FALSE;

-- Cross signing keys
CREATE INDEX IF NOT EXISTS idx_cross_signing_keys_user ON cross_signing_keys(user_id);

-- Key signatures
CREATE INDEX IF NOT EXISTS idx_key_signatures_target ON key_signatures(target_user_id, target_key_id);

-- Key rotation log
CREATE INDEX IF NOT EXISTS idx_key_rotation_log_user_rotated ON key_rotation_log(user_id, rotated_at DESC);

-- Megolm sessions
CREATE INDEX IF NOT EXISTS idx_megolm_sessions_room ON megolm_sessions(room_id);

-- Event signatures
CREATE INDEX IF NOT EXISTS idx_event_signatures_event ON event_signatures(event_id);

-- Key backups
CREATE INDEX IF NOT EXISTS idx_key_backups_user ON key_backups(user_id);

-- Backup keys
CREATE INDEX IF NOT EXISTS idx_backup_keys_backup ON backup_keys(backup_id);
CREATE INDEX IF NOT EXISTS idx_backup_keys_room ON backup_keys(room_id);

-- Olm accounts
CREATE INDEX IF NOT EXISTS idx_olm_accounts_user ON olm_accounts(user_id);
CREATE INDEX IF NOT EXISTS idx_olm_accounts_device ON olm_accounts(device_id);

-- Olm sessions
CREATE INDEX IF NOT EXISTS idx_olm_sessions_user_device ON olm_sessions(user_id, device_id);
CREATE INDEX IF NOT EXISTS idx_olm_sessions_sender_key ON olm_sessions(sender_key);
CREATE INDEX IF NOT EXISTS idx_olm_sessions_expires ON olm_sessions(expires_at) WHERE expires_at IS NOT NULL;

-- E2EE key requests
CREATE INDEX IF NOT EXISTS idx_e2ee_key_requests_user ON e2ee_key_requests(user_id);
CREATE INDEX IF NOT EXISTS idx_e2ee_key_requests_session ON e2ee_key_requests(session_id);
CREATE INDEX IF NOT EXISTS idx_e2ee_key_requests_pending ON e2ee_key_requests(is_fulfilled) WHERE is_fulfilled = FALSE;

-- One time keys
CREATE INDEX IF NOT EXISTS idx_one_time_keys_user_device ON one_time_keys(user_id, device_id);
CREATE INDEX IF NOT EXISTS idx_one_time_keys_used ON one_time_keys(is_used) WHERE is_used = FALSE;

-- Dehydrated devices
CREATE INDEX IF NOT EXISTS idx_dehydrated_devices_user ON dehydrated_devices(user_id);
CREATE INDEX IF NOT EXISTS idx_dehydrated_devices_expires ON dehydrated_devices(expires_at) WHERE expires_at IS NOT NULL;

-- E2EE audit log
CREATE INDEX IF NOT EXISTS idx_e2ee_audit_log_user ON e2ee_audit_log(user_id);
CREATE INDEX IF NOT EXISTS idx_e2ee_audit_log_created ON e2ee_audit_log(created_ts DESC);
CREATE INDEX IF NOT EXISTS idx_e2ee_audit_log_user_created ON e2ee_audit_log(user_id, created_ts DESC);

-- E2EE secret storage keys
CREATE INDEX IF NOT EXISTS idx_e2ee_secret_storage_keys_user ON e2ee_secret_storage_keys(user_id);

-- E2EE stored secrets
CREATE UNIQUE INDEX IF NOT EXISTS idx_e2ee_stored_secrets_user_name ON e2ee_stored_secrets(user_id, secret_name);
CREATE INDEX IF NOT EXISTS idx_e2ee_stored_secrets_key ON e2ee_stored_secrets(key_key_id);

-- Media
CREATE INDEX IF NOT EXISTS idx_media_uploader ON media_metadata(uploader_user_id);
CREATE INDEX IF NOT EXISTS idx_media_server ON media_metadata(server_name);
CREATE INDEX IF NOT EXISTS idx_media_metadata_content_hash ON media_metadata(content_hash);
CREATE INDEX IF NOT EXISTS idx_thumbnails_media ON thumbnails(media_id);
-- 业务唯一键：一个缩略图变体（media_id + 请求尺寸 + method + 是否动图）只应存在一行，
-- 供生成端 UPSERT 与删除端精确清理使用。尺寸存请求值（=缓存键=文件名），非截断后的输出尺寸。
CREATE UNIQUE INDEX IF NOT EXISTS uq_thumbnails_variant ON thumbnails(media_id, width, height, method, is_animated);
CREATE INDEX IF NOT EXISTS idx_user_media_quota_used ON user_media_quota(used_bytes DESC) WHERE used_bytes > 0;
CREATE INDEX IF NOT EXISTS idx_media_quota_config_enabled ON media_quota_config(is_enabled) WHERE is_enabled = TRUE;
CREATE INDEX IF NOT EXISTS idx_media_usage_log_user ON media_usage_log(user_id);
CREATE INDEX IF NOT EXISTS idx_media_usage_log_timestamp ON media_usage_log(timestamp);
CREATE INDEX IF NOT EXISTS idx_media_quota_alerts_user ON media_quota_alerts(user_id) WHERE is_read = FALSE;
CREATE INDEX IF NOT EXISTS idx_upload_progress_expires ON upload_progress(expires_at ASC);
CREATE INDEX IF NOT EXISTS idx_upload_progress_user_created_active ON upload_progress(user_id, created_ts DESC) WHERE status <> 'finalized';

-- Voice messages

-- Voice usage stats
CREATE INDEX IF NOT EXISTS idx_voice_usage_stats_user ON voice_usage_stats(user_id, created_ts DESC);
CREATE INDEX IF NOT EXISTS idx_voice_usage_stats_room ON voice_usage_stats(room_id, created_ts DESC);

-- CAS
CREATE INDEX IF NOT EXISTS idx_cas_tickets_user ON cas_tickets(user_id);

-- SAML
CREATE INDEX IF NOT EXISTS idx_saml_sessions_user ON saml_sessions(user_id);

-- Captcha
CREATE INDEX IF NOT EXISTS idx_captcha_target ON registration_captcha(target);
CREATE INDEX IF NOT EXISTS idx_captcha_status ON registration_captcha(status);
CREATE INDEX IF NOT EXISTS idx_captcha_send_target ON captcha_send_log(target);

-- Push devices
CREATE INDEX IF NOT EXISTS idx_push_device_user_enabled ON push_device(user_id) WHERE is_enabled = TRUE;

-- Push rules
CREATE INDEX IF NOT EXISTS idx_push_rules_user ON push_rules(user_id);

-- Pushers
CREATE INDEX IF NOT EXISTS idx_pushers_user ON pushers(user_id);
CREATE INDEX IF NOT EXISTS idx_pushers_enabled ON pushers(is_enabled) WHERE is_enabled = TRUE;

-- Push notification queue
CREATE INDEX IF NOT EXISTS idx_push_queue_user ON push_notification_queue(user_id);
CREATE INDEX IF NOT EXISTS idx_push_queue_processed ON push_notification_queue(is_processed);

-- Push notification log
CREATE INDEX IF NOT EXISTS idx_push_log_user ON push_notification_log(user_id);
CREATE INDEX IF NOT EXISTS idx_push_log_status ON push_notification_log(status);

-- Push config (the primary key on `config_key` is the only index it needs)

-- Notifications
CREATE INDEX IF NOT EXISTS idx_notifications_user_id ON notifications(user_id);
CREATE INDEX IF NOT EXISTS idx_notifications_ts ON notifications(ts DESC);
CREATE INDEX IF NOT EXISTS idx_notifications_room ON notifications(room_id);
-- 2-R1: room-scoped cleanup on hard delete must not full-scan the receipt tables.
CREATE INDEX IF NOT EXISTS idx_event_receipts_room_id ON event_receipts(room_id);
CREATE INDEX IF NOT EXISTS idx_event_receipts_stream_room_id ON event_receipts_stream(room_id);
-- 2-R1: FK 父行（users）删除需要按 user_id 定位子行，否则退化为全表扫描。
CREATE INDEX IF NOT EXISTS idx_event_receipts_user_id ON event_receipts(user_id);
CREATE INDEX IF NOT EXISTS idx_event_receipts_stream_user_id ON event_receipts_stream(user_id);
-- PRF-10: `prune_old_event_receipts_stream` 的清理谓词是 `created_ts < $1`，
-- 无此索引时每轮清理都会全表扫描这张只增不减的流表。
CREATE INDEX IF NOT EXISTS idx_event_receipts_stream_created ON event_receipts_stream(created_ts);

-- D16/P2：未读通知按 (user_id, event_id) 幂等。
-- 写入端用 ON CONFLICT DO NOTHING 兜底，部分唯一索引负责并发/重试下的最终一致。
-- STO-33：基线只做 DDL，历史去重 DML 已移到
-- `scripts/migration/dedupe_notifications.sql` 按需手动执行。
CREATE UNIQUE INDEX IF NOT EXISTS uq_notifications_user_event_unread
    ON notifications(user_id, event_id)
    WHERE COALESCE(is_read, FALSE) = FALSE AND event_id IS NOT NULL;

-- Spaces
CREATE INDEX IF NOT EXISTS idx_space_children_space ON space_children(space_id);
CREATE INDEX IF NOT EXISTS idx_space_children_room ON space_children(room_id);
CREATE INDEX IF NOT EXISTS idx_spaces_creator ON spaces(creator);
CREATE INDEX IF NOT EXISTS idx_spaces_public ON spaces(is_public) WHERE is_public = TRUE;
CREATE INDEX IF NOT EXISTS idx_spaces_parent ON spaces(parent_space_id) WHERE parent_space_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_space_members_space ON space_members(space_id);
CREATE INDEX IF NOT EXISTS idx_space_members_user ON space_members(user_id);
CREATE INDEX IF NOT EXISTS idx_space_members_membership ON space_members(membership);
CREATE INDEX IF NOT EXISTS idx_space_statistics_member_count ON space_statistics(member_count DESC);
CREATE INDEX IF NOT EXISTS idx_space_events_space ON space_events(space_id);
CREATE INDEX IF NOT EXISTS idx_space_events_space_type_ts ON space_events(space_id, event_type, origin_server_ts DESC);
CREATE INDEX IF NOT EXISTS idx_space_events_space_ts ON space_events(space_id, origin_server_ts DESC);
CREATE INDEX IF NOT EXISTS idx_space_hierarchy_space ON space_hierarchy(space_id);
CREATE INDEX IF NOT EXISTS idx_spaces_name_trgm ON spaces USING GIN (name gin_trgm_ops);
CREATE INDEX IF NOT EXISTS idx_spaces_topic_trgm ON spaces USING GIN (topic gin_trgm_ops);

-- Federation
CREATE INDEX IF NOT EXISTS idx_federation_servers_status ON federation_servers(status);
CREATE INDEX IF NOT EXISTS idx_federation_blacklist_log_server ON federation_blacklist_log(server_name);
CREATE INDEX IF NOT EXISTS idx_federation_blacklist_log_performed ON federation_blacklist_log(performed_ts DESC);
CREATE INDEX IF NOT EXISTS idx_federation_blacklist_rule_enabled ON federation_blacklist_rule(is_enabled) WHERE is_enabled = TRUE;
CREATE INDEX IF NOT EXISTS idx_federation_blacklist_rule_priority ON federation_blacklist_rule(priority DESC);
CREATE INDEX IF NOT EXISTS idx_federation_queue_destination ON federation_queue(destination);
CREATE INDEX IF NOT EXISTS idx_federation_queue_status ON federation_queue(status);
CREATE INDEX IF NOT EXISTS idx_federation_queue_pending ON federation_queue(destination, created_ts) WHERE status = 'pending';
CREATE INDEX IF NOT EXISTS idx_federation_queue_dest_status ON federation_queue(destination, status, created_ts);
CREATE INDEX IF NOT EXISTS idx_federation_signing_keys_server_created ON federation_signing_keys(server_name, created_ts DESC);
CREATE INDEX IF NOT EXISTS idx_federation_signing_keys_key_id ON federation_signing_keys(key_id);
CREATE INDEX IF NOT EXISTS idx_federation_cache_expiry ON federation_cache(expiry_ts);
-- Filters
CREATE INDEX IF NOT EXISTS idx_filters_user ON filters(user_id);
CREATE INDEX IF NOT EXISTS idx_filters_filter_id ON filters(filter_id);
CREATE INDEX IF NOT EXISTS idx_user_filters_user_id ON user_filters(user_id);

-- OpenID tokens
CREATE INDEX IF NOT EXISTS idx_openid_tokens_user ON openid_tokens(user_id);

-- Account data
CREATE INDEX IF NOT EXISTS idx_account_data_user ON account_data(user_id);
CREATE INDEX IF NOT EXISTS idx_account_data_content_gin ON account_data USING GIN (content);

-- Threepid validation session
CREATE INDEX IF NOT EXISTS idx_threepid_session_token ON threepid_validation_session(token);
CREATE INDEX IF NOT EXISTS idx_threepid_session_address ON threepid_validation_session(medium, address);
CREATE INDEX IF NOT EXISTS idx_threepid_session_expires ON threepid_validation_session(expires_at) WHERE is_validated = FALSE;

-- Background updates
CREATE INDEX IF NOT EXISTS idx_background_updates_status ON background_updates(status);
CREATE INDEX IF NOT EXISTS idx_background_updates_running ON background_updates(is_running) WHERE is_running = TRUE;
CREATE INDEX IF NOT EXISTS idx_background_updates_running_job ON background_updates(job_name, started_ts) WHERE status = 'running';
CREATE INDEX IF NOT EXISTS idx_background_updates_pending ON background_updates(status, job_type, created_ts) WHERE status IN ('pending', 'scheduled');
CREATE INDEX IF NOT EXISTS idx_background_update_locks_expires ON background_update_locks(expires_at);
CREATE INDEX IF NOT EXISTS idx_background_update_history_job_start ON background_update_history(job_name, execution_start_ts DESC);
CREATE INDEX IF NOT EXISTS idx_background_update_stats_created ON background_update_stats(created_ts DESC);

-- Workers
CREATE INDEX IF NOT EXISTS idx_workers_type ON workers(worker_type);
CREATE INDEX IF NOT EXISTS idx_workers_status ON workers(status);
CREATE INDEX IF NOT EXISTS idx_workers_heartbeat ON workers(last_heartbeat_ts) WHERE last_heartbeat_ts IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_worker_commands_target ON worker_commands(target_worker_id);
CREATE INDEX IF NOT EXISTS idx_worker_commands_status ON worker_commands(status);
CREATE INDEX IF NOT EXISTS idx_worker_events_stream ON worker_events(stream_id);
CREATE INDEX IF NOT EXISTS idx_worker_events_type ON worker_events(event_type);
-- PRF-10: `prune_old_worker_events` 按 `created_ts < $1` 清理只增的复制流。
CREATE INDEX IF NOT EXISTS idx_worker_events_created ON worker_events(created_ts);
CREATE INDEX IF NOT EXISTS idx_worker_task_assignments_status_priority_created ON worker_task_assignments(status, priority DESC, created_ts ASC);
CREATE INDEX IF NOT EXISTS idx_worker_task_assignments_worker_status ON worker_task_assignments(assigned_worker_id, status);

-- Modules
CREATE INDEX IF NOT EXISTS idx_modules_enabled ON modules(is_enabled);
CREATE INDEX IF NOT EXISTS idx_modules_type_enabled_priority ON modules(module_type, is_enabled, priority);
CREATE INDEX IF NOT EXISTS idx_module_logs_module ON module_execution_logs(module_id);
CREATE INDEX IF NOT EXISTS idx_module_logs_created ON module_execution_logs(created_ts);
CREATE INDEX IF NOT EXISTS idx_module_execution_logs_module_name_executed ON module_execution_logs(module_name, executed_ts DESC);

-- Spam check results
CREATE INDEX IF NOT EXISTS idx_spam_results_event ON spam_check_results(event_id);
CREATE INDEX IF NOT EXISTS idx_spam_results_room ON spam_check_results(room_id);
CREATE INDEX IF NOT EXISTS idx_spam_results_sender_checked ON spam_check_results(sender, checked_ts DESC);
-- PRF-10: `prune_old_spam_check_results` 按 `created_ts < $1` 清理，无此索引则全表扫描。
CREATE INDEX IF NOT EXISTS idx_spam_results_created ON spam_check_results(created_ts);

-- Third party rule results
CREATE INDEX IF NOT EXISTS idx_third_party_results_event_checked ON third_party_rule_results(event_id, checked_ts DESC);

-- Media callbacks
CREATE INDEX IF NOT EXISTS idx_media_callbacks_type_enabled ON media_callbacks(callback_type, is_enabled);

-- Burn after read
CREATE INDEX IF NOT EXISTS idx_burn_pending_delete_ts ON burn_after_read_pending(delete_ts) WHERE is_processed = FALSE AND is_dead_letter = FALSE;
-- P2-7：房间级开关读取按 `room_id ORDER BY updated_ts DESC LIMIT 1`，PK 是
-- `(user_id, room_id)`，无法服务「只按 room_id」的查询。
CREATE INDEX IF NOT EXISTS idx_burn_settings_room_updated ON burn_after_read_settings(room_id, updated_ts DESC);
-- P2-8：历史清理分别删除「已处理」与「dead-letter」两类行，各自的 partial 索引
-- 让 `WHERE ... delete_ts < $1 ORDER BY delete_ts, id LIMIT` 走索引而不是全表扫描。
CREATE INDEX IF NOT EXISTS idx_burn_pending_processed_delete
    ON burn_after_read_pending(delete_ts, id)
    WHERE is_processed = TRUE AND is_dead_letter = FALSE;
CREATE INDEX IF NOT EXISTS idx_burn_pending_dead_letter_delete
    ON burn_after_read_pending(delete_ts, id)
    WHERE is_dead_letter = TRUE;
-- R2：管理端死信分页是 `WHERE is_processed = FALSE AND is_dead_letter = TRUE
-- ORDER BY id ASC LIMIT`；没有该 partial 索引时会退化为全表扫描 + 排序，
-- 死信量一大会把管理接口拖慢。
CREATE INDEX IF NOT EXISTS idx_burn_pending_dead_letter_id
    ON burn_after_read_pending(id)
    WHERE is_processed = FALSE AND is_dead_letter = TRUE;
CREATE INDEX IF NOT EXISTS idx_burn_log_user ON burn_after_read_log(user_id);
-- P2-8：日志保留期清理按 `burned_ts, id` 分批删除。
CREATE INDEX IF NOT EXISTS idx_burn_log_burned_ts ON burn_after_read_log(burned_ts, id);
-- `log_burned_event_batch` issues `ON CONFLICT (user_id, event_id) DO NOTHING`
-- (`synapse-storage/src/burn_after_read.rs`), so the arbiter index is REQUIRED:
-- without it PostgreSQL rejects the statement with 42P10 ("there is no unique or
-- exclusion constraint matching the ON CONFLICT specification") on every burn
-- cleanup. Folded from the deleted `20260901000001_burn_log_unique_index.sql`.
CREATE UNIQUE INDEX IF NOT EXISTS ux_burn_log_user_event ON burn_after_read_log(user_id, event_id);

-- Key rotation
CREATE INDEX IF NOT EXISTS idx_key_rotation_pending_room ON key_rotation_pending(room_id);
CREATE INDEX IF NOT EXISTS idx_key_rotation_state_user ON key_rotation_state(user_id);
CREATE INDEX IF NOT EXISTS idx_megolm_key_shares_room ON megolm_key_shares(room_id);
CREATE INDEX IF NOT EXISTS idx_megolm_key_shares_recipient ON megolm_key_shares(recipient_user_id, room_id);

-- Megolm session keys
CREATE INDEX IF NOT EXISTS idx_megolm_session_keys_expiry ON megolm_session_keys(expires_at) WHERE expires_at IS NOT NULL;

-- Security

-- Event reports
CREATE INDEX IF NOT EXISTS idx_event_reports_event ON event_reports(event_id);
CREATE INDEX IF NOT EXISTS idx_event_reports_room ON event_reports(room_id);
CREATE INDEX IF NOT EXISTS idx_event_reports_reporter ON event_reports(reporter_user_id);
CREATE INDEX IF NOT EXISTS idx_event_reports_status ON event_reports(status);
CREATE INDEX IF NOT EXISTS idx_event_reports_received ON event_reports(received_ts DESC);

-- Report rate limits

-- Audit events
CREATE INDEX IF NOT EXISTS idx_audit_events_actor_created ON audit_events(actor_id, created_ts DESC);
CREATE INDEX IF NOT EXISTS idx_audit_events_resource_created ON audit_events(resource_type, resource_id, created_ts DESC);
CREATE INDEX IF NOT EXISTS idx_audit_events_request_created ON audit_events(request_id, created_ts DESC);

-- Feature flags
CREATE INDEX IF NOT EXISTS idx_feature_flags_scope_status ON feature_flags(target_scope, status, updated_ts DESC);
CREATE INDEX IF NOT EXISTS idx_feature_flags_expires_at ON feature_flags(expires_at) WHERE expires_at IS NOT NULL;

-- State groups
CREATE INDEX IF NOT EXISTS idx_state_groups_room ON state_groups(room_id);
CREATE INDEX IF NOT EXISTS idx_state_groups_event ON state_groups(event_id);
CREATE INDEX IF NOT EXISTS idx_state_group_edges_prev ON state_group_edges(prev_state_group_id);
CREATE INDEX IF NOT EXISTS idx_event_to_state_groups_sg ON event_to_state_groups(state_group_id);
CREATE INDEX IF NOT EXISTS idx_state_group_state_eid ON state_group_state(event_id);

-- Refresh token usage
CREATE INDEX IF NOT EXISTS idx_refresh_token_usage_token ON refresh_token_usage(refresh_token_id);
CREATE INDEX IF NOT EXISTS idx_refresh_token_usage_user ON refresh_token_usage(user_id);

-- Refresh token families
CREATE INDEX IF NOT EXISTS idx_refresh_token_families_user ON refresh_token_families(user_id);
CREATE INDEX IF NOT EXISTS idx_refresh_token_families_device ON refresh_token_families(device_id) WHERE device_id IS NOT NULL;

-- Refresh token rotations
CREATE INDEX IF NOT EXISTS idx_refresh_token_rotations_family ON refresh_token_rotations(family_id);

-- Registration tokens
CREATE INDEX IF NOT EXISTS idx_registration_tokens_type ON registration_tokens(token_type);
CREATE INDEX IF NOT EXISTS idx_registration_tokens_expires ON registration_tokens(expires_at) WHERE expires_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_registration_tokens_enabled ON registration_tokens(is_enabled) WHERE is_enabled = TRUE;
CREATE INDEX IF NOT EXISTS idx_reg_token_usage_token ON registration_token_usage(token_id);
CREATE INDEX IF NOT EXISTS idx_reg_token_usage_user ON registration_token_usage(user_id);
CREATE INDEX IF NOT EXISTS idx_registration_token_batches_created ON registration_token_batches(created_ts DESC);
CREATE INDEX IF NOT EXISTS idx_registration_token_batches_enabled_created ON registration_token_batches(created_ts DESC) WHERE is_enabled = TRUE;

-- Application services
CREATE INDEX IF NOT EXISTS idx_application_services_enabled ON application_services(is_enabled) WHERE is_enabled = TRUE;
CREATE INDEX IF NOT EXISTS idx_application_service_state_as ON application_service_state(as_id);
CREATE INDEX IF NOT EXISTS idx_application_service_transactions_as ON application_service_transactions(as_id);
CREATE INDEX IF NOT EXISTS idx_application_service_transactions_processed ON application_service_transactions(is_processed) WHERE is_processed = FALSE;
CREATE INDEX IF NOT EXISTS idx_application_service_events_as ON application_service_events(as_id);
CREATE INDEX IF NOT EXISTS idx_application_service_events_room ON application_service_events(room_id);
CREATE INDEX IF NOT EXISTS idx_application_service_user_namespaces_as ON application_service_user_namespaces(as_id);
CREATE INDEX IF NOT EXISTS idx_application_service_room_alias_namespaces_as ON application_service_room_alias_namespaces(as_id);
CREATE INDEX IF NOT EXISTS idx_application_service_room_namespaces_as ON application_service_room_namespaces(as_id);
CREATE INDEX IF NOT EXISTS idx_application_service_users_as ON application_service_users(as_id);
CREATE INDEX IF NOT EXISTS idx_secure_key_backups_user_created ON secure_key_backups(user_id, created_ts DESC);
CREATE INDEX IF NOT EXISTS idx_secure_backup_session_keys_backup ON secure_backup_session_keys(user_id, backup_id);

-- Sliding sync
CREATE UNIQUE INDEX IF NOT EXISTS idx_sliding_sync_lists_unique ON sliding_sync_lists(user_id, device_id, COALESCE(conn_id, ''), list_key);
CREATE INDEX IF NOT EXISTS idx_sliding_sync_lists_user_device ON sliding_sync_lists(user_id, device_id);
-- B9: token 是每次调用新生成的 UUID，唯一键落在 token 上；同一连接可以有多行
--
-- 基线重放是 add-only，`CREATE UNIQUE INDEX IF NOT EXISTS` 不会移除旧索引：
-- 已部署库仍挂着 B9 之前的 `(user_id, device_id, COALESCE(conn_id,''))` 唯一索引，
-- 而"每轮插新行"正是为了绕开它 ⇒ 必须显式丢弃，否则同一连接第二轮同步就 23505。
DROP INDEX IF EXISTS idx_sliding_sync_tokens_unique;
CREATE UNIQUE INDEX IF NOT EXISTS idx_sliding_sync_tokens_token ON sliding_sync_tokens(token);
CREATE INDEX IF NOT EXISTS idx_sliding_sync_tokens_user ON sliding_sync_tokens(user_id, device_id);
-- B9: 续传查询（连接 + pos 精确命中）与每轮窗口裁剪（取最近 N 个 pos）共用此前缀
CREATE INDEX IF NOT EXISTS idx_sliding_sync_tokens_conn_pos
    ON sliding_sync_tokens(user_id, device_id, conn_id, pos DESC);
CREATE UNIQUE INDEX IF NOT EXISTS idx_sliding_sync_rooms_unique ON sliding_sync_rooms(user_id, device_id, room_id, COALESCE(conn_id, ''));
CREATE INDEX IF NOT EXISTS idx_sliding_sync_rooms_user_device ON sliding_sync_rooms(user_id, device_id);
CREATE INDEX IF NOT EXISTS idx_sliding_sync_rooms_bump_stamp ON sliding_sync_rooms(bump_stamp DESC)
    WHERE bump_stamp IS NOT NULL;

-- Thread tables
CREATE INDEX IF NOT EXISTS idx_thread_roots_room ON thread_roots(room_id);
CREATE INDEX IF NOT EXISTS idx_thread_roots_root_event ON thread_roots(root_event_id);
CREATE INDEX IF NOT EXISTS idx_thread_replies_root ON thread_replies(root_event_id);
CREATE INDEX IF NOT EXISTS idx_thread_replies_room ON thread_replies(room_id);
-- P0-2: /replies 的排序与 (origin_server_ts, event_id) 复合游标下推到 SQL 后，
-- 该索引同时覆盖过滤（room_id, thread_id）与排序/游标键，避免每次翻页额外排序。
CREATE INDEX IF NOT EXISTS idx_thread_replies_thread_time
    ON thread_replies(room_id, thread_id, origin_server_ts, event_id);
CREATE INDEX IF NOT EXISTS idx_thread_replies_content_trgm ON thread_replies USING GIN ((content->>'body') gin_trgm_ops);
CREATE INDEX IF NOT EXISTS idx_thread_relations_relates_to ON event_relations(relates_to_event_id);
CREATE INDEX IF NOT EXISTS idx_thread_relations_type ON event_relations(relation_type);
-- DB-05: GIN index on event_relations.content (jsonb_path_ops) for fast containment queries
CREATE INDEX IF NOT EXISTS idx_event_relations_content_gin ON event_relations USING GIN (content jsonb_path_ops);
CREATE INDEX IF NOT EXISTS idx_thread_subscriptions_user ON thread_subscriptions(user_id);
CREATE INDEX IF NOT EXISTS idx_thread_read_receipts_user_room ON thread_read_receipts(user_id, room_id);

-- Room invite signatures
-- (v10 baseline had an orphan "WHERE invite_code IS NOT NULL" line that caused syntax error; removed in v11)

-- OIDC user mapping
CREATE INDEX IF NOT EXISTS idx_oidc_user_mapping_user ON oidc_user_mapping(user_id);

-- SAML config overrides
CREATE INDEX IF NOT EXISTS idx_saml_config_overrides_updated_ts ON saml_config_overrides(updated_ts DESC);

-- Key rotation config
-- Registration captcha

-- Cross signing keys

-- Device lists stream

-- E2EE audit log

-- Room invite blocklist/allowlist

-- Presence
CREATE INDEX IF NOT EXISTS idx_presence_last_active_ts ON presence(last_active_ts) WHERE last_active_ts IS NOT NULL;

-- Room summaries (regular table indexes)

-- Room tags

-- User threepids

-- Room memberships additional

-- Room retention policies

-- Room aliases

-- Friend list performance
-- (v10 baseline had orphan WHERE clauses without CREATE INDEX; removed in v11)
CREATE INDEX IF NOT EXISTS idx_friend_requests_receiver_status ON friend_requests(receiver_id, status, created_ts DESC);
CREATE INDEX IF NOT EXISTS idx_friend_requests_sender_status ON friend_requests(sender_id, status, created_ts DESC);

-- Auth token schema
CREATE UNIQUE INDEX IF NOT EXISTS uq_access_tokens_token_hash ON access_tokens(token_hash);
CREATE UNIQUE INDEX IF NOT EXISTS uq_refresh_tokens_token_hash ON refresh_tokens(token_hash);
CREATE UNIQUE INDEX IF NOT EXISTS uq_token_blacklist_token_hash ON token_blacklist(token_hash);

-- Media quota
CREATE INDEX IF NOT EXISTS idx_media_quota_alerts_is_read ON media_quota_alerts(is_read) WHERE is_read = FALSE;

-- Dehydrated devices

-- Delayed events
CREATE INDEX IF NOT EXISTS idx_delayed_events_room ON delayed_events(room_id);

-- Rendezvous sessions
CREATE INDEX IF NOT EXISTS idx_rendezvous_session_expires ON rendezvous_session(expires_at) WHERE expires_at IS NOT NULL;

-- QR login
CREATE INDEX IF NOT EXISTS idx_qr_login_transactions_expires ON qr_login_transactions(expires_at) WHERE expires_at IS NOT NULL;

-- Widgets
CREATE INDEX IF NOT EXISTS idx_widgets_room ON widgets(room_id);

-- Server notifications
CREATE INDEX IF NOT EXISTS idx_server_notifications_target_users ON server_notifications USING GIN (target_user_ids jsonb_ops);

-- Beacon
CREATE INDEX IF NOT EXISTS idx_beacon_info_room ON beacon_info(room_id);

-- Call/MATRIXRTC
CREATE INDEX IF NOT EXISTS idx_call_sessions_room ON call_sessions(room_id);

-- Migration audit

-- Replication positions
CREATE INDEX IF NOT EXISTS idx_replication_positions_worker ON replication_positions(worker_id);

-- Stream tables

-- Room stats

-- Threepid validation

-- ============================================================================
-- Views
-- ============================================================================

-- Active workers view
CREATE OR REPLACE VIEW active_workers AS
SELECT id, worker_id, worker_name, worker_type, host, port, status,
       last_heartbeat_ts, started_ts, stopped_ts, config, metadata, version, is_enabled
FROM workers
WHERE status = 'running' OR status = 'starting';

-- Worker type statistics view
-- Note: worker_load_stats and worker_connections tables were dropped in v8;
-- avg_cpu_usage and total_connections are always NULL/0.
CREATE OR REPLACE VIEW worker_type_statistics AS
SELECT
    w.worker_type,
    COUNT(*)::BIGINT AS total_count,
    COUNT(*) FILTER (WHERE w.status = 'running')::BIGINT AS running_count,
    COUNT(*) FILTER (WHERE w.status = 'starting')::BIGINT AS starting_count,
    COUNT(*) FILTER (WHERE w.status = 'stopping')::BIGINT AS stopping_count,
    COUNT(*) FILTER (WHERE w.status = 'stopped')::BIGINT AS stopped_count,
    NULL::DOUBLE PRECISION AS avg_cpu_usage,
    NULL::DOUBLE PRECISION AS avg_memory_usage,
    0::BIGINT AS total_connections
FROM workers w
GROUP BY w.worker_type;

-- ============================================================================
-- Materialized Views
-- ============================================================================

-- rooms_summaries: caches per-room member counts, latest activity, name/topic/avatar
CREATE MATERIALIZED VIEW IF NOT EXISTS rooms_summaries_mv AS
SELECT
    r.room_id,
    r.creator,
    r.room_version,
    r.join_rules,
    r.is_public,
    r.history_visibility,
    r.created_ts,
    r.last_activity_ts,
    COALESCE(member_count.cnt, 0)                       AS joined_members,
    COALESCE(member_count.cnt, 0) +
        COALESCE(invite_count.cnt, 0)                   AS total_members,
    COALESCE(invite_count.cnt, 0)                       AS invited_members,
    latest_event.event_id                               AS last_event_id,
    latest_event.event_type                             AS last_event_type,
    latest_event.sender                                 AS last_event_sender,
    latest_event.origin_server_ts                       AS last_event_ts,
    room_name.content->>'name'                          AS room_name,
    room_topic.content->>'topic'                        AS room_topic,
    room_avatar.content->>'url'                         AS room_avatar_url,
    room_canonical_alias.content->>'alias'              AS canonical_alias
FROM rooms r
LEFT JOIN LATERAL (
    SELECT COUNT(*) AS cnt
    FROM room_memberships
    WHERE room_id = r.room_id AND membership = 'join'
) member_count ON true
LEFT JOIN LATERAL (
    SELECT COUNT(*) AS cnt
    FROM room_memberships
    WHERE room_id = r.room_id AND membership = 'invite'
) invite_count ON true
LEFT JOIN LATERAL (
    SELECT event_id, event_type, sender, origin_server_ts
    FROM events
    WHERE room_id = r.room_id
      AND is_redacted = false
    ORDER BY origin_server_ts DESC
    LIMIT 1
) latest_event ON true
LEFT JOIN LATERAL (
    SELECT content
    FROM events
    WHERE room_id = r.room_id
      AND event_type = 'm.room.name'
      AND is_redacted = false
    ORDER BY origin_server_ts DESC
    LIMIT 1
) room_name ON true
LEFT JOIN LATERAL (
    SELECT content
    FROM events
    WHERE room_id = r.room_id
      AND event_type = 'm.room.topic'
      AND is_redacted = false
    ORDER BY origin_server_ts DESC
    LIMIT 1
) room_topic ON true
LEFT JOIN LATERAL (
    SELECT content
    FROM events
    WHERE room_id = r.room_id
      AND event_type = 'm.room.avatar'
      AND is_redacted = false
    ORDER BY origin_server_ts DESC
    LIMIT 1
) room_avatar ON true
LEFT JOIN LATERAL (
    SELECT content
    FROM events
    WHERE room_id = r.room_id
      AND event_type = 'm.room.canonical_alias'
      AND is_redacted = false
    ORDER BY origin_server_ts DESC
    LIMIT 1
) room_canonical_alias ON true;

-- Materialized view indexes
CREATE UNIQUE INDEX IF NOT EXISTS idx_rooms_summaries_mv_room_id
    ON rooms_summaries_mv(room_id);

CREATE INDEX IF NOT EXISTS idx_rooms_summaries_mv_public_activity
    ON rooms_summaries_mv(is_public, joined_members DESC, last_activity_ts DESC)
    WHERE is_public = true;

CREATE INDEX IF NOT EXISTS idx_rooms_summaries_mv_creator
    ON rooms_summaries_mv(creator, created_ts DESC);

CREATE INDEX IF NOT EXISTS idx_rooms_summaries_mv_members
    ON rooms_summaries_mv(joined_members DESC, last_activity_ts DESC);

-- P1-6: 可重入 MV refresh 配置管理函数（仅在 pg_cron 可用时生效）
-- 注意：Postgres 的 CREATE OR REPLACE 不允许修改输入参数名（"cannot change name
-- of input parameter"），因此先 DROP 旧定义再重建，保证迁移可重入。
-- 参数名统一为 refresh_interval，与增量迁移 20260831230000_mv_refresh_configurable.sql 一致。
DROP FUNCTION IF EXISTS configure_rooms_summaries_refresh(TEXT);
CREATE OR REPLACE FUNCTION configure_rooms_summaries_refresh(refresh_interval TEXT)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
AS $$
BEGIN
    IF refresh_interval IS NULL OR refresh_interval = '' THEN
        RAISE EXCEPTION 'refresh_interval cannot be null or empty';
    END IF;
    PERFORM cron.unschedule('refresh-rooms-summaries');
    PERFORM cron.schedule(
        'refresh-rooms-summaries',
        refresh_interval,
        'REFRESH MATERIALIZED VIEW CONCURRENTLY rooms_summaries_mv'
    );
    RAISE NOTICE 'rooms_summaries_mv refresh interval updated to: %', refresh_interval;
END;
$$;

CREATE OR REPLACE FUNCTION get_current_refresh_schedule()
RETURNS TABLE(
    mv_name    TEXT,
    schedule   TEXT,
    active     BOOLEAN,
    command    TEXT
)
LANGUAGE plpgsql
SECURITY DEFINER
AS $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'cron') THEN
        RETURN;
    END IF;
    RETURN QUERY
        SELECT
            j.jobname::TEXT,
            j.schedule::TEXT,
            j.active,
            j.command::TEXT
        FROM cron.job j
        WHERE j.jobname IN ('refresh-rooms-summaries', 'refresh-public-room-directory');
END;
$$;

-- public_room_directory: filters rooms_summaries_mv for public rooms
CREATE MATERIALIZED VIEW IF NOT EXISTS public_room_directory AS
SELECT
    room_id,
    room_name,
    room_topic,
    room_avatar_url,
    canonical_alias,
    joined_members,
    total_members,
    last_event_ts,
    room_version,
    join_rules,
    history_visibility,
    created_ts
FROM rooms_summaries_mv
WHERE is_public = true
  AND join_rules != 'knock';

CREATE UNIQUE INDEX IF NOT EXISTS idx_public_room_directory_room_id
    ON public_room_directory(room_id);

CREATE INDEX IF NOT EXISTS idx_public_room_directory_members
    ON public_room_directory(joined_members DESC, last_event_ts DESC);

-- P1-6: pg_cron refresh schedule（仅在 pg_cron 扩展可用时创建默认调度）
-- 默认值可通过 configure_rooms_summaries_refresh() 运行时调整
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'pg_cron') THEN
        PERFORM cron.schedule(
            'refresh-rooms-summaries',
            '*/5 * * * *',
            'REFRESH MATERIALIZED VIEW CONCURRENTLY rooms_summaries_mv'
        );
        PERFORM cron.schedule(
            'refresh-public-room-directory',
            '*/10 * * * *',
            'REFRESH MATERIALIZED VIEW CONCURRENTLY public_room_directory'
        );
    END IF;
END $$;

-- ============================================================================
-- D20: device_id is unique per user, not globally
--
-- The original baseline made `devices.device_id` a global primary key, so a
-- second account logging in with the same fixed id (`WEB` / `DESKTOP` are very
-- common) was rejected with 403. Matrix only requires `device_id` to be unique
-- within one user, so the key becomes `(user_id, device_id)` and the three
-- device FKs become composite. On existing databases the old FKs must be
-- dropped first because they depend on the old primary-key index.
-- ============================================================================

DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'pk_devices' AND conrelid = 'devices'::regclass
          AND pg_get_constraintdef(oid) = 'PRIMARY KEY (device_id)'
    ) THEN
        ALTER TABLE access_tokens DROP CONSTRAINT IF EXISTS fk_access_tokens_device;
        ALTER TABLE refresh_tokens DROP CONSTRAINT IF EXISTS fk_refresh_tokens_device;
        ALTER TABLE refresh_token_families DROP CONSTRAINT IF EXISTS fk_refresh_token_families_device;
        ALTER TABLE devices DROP CONSTRAINT pk_devices;
    END IF;
END $$;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'pk_devices' AND conrelid = 'devices'::regclass
    ) THEN
        ALTER TABLE devices ADD CONSTRAINT pk_devices PRIMARY KEY (user_id, device_id);
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_access_tokens_device' AND conrelid = 'access_tokens'::regclass) THEN
        ALTER TABLE access_tokens ADD CONSTRAINT fk_access_tokens_device
            FOREIGN KEY (user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE NOT VALID;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_refresh_tokens_device' AND conrelid = 'refresh_tokens'::regclass) THEN
        ALTER TABLE refresh_tokens ADD CONSTRAINT fk_refresh_tokens_device
            FOREIGN KEY (user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE NOT VALID;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_refresh_token_families_device' AND conrelid = 'refresh_token_families'::regclass) THEN
        ALTER TABLE refresh_token_families ADD CONSTRAINT fk_refresh_token_families_device
            FOREIGN KEY (user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE NOT VALID;
    END IF;
END $$;

-- ============================================================================
-- Foreign Keys
-- ============================================================================

DO $$
BEGIN


    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_access_tokens_device' AND conrelid = 'access_tokens'::regclass) THEN
        ALTER TABLE access_tokens ADD CONSTRAINT fk_access_tokens_device
            FOREIGN KEY (user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE NOT VALID;
    END IF;


    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_refresh_tokens_device' AND conrelid = 'refresh_tokens'::regclass) THEN
        ALTER TABLE refresh_tokens ADD CONSTRAINT fk_refresh_tokens_device
            FOREIGN KEY (user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE NOT VALID;
    END IF;

    -- 2026-09-17 DB review：此处曾再建一个 `fk_events_room_id (room_id) → rooms`
    -- ON DELETE CASCADE。它与表级 `fk_events_room`（NO ACTION）**是同一列上的第二个外键**，
    -- 后果有二：(1) CASCADE 会在 `DELETE FROM rooms` 时对整张 events 取 AccessExclusiveLock，
    -- 正是 `RoomStorage::delete_room` 的分批删除（DB-04-b）要避免的；(2) 代码末尾的
    -- `DELETE FROM rooms` 会**静默成功**（剩余 events 被级联删掉），使"events 已删净"的
    -- 最终校验失效。故删除该重复约束，只保留 `fk_events_room ... ON DELETE NO ACTION`。



    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_device_keys_user_id' AND conrelid = 'device_keys'::regclass) THEN
        ALTER TABLE device_keys ADD CONSTRAINT fk_device_keys_user_id
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_cross_signing_keys_user_id' AND conrelid = 'cross_signing_keys'::regclass) THEN
        ALTER TABLE cross_signing_keys ADD CONSTRAINT fk_cross_signing_keys_user_id
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_push_queue_user_id' AND conrelid = 'push_notification_queue'::regclass) THEN
        ALTER TABLE push_notification_queue ADD CONSTRAINT fk_push_queue_user_id
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_token_blacklist_user' AND conrelid = 'token_blacklist'::regclass) THEN
        ALTER TABLE token_blacklist ADD CONSTRAINT fk_token_blacklist_user
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE SET NULL NOT VALID;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_registration_token_usage_user' AND conrelid = 'registration_token_usage'::regclass) THEN
        ALTER TABLE registration_token_usage ADD CONSTRAINT fk_registration_token_usage_user
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_report_rate_limits_user' AND conrelid = 'report_rate_limits'::regclass) THEN
        ALTER TABLE report_rate_limits ADD CONSTRAINT fk_report_rate_limits_user
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_refresh_token_usage_token' AND conrelid = 'refresh_token_usage'::regclass) THEN
        ALTER TABLE refresh_token_usage ADD CONSTRAINT fk_refresh_token_usage_token
            FOREIGN KEY (refresh_token_id) REFERENCES refresh_tokens(id) ON DELETE CASCADE NOT VALID;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_refresh_token_usage_user' AND conrelid = 'refresh_token_usage'::regclass) THEN
        ALTER TABLE refresh_token_usage ADD CONSTRAINT fk_refresh_token_usage_user
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_refresh_token_families_user' AND conrelid = 'refresh_token_families'::regclass) THEN
        ALTER TABLE refresh_token_families ADD CONSTRAINT fk_refresh_token_families_user
            FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE NOT VALID;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_refresh_token_families_device' AND conrelid = 'refresh_token_families'::regclass) THEN
        ALTER TABLE refresh_token_families ADD CONSTRAINT fk_refresh_token_families_device
            FOREIGN KEY (user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE NOT VALID;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_refresh_token_rotations_family' AND conrelid = 'refresh_token_rotations'::regclass) THEN
        ALTER TABLE refresh_token_rotations ADD CONSTRAINT fk_refresh_token_rotations_family
            FOREIGN KEY (family_id) REFERENCES refresh_token_families(family_id) ON DELETE CASCADE NOT VALID;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_module_execution_logs_module' AND conrelid = 'module_execution_logs'::regclass) THEN
        ALTER TABLE module_execution_logs ADD CONSTRAINT fk_module_execution_logs_module
            FOREIGN KEY (module_id) REFERENCES modules(id) ON DELETE CASCADE;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_room_retention_policies_room' AND conrelid = 'room_retention_policies'::regclass) THEN
        ALTER TABLE room_retention_policies ADD CONSTRAINT fk_room_retention_policies_room
            FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_replication_positions_worker' AND conrelid = 'replication_positions'::regclass) THEN
        ALTER TABLE replication_positions ADD CONSTRAINT fk_replication_positions_worker
            FOREIGN KEY (worker_id) REFERENCES workers(worker_id) ON DELETE CASCADE;
    END IF;


END $$;

-- ============================================================================
-- Primary Keys (missing from original schema)
-- ============================================================================

-- typing composite PK
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conrelid = 'typing'::regclass AND conname = 'pk_typing'
    ) THEN
        ALTER TABLE typing ADD CONSTRAINT pk_typing PRIMARY KEY (user_id, room_id);
    END IF;
END $$;

-- presence_subscriptions composite PK
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conrelid = 'presence_subscriptions'::regclass AND conname = 'pk_presence_subscriptions'
    ) THEN
        ALTER TABLE presence_subscriptions ADD CONSTRAINT pk_presence_subscriptions PRIMARY KEY (subscriber_id, target_id);
    END IF;
END $$;

-- ============================================================================
-- Triggers
-- ============================================================================


-- ============================================================================
-- Default Data
-- ============================================================================

-- Default admin user removed (DB-04):
-- Hardcoded admin INSERT moved to scripts/create-default-admin.sql for opt-in bootstrap.
-- See docs or run that script manually on fresh install if you need an admin seed.

-- Default sync stream types
INSERT INTO sync_stream_id (stream_type, last_id, updated_ts)
VALUES
    ('events', 0, (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT),
    ('presence', 0, (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT),
    ('receipts', 0, (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT),
    ('account_data', 0, (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT)
ON CONFLICT (stream_type) DO NOTHING;

-- Default server retention policy
INSERT INTO server_retention_policy (id, max_lifetime, min_lifetime, is_expire_on_clients, created_ts, updated_ts)
VALUES (1, NULL, 0, FALSE, 0, 0)
ON CONFLICT (id) DO NOTHING;

-- Default media quota (10TB storage, 1GB max file, 1M files, 80% alert threshold)
INSERT INTO server_media_quota (
    id, max_storage_bytes, max_file_size_bytes, max_files_count,
    current_storage_bytes, current_files_count, alert_threshold_percent, updated_ts
)
SELECT
    1, 10995116277760, 1073741824, 1000000, 0, 0, 80,
    (EXTRACT(EPOCH FROM NOW())::BIGINT * 1000)
WHERE NOT EXISTS (SELECT 1 FROM server_media_quota WHERE id = 1);

-- C10: backfill user_type for pre-existing admins.
-- The fail-closed admin role normalization (normalize_admin_role -> NO_ADMIN_ROLE)
-- rejects any RBAC-gated endpoint when user_type is NULL/blank. Without this
-- backfill, admins created before the C10 fix would lose all admin access on
-- upgrade. Only the minimal role 'admin' is assumed: 'super_admin' cannot be
-- recovered, since it was indistinguishable from 'admin' when user_type was NULL.
UPDATE users SET user_type = 'admin'
WHERE is_admin = TRUE AND (user_type IS NULL OR btrim(user_type) = '');

-- ============================================================================
-- Comments
-- ============================================================================

-- Migration audit

-- Event relations
COMMENT ON TABLE event_relations IS 'Stores Matrix event relations (annotations, references, replacements, threads)';
COMMENT ON COLUMN event_relations.event_id IS 'The event that is relating to another event';
COMMENT ON COLUMN event_relations.relates_to_event_id IS 'The event_id being related to';
COMMENT ON COLUMN event_relations.relation_type IS 'Relation type: m.annotation (reactions), m.reference, m.replace (edits), m.thread';

-- OpenClaw connections

-- AI conversations

-- AI messages

-- AI generations

-- AI chat roles

-- Federation servers
COMMENT ON COLUMN federation_servers.status IS 'Federation admission status: pending, active, rejected';
COMMENT ON COLUMN federation_servers.updated_ts IS 'Timestamp of last status update in milliseconds';

-- Cross signing keys (Sprint 5 HMAC binding)
COMMENT ON COLUMN cross_signing_keys.binding_token IS 'HMAC-SHA256(secret, "v1|" || user_id || "|" || device_id || "|" || key_type || "|" || added_ts), hex-encoded. NULL for pre-Sprint 5 rows.';
COMMENT ON COLUMN cross_signing_keys.binding_ts IS 'Server-side timestamp at which the binding was computed (epoch ms).';

-- ============================================================================
-- Completion Notice
-- ============================================================================

-- ============================================================================
-- URL Preview Cache (MSC4452)
-- ============================================================================

CREATE TABLE IF NOT EXISTS url_preview_cache (
    url TEXT NOT NULL PRIMARY KEY,
    title TEXT,
    description TEXT,
    og_title TEXT,
    og_image TEXT,
    og_image_width INTEGER,
    og_image_height INTEGER,
    og_site_name TEXT,
    og_type TEXT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL
);

-- 索引名/列名与增量迁移 20260710190000_rename_url_preview_expires.sql 一致
-- （expires_ts -> expires_at, idx_url_preview_cache_expires -> idx_url_preview_cache_expires_at）
CREATE INDEX IF NOT EXISTS idx_url_preview_cache_expires_at ON url_preview_cache(expires_at);

-- ============================================================================
-- Finalization notice
-- ============================================================================

DO $$
DECLARE
    table_count INTEGER;
    index_count INTEGER;
BEGIN
    SELECT COUNT(*) INTO table_count FROM information_schema.tables
    WHERE table_schema = current_schema() AND table_type = 'BASE TABLE';

    SELECT COUNT(*) INTO index_count FROM pg_indexes
    WHERE schemaname = current_schema() AND indexname LIKE 'idx_%';

    RAISE NOTICE '==========================================';
    RAISE NOTICE 'synapse-rust Unified Database Schema v8.0.0 initialized';
    RAISE NOTICE 'Completed at: %', NOW();
    RAISE NOTICE '----------------------------------------';
    RAISE NOTICE 'Table count: %', table_count;
    RAISE NOTICE 'Index count: %', index_count;
    RAISE NOTICE '----------------------------------------';
    RAISE NOTICE 'Key changes from v7:';
    RAISE NOTICE '  - Removed 19 dropped redundant tables';
    RAISE NOTICE '  - Removed duplicate table definitions';
    RAISE NOTICE '  - Inlined all ALTER TABLE changes';
    RAISE NOTICE '  - voice_usage_stats uses 20260517 version';
    RAISE NOTICE '  - user_privacy_settings merged visibility columns';
    RAISE NOTICE '  - spam_check_results/third_party_rule_results removed redundant columns (m-26)';
    RAISE NOTICE '  - CAS tables use _at suffix convention';
    RAISE NOTICE '  - Added burn_after_read, key_rotation, megolm_session_keys tables';
    RAISE NOTICE '  - Consolidated all indexes, views, FKs, triggers, defaults';
    RAISE NOTICE '  - Boolean fields use is_ prefix';
    RAISE NOTICE '  - NOT NULL timestamps use _ts suffix';
    RAISE NOTICE '  - Nullable timestamps use _at suffix';
    RAISE NOTICE '----------------------------------------';
    RAISE NOTICE 'Default admin: admin';
    RAISE NOTICE '(Set password via ADMIN_PASSWORD env var!)';
    RAISE NOTICE '==========================================';
END $$;

-- ============================================================================
-- OIDC 动态客户端注册 (RFC7591 / MSC3861)
-- ============================================================================
CREATE TABLE IF NOT EXISTS oauth_clients (
    client_id TEXT NOT NULL PRIMARY KEY,
    client_secret TEXT NOT NULL,
    client_name TEXT,
    redirect_uris JSONB NOT NULL DEFAULT '[]',
    grant_types JSONB NOT NULL DEFAULT '["authorization_code"]',
    response_types JSONB NOT NULL DEFAULT '["code"]',
    scope TEXT NOT NULL DEFAULT 'openid profile email',
    created_ts BIGINT NOT NULL,
    is_confidential BOOLEAN NOT NULL DEFAULT TRUE
);

CREATE INDEX IF NOT EXISTS idx_oauth_clients_created ON oauth_clients(created_ts DESC);

-- ============================================================================
-- OIDC 会话持久化 (MSC3861)
-- ============================================================================

-- OIDC 授权会话（PKCE state + 授权码）
CREATE TABLE IF NOT EXISTS oidc_auth_sessions (
    id BIGSERIAL PRIMARY KEY,
    session_key TEXT NOT NULL UNIQUE,
    session_type TEXT NOT NULL,          -- 'pkce_state' 或 'auth_code'
    client_id TEXT NOT NULL DEFAULT '',
    redirect_uri TEXT NOT NULL DEFAULT '',
    scope TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL DEFAULT '',
    nonce TEXT,
    code_verifier TEXT,
    code_challenge TEXT,
    code_challenge_method TEXT,
    user_id TEXT,
    consent_given BOOLEAN NOT NULL DEFAULT FALSE,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_oidc_auth_sessions_expires ON oidc_auth_sessions(expires_at);

-- OIDC Refresh Token（内置 Provider）
CREATE TABLE IF NOT EXISTS oidc_refresh_tokens (
    id BIGSERIAL PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    user_id TEXT NOT NULL,
    client_id TEXT NOT NULL,
    scope TEXT NOT NULL DEFAULT '',
    created_ts BIGINT NOT NULL,
    expires_at BIGINT,
    is_revoked BOOLEAN NOT NULL DEFAULT FALSE,
    revoked_at BIGINT
);

CREATE INDEX IF NOT EXISTS idx_oidc_refresh_tokens_user ON oidc_refresh_tokens(user_id, is_revoked);

-- OIDC 同意会话（MSC3861）
CREATE TABLE IF NOT EXISTS oidc_consent_sessions (
    id BIGSERIAL PRIMARY KEY,
    session_id TEXT NOT NULL UNIQUE,
    client_id TEXT NOT NULL,
    client_name TEXT,
    redirect_uri TEXT NOT NULL,
    scope TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL DEFAULT '',
    nonce TEXT,
    code_challenge TEXT,
    user_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_oidc_consent_sessions_expires ON oidc_consent_sessions(expires_at);

-- ============================================================================
-- Quarantined Media Changes Stream (#25)
-- ============================================================================

CREATE TABLE IF NOT EXISTS quarantined_media_changes (
    stream_id BIGSERIAL PRIMARY KEY,
    media_id TEXT NOT NULL,
    server_name TEXT NOT NULL,
    change_type TEXT NOT NULL,  -- 'quarantine' or 'unquarantine'
    changed_by TEXT NOT NULL,
    created_ts BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_quarantined_media_changes_stream ON quarantined_media_changes(stream_id DESC);
CREATE INDEX IF NOT EXISTS idx_quarantined_media_changes_media ON quarantined_media_changes(media_id, server_name);

-- ============================================================================
-- 折入增量迁移（2026-08-16 一致性修复）
-- v10 baseline 此前漏吸收以下幂等增量迁移，导致 build_sqlx_migration_source.py
-- 的 forward-only source（baseline + extension）缺失这些表/列/索引。
-- 以下迁移均为 IF NOT EXISTS / ADD COLUMN IF NOT EXISTS（幂等），折入后
-- 新装实例（forward-only source）与生产（db_migrate.sh 完整链）均安全。
-- ============================================================================


-- ---- 20260729140000_msc4242_state_dag_prev_state_events.sql（2026-10-17 撤回）----
-- MSC4242（state DAG）**未落地**：该 MSC 至今没有房间版本指派，上游实现 PR 已关闭
-- 未合并。此前这里给 `events` 加了 `prev_state_events` 列 + 两个 partial index，
-- 但全仓**没有任何写入方**（`create_event_with_graph` 恒留 NULL）也没有读取方
-- （唯一的 `get_prev_state_events` 与 `create_state_event_with_dag` 已于同日删除）。
--
-- 留着它的唯一效果是：schema 看起来像"半个功能"，而每个 `events` 插入都要多维护
-- 两个 partial index。按"不留半个功能"的处置把列与索引一并移除（先例：`search_index`
-- 表的移除）。若将来 MSC4242 定稿，重新折入这条迁移即可（git 历史保留原实现）。

-- ---- 折入自 20260810120000_add_to_device_sequence.sql ----
-- E2EE-10: Ensure to-device messages are ordered by stream_id for delivery.
--
-- The to_device_messages table already has a stream_id column (assigned via
-- nextval('to_device_stream_id_seq')) that provides monotonic, globally-unique
-- sequence numbers. All active query paths (get_messages, get_messages_since)
-- already ORDER BY stream_id ASC.
--
-- This migration adds a composite index on (recipient_user_id, recipient_device_id,
-- stream_id ASC) to optimise the ordered retrieval pattern used by:
--   - get_messages_since: WHERE recipient_user_id = $1 AND recipient_device_id = $2
--                          AND stream_id > $3 ORDER BY stream_id ASC LIMIT $4
--   - get_and_delete_messages: WHERE recipient_user_id = $1 AND recipient_device_id = $2
--                               ORDER BY stream_id ASC  (fixed in this task)
--
-- to_device_messages carries only the surrogate primary key on `id`; neither the
-- recipient filter nor the `ORDER BY stream_id ASC` is index-supported in the
-- baseline, so the database must scan and sort. This index covers both equality
-- filters (recipient_user_id, recipient_device_id) and the ordering
-- (stream_id ASC) in a single index scan.

CREATE INDEX IF NOT EXISTS idx_to_device_ordered
    ON to_device_messages (recipient_user_id, recipient_device_id, stream_id ASC);

-- ---- 折入自 20260810140000_add_directory_metadata_columns.sql ----
-- Add metadata columns to room_directory for DirectoryService persistence (ARCH-06).
--
-- The room_directory table already exists (unified_schema_v10) with columns:
--   id, room_id, is_public, is_searchable, app_service_id, added_ts
--
-- This migration adds room-metadata columns so DirectoryService can persist
-- public-room directory entries (name, topic, avatar_url, etc.) instead of
-- storing them in memory. All new columns are either nullable or have defaults
-- so existing INSERT statements that only set room_id/is_public/added_ts
-- continue to work without modification.

-- name / topic / avatar_url / canonical_alias: optional display metadata
ALTER TABLE room_directory ADD COLUMN IF NOT EXISTS name TEXT;
ALTER TABLE room_directory ADD COLUMN IF NOT EXISTS topic TEXT;
ALTER TABLE room_directory ADD COLUMN IF NOT EXISTS avatar_url TEXT;
ALTER TABLE room_directory ADD COLUMN IF NOT EXISTS canonical_alias TEXT;

-- join_rule: defaults to 'public' so rows inserted by legacy code (which only
-- sets is_public = true) are treated as public rooms by DirectoryService.
ALTER TABLE room_directory ADD COLUMN IF NOT EXISTS join_rule TEXT NOT NULL DEFAULT 'public';

-- world_readable / guest_can_join: directory visibility flags
ALTER TABLE room_directory ADD COLUMN IF NOT EXISTS world_readable BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE room_directory ADD COLUMN IF NOT EXISTS guest_can_join BOOLEAN NOT NULL DEFAULT FALSE;

-- member_count: cached member count for directory listing display.
-- Uses BIGINT to match the Rust `i64` type in RoomDirectoryEntryRow; sqlx maps
-- PostgreSQL INTEGER -> i32 and BIGINT -> i64, so a mismatch here causes a
-- runtime ColumnDecode error when querying the directory.
ALTER TABLE room_directory ADD COLUMN IF NOT EXISTS member_count BIGINT NOT NULL DEFAULT 0;

-- updated_ts: last metadata update timestamp (NOT NULL, defaults to insertion time).
ALTER TABLE room_directory ADD COLUMN IF NOT EXISTS updated_ts BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT;

-- ---- 折入自 20260810150000_create_federation_dlq.sql ----
-- FED-07: Federation Dead Letter Queue
--
-- Failed federation transactions are persisted to this table after
-- exhausting retries, enabling manual retry and audit trails.
-- The DLQ is append-only for unresolved entries; resolution is a
-- separate UPDATE that sets is_resolved = TRUE.

CREATE TABLE IF NOT EXISTS federation_dead_letter_queue (
    id BIGSERIAL PRIMARY KEY,
    txn_id TEXT NOT NULL,
    destination TEXT NOT NULL,
    origin TEXT NOT NULL,
    payload JSONB NOT NULL,
    failure_reason TEXT,
    retry_count INTEGER NOT NULL DEFAULT 0,
    created_ts BIGINT NOT NULL,
    last_attempt_ts BIGINT,
    is_resolved BOOLEAN NOT NULL DEFAULT FALSE
);

-- Partial index for unresolved entries by destination (most common query).
CREATE INDEX IF NOT EXISTS idx_fed_dlq_destination
ON federation_dead_letter_queue(destination, is_resolved)
WHERE is_resolved = FALSE;

-- Index for chronological listing / cleanup.
CREATE INDEX IF NOT EXISTS idx_fed_dlq_created
ON federation_dead_letter_queue(created_ts DESC);

-- ---- 折入自 20260810160000_create_room_event_txn_dedup.sql ----
-- ISSUE-03: Durable transaction-id dedup for client-sent room events.
--
-- Previously, PUT /rooms/{roomId}/send/{eventType}/{txnId} deduplication
-- relied solely on a cache entry (key `txn:{user}:{room}:{txn_id}`, TTL
-- 3600s). Cache loss/eviction or expiry of a delayed retry produced
-- duplicate events. This table is the durable source of truth:
-- the PRIMARY KEY enforces uniqueness of (user_id, room_id, txn_id),
-- and the cache remains only as a fast path.
--
-- Rows are written after the event is durably created; concurrent
-- duplicate sends are resolved via INSERT ... ON CONFLICT DO NOTHING.

CREATE TABLE IF NOT EXISTS room_event_txn_dedup (
    user_id    TEXT   NOT NULL,
    room_id    TEXT   NOT NULL,
    txn_id     TEXT   NOT NULL,
    event_id   TEXT   NOT NULL,
    created_ts BIGINT NOT NULL,
    PRIMARY KEY (user_id, room_id, txn_id)
);

-- Lookup by event (e.g. cleanup / audit).
CREATE INDEX IF NOT EXISTS idx_room_event_txn_dedup_event
ON room_event_txn_dedup(event_id);

-- Retention-style cleanup by age.
CREATE INDEX IF NOT EXISTS idx_room_event_txn_dedup_created
ON room_event_txn_dedup(created_ts);

-- ---- 折入自 20260811183000_add_audit_events_created_ts_index.sql ----
-- Add standalone index on audit_events.created_ts for the retention
-- cleanup DELETE query:  DELETE FROM audit_events WHERE created_ts < $1
--
-- The existing composite indexes (actor_id, resource_type, request_id)
-- all lead with a different column, so PostgreSQL cannot use them for
-- a bare created_ts range scan.  This standalone index allows the
-- cleanup job to use an index-only scan instead of a sequential scan.

CREATE INDEX IF NOT EXISTS idx_audit_events_created_ts
    ON audit_events (created_ts);

-- ---- 折入自 20260813163500_create_saml_pending_requests.sql ----
-- SAML AuthnRequest 待处理记录（SSO 会话跨 worker 一致，审查 #3）
--
-- SSO redirect 阶段以 relay_state 为 key 记录 request_id 与过期时间，
-- callback 阶段原子消费（DELETE ... RETURNING）并校验 InResponseTo，
-- 防重放，且跨实例/重启不丢会话。

CREATE TABLE IF NOT EXISTS saml_pending_requests (
    id BIGSERIAL PRIMARY KEY,
    relay_state TEXT NOT NULL UNIQUE,
    request_id TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_saml_pending_expires
ON saml_pending_requests(expires_at);

-- ---- 折入自 20260813165000_create_login_tokens.sql ----
-- MSC4108 QR 登录 token 持久化（审查 #3）
--
-- 已登录设备生成短时 login token（60s TTL），新设备经 MSC4108 安全通道
-- 接收后以 m.login.token 兑换 access token。token 单次使用，消费即删除
-- （DELETE ... RETURNING，防重放），跨 worker/重启不丢。

CREATE TABLE IF NOT EXISTS login_tokens (
    id BIGSERIAL PRIMARY KEY,
    token TEXT NOT NULL UNIQUE,
    user_id TEXT NOT NULL,
    device_id TEXT,
    created_ts BIGINT NOT NULL,
    expires_at BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_login_tokens_expires
ON login_tokens(expires_at);
-- ---- 折入漏吸收索引/列（2026-08-16 一致性修复补充）----

-- ---- 折入自 20260710120000_to_device_txn_msgid_unique.sql ----
-- OPT-010 (audit 06 §5): the to-device dedup fix relies on an atomic
-- INSERT ... ON CONFLICT (sender_user_id, sender_device_id, message_id).
-- The v10 baseline only has UNIQUE (transaction_id, sender_user_id, sender_device_id),
-- so add the message_id-based unique index here.
-- PostgreSQL treats NULLs as distinct in UNIQUE indexes, so multiple NULL
-- message_id rows for the same (sender, device) will not conflict — this is
-- the desired behaviour since NULL transactions are not deduplicated.

-- Guard: collapse any pre-existing duplicate (sender, device, message_id) rows,
-- keeping the lowest id, so the unique index can be created.
-- DATA-REPAIR-REVIEW: 必须内联——紧随其后的 uq_to_device_txn_msgid 是本次基线
-- 新增的唯一索引，存量库若已有重复行，索引创建会失败；清理无法后置到手动脚本，
-- 且本语句按 a.id > b.id 只保留最小 id，可随基线重放重复执行。
DELETE FROM to_device_transactions a
USING to_device_transactions b
WHERE a.message_id IS NOT NULL
  AND a.message_id = b.message_id
  AND a.sender_user_id = b.sender_user_id
  AND a.sender_device_id = b.sender_device_id
  AND a.id > b.id;

CREATE UNIQUE INDEX IF NOT EXISTS uq_to_device_txn_msgid
    ON to_device_transactions (sender_user_id, sender_device_id, message_id);

-- ---- 折入自 20260729120000_read_markers_redundant_origin_server_ts.sql ----
-- P1-7: Add redundant origin_server_ts column to read_markers table.
--
-- Problem: get_unread_counts uses LEFT JOIN events e ON e.event_id = rm.event_id
-- to compute last_read_ts. When purge_history deletes the event referenced by
-- read_markers.event_id, the JOIN returns NULL and COALESCE(MAX(NULL), 0) = 0,
-- causing ALL remaining events (including already-read ones that survived the
-- purge as local events) to be counted as unread — a notification count bloat.
--
-- Fix (mirrors Element Synapse approach): cache the marker event's
-- origin_server_ts in read_markers at write time. get_unread_counts then uses
-- COALESCE(e.origin_server_ts, rm.origin_server_ts, 0) so the cached value
-- survives event deletion.
--
-- Safety: idempotent — uses DO $$ ... ADD COLUMN IF NOT EXISTS.
-- Backfill: best-effort — existing markers get origin_server_ts from a JOIN
-- to events; rows whose event_id is already purged remain NULL (acceptable:
-- they were already producing last_read_ts=0 before this migration).

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM information_schema.columns
        WHERE table_schema = current_schema() AND table_name = 'read_markers' AND column_name = 'origin_server_ts'
    ) THEN
        ALTER TABLE read_markers ADD COLUMN origin_server_ts BIGINT;
    END IF;
END $$;

-- Backfill existing rows from the events table (NULL for already-purged markers).
UPDATE read_markers rm
SET origin_server_ts = e.origin_server_ts
FROM events e
WHERE rm.event_id = e.event_id
  AND rm.origin_server_ts IS NULL;

-- Index to support fallback lookups in get_unread_counts when needed.
CREATE INDEX IF NOT EXISTS idx_read_markers_room_user
ON read_markers(room_id, user_id);


-- ============================================================================
-- v11 增量变更段（基于 v10 baseline + 以下 ALTER TABLE）
--
-- 注意：v11 baseline 复制自 v10。本节通过 ALTER TABLE 加 v11 新增的：
-- - Matrix ID CHECK 约束
-- - events 分区（需要独立处理：先 ADD PARTITION CONSTRAINT 后分批迁移）
-- - member_count 触发器
-- - 关键索引补齐
-- - UNIQUE 冗余清理
--
-- 设计原则：v11 baseline 可独立应用，依赖 v10 内容作为基础。
-- ============================================================================

-- ----------------------------------------------------------------------------
-- v11-02: Matrix ID 字段 CHECK 约束
-- ----------------------------------------------------------------------------

-- user_id 格式: @localpart:domain
-- 限制字符集 [a-z0-9._=/+-]，长度 1-255（Matrix 规范）
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'ck_users_user_id_format' AND conrelid = 'users'::regclass) THEN
        ALTER TABLE users ADD CONSTRAINT ck_users_user_id_format
            CHECK (user_id ~ '^@[a-zA-Z0-9._=+./-]+:[a-zA-Z0-9.-]+$');
    END IF;
END $$;

-- user 表其他 user_id 字段（device_lists, push_rules 等）
DO $$
DECLARE
    rec RECORD;
BEGIN
    -- Enumerate the TARGET schema, never a hard-coded 'public'. The baseline is
    -- applied into per-test schemas by the isolation fixtures; hard-coding
    -- 'public' made this loop enumerate the wrong schema and let `ALTER TABLE`
    -- fall through to `public` through search_path, which then failed with
    -- `constraint ... already exists`. The per-iteration guard makes the loop
    -- idempotent regardless of what the target table already carries.
    FOR rec IN
        SELECT table_name FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND column_name = 'user_id'
          AND data_type = 'text'
          AND table_name NOT IN ('users', 'schema_migrations')
          AND table_name NOT LIKE '\\_%' ESCAPE '\'
    LOOP
        IF NOT EXISTS (
            SELECT 1 FROM pg_constraint
            WHERE conname = 'ck_' || rec.table_name || '_user_id_format'
              AND conrelid = rec.table_name::regclass
        ) THEN
            EXECUTE format(
                    'ALTER TABLE %I ADD CONSTRAINT ck_%I_user_id_format
                        CHECK (user_id IS NULL OR user_id ~ ''^@[a-zA-Z0-9._=+./-]+:[a-zA-Z0-9.-]+$'');',
                    rec.table_name, rec.table_name
                );
        END IF;
    END LOOP;
END $$;

-- room_id 格式：两种合法形态
--   * v1–v11：`!opaque:domain`（`server_name` 是房间所在服务器）
--   * v12+  ：`!` + 43 个 unpadded URL-safe Base64 字符（MSC4291：room id 是 create
--     事件的 id 换 sigil，而 v3+ 的事件 id 是参照哈希，没有 `:server` 后缀）
--
-- 语法**只在** `synapse-common/src/room_id.rs` 里定义一次（`parse_room_id` /
-- `is_well_formed_room_id`），两条正则必须与那两段代码逐字对应：
--   Domainless ⇒ 长度恰好 43，且 `[A-Za-z0-9._+/-]` 不含 `:`；
--   Legacy     ⇒ 冒号前非空 opaque，冒号后是 `[A-Za-z0-9.-]`。
-- 两条正则在结构上**不相交**（Domainless 的字符类排斥 `:`，Legacy 要求 `:`），
-- 故一个 id 不可能同时匹配，放宽 CHECK 不会引入歧义。
--
-- 旧约束只接受第一种形态；不 DROP 而只 ADD 会让本机 public 与各测试模板继续带着
-- 坏约束（与 `ck_events_event_id_format` 同型的历史教训），所以这里同样
-- 「DROP + 无条件重声明」。注意 `ALTER TABLE … DROP CONSTRAINT IF EXISTS` 后
-- 紧接 `ADD CONSTRAINT` 在 PostgreSQL 里是合法语法（ADD COLUMN IF NOT EXISTS
-- 的相邻位置限制不适用于 ADT），不要"为避免重复定义"而改回 IF NOT EXISTS 包裹。
-- ⚠️ B4.4：末尾是 `NOT VALID`，全表校验统一在下方 "P1-2b" 段做 —— 改这里必须同步
-- 那一段，否则约束会停在 NOT VALID（`verify_data_integrity` 会报出来）。
--
-- ⚠️ B4.5（2026-10-15）：本条的 DROP+ADD 改成**只在定义变化时**才做。三条 CHECK
-- （本条 + `ck_events_event_id_format` + `ck_room_memberships_valid`）同型，写法与理由同此。
--
--   为什么值得改：基线重放是**全量**的（checksum 一变就重放整份），而这三条的全表校验
--   代价随表增长 —— 实测 `events`（真实正则）：5,000,000 行 10.4 s、20,000,000 行 80.8 s，
--   CPU 密集且持 `ShareUpdateExclusiveLock`（⇒ **与 autovacuum 互斥**，会把发布窗口
--   与后台清理互相堵住）。定义没变，就不该每次发布都重付这份代价。
--   比较方式：用一张**临时探针表**让 PG 自己把期望表达式反解析成文本，再与库里现状的
--   `pg_get_expr(conbin, conrelid)` 比。不硬编码 `pg_constraintdef()` 的输出——实测它会把
--   ` NOT VALID` 一起拼进来、且随 PG 版本变；也不看 `convalidated`（那是 "P1-2b" 的职责）。
--   ⚠️ 三条**写法约束**，违反会伤到解析基线的工具或引入静默漂移：
--     ① 探针表必须写 `CREATE TEMP TABLE`：漏掉 `TEMP` 会被
--        `scripts/report_orphan_db_objects.py` 的 `DEF_RE` 当成基线里的**真实表**；
--     ② 探针的约束名必须走 `%I` 占位符、**不写字面量**：字面量同样被它当成基线真实约束，
--        而该约束只活在临时表上 ⇒ 报告会永久报一条"未应用约束"；
--     ③ 表达式只在 `ck_expr` 里写一次，探针与真实 DDL 都从它生成 —— 写两份就会多出
--        「改了真实 DDL、忘了改探针」的静默漂移通道，那是本项最危险的失败模式。
--   老库 / 测试模板带着**旧定义**时照样会被修：反解析结果与期望不同 ⇒ 走重建分支，
--   与原先"无条件 DROP+ADD"等效（这正是当年不用 `IF NOT EXISTS` 包裹的原因）。
--   跳过重建是**安全**的：库里定义已经等于期望值；若它恰好停在 `NOT VALID`，
--   "P1-2b" 段会照常补校验（实测：已 valid 的约束再 `VALIDATE` 不扫表）。
DO $$
DECLARE
    ck_expr text := $chk$room_id ~ '^![a-zA-Z0-9._=+/-]{43}$'
                       OR room_id ~ '^![a-zA-Z0-9._=+./-]+:[a-zA-Z0-9.-]+$'$chk$;
    wanted text;
    current_def text;
BEGIN
    CREATE TEMP TABLE _ck_probe_rooms (room_id text);
    EXECUTE format('ALTER TABLE _ck_probe_rooms ADD CONSTRAINT %I CHECK (%s)',
                   'ck_rooms_room_id_format_probe', ck_expr);
    SELECT pg_get_expr(conbin, conrelid) INTO wanted FROM pg_constraint
     WHERE conname = 'ck_rooms_room_id_format_probe'
       AND conrelid = '_ck_probe_rooms'::regclass;
    DROP TABLE _ck_probe_rooms;

    -- 现状定义。用 `'rooms'::regclass` 走同一条 search_path 解析 ⇒ 与下面的 ALTER
    -- 必然指向同一张表（比"全库同名约束"这种非 schema 级判断可靠）。
    SELECT pg_get_expr(conbin, conrelid) INTO current_def FROM pg_constraint
     WHERE conname = 'ck_rooms_room_id_format' AND conrelid = 'rooms'::regclass;

    -- ⚠️ 必须用 `IS DISTINCT FROM`：约束不存在时 `current_def` 是 NULL，而
    -- `NULL <> wanted` 的结果是 NULL ⇒ 分支不进入 ⇒ **新库上约束根本不会被创建**
    -- （实测确认过这个静默失效）。
    IF current_def IS DISTINCT FROM wanted THEN
        ALTER TABLE rooms DROP CONSTRAINT IF EXISTS ck_rooms_room_id_format;
        EXECUTE format('ALTER TABLE rooms ADD CONSTRAINT ck_rooms_room_id_format'
                       ' CHECK (%s) NOT VALID', ck_expr);
    END IF;
END $$;

-- event_id 格式：两种合法形态
--   * v1/v2：`$<millis>$<base64url>:<server>`
--     （`synapse-common/src/crypto.rs` generate_event_id）
--   * v3+  ：`$` + 43 个 unpadded Base64 字符（32 字节 SHA-256）的 reference hash，
--     **没有** `:server` 后缀（spec room v3 "Event format"；v3 用标准字母表、
--     v4+ 用 URL-safe，见 `synapse-common/src/event_id.rs` compute_event_id）
-- 旧约束只接受第一种形态。U-13 第 2 步把 v3+ 的事件身份切成 reference hash 之后，
-- 任何本地事件（消息/状态/成员/tombstone）的 INSERT 都会撞 23514 check violation，
-- 等于写路径整体不可用 —— 而这件事只在**真 schema** 上才会暴露（纯构造用例看不到），
-- 所以这里必须与 event_id 的实现同批修掉。
-- ⚠️ B4.4：末尾是 `NOT VALID`，全表校验在下述 "P1-2b" 段统一做（同上，不可只改一处）。
-- ⚠️ B4.5：改成"只在定义变化时才重建"；写法与三条理由见 `ck_rooms_room_id_format` 上方说明块。
-- `$` 必须留在字符类里：本地 ID 的 opaque 段自身含一个 `$`
-- （`$<millis>$<base64url>:<server>`），漏掉它会连 v1/v2 的 ID 一起拒掉。
DO $$
DECLARE
    ck_expr text := $chk$event_id ~ '^\$[a-zA-Z0-9._=+$/-]+:[a-zA-Z0-9.-]+$'
                       OR event_id ~ '^\$[a-zA-Z0-9._=+/-]{43}$'$chk$;
    wanted text;
    current_def text;
BEGIN
    CREATE TEMP TABLE _ck_probe_events (event_id text);
    EXECUTE format('ALTER TABLE _ck_probe_events ADD CONSTRAINT %I CHECK (%s)',
                   'ck_events_event_id_format_probe', ck_expr);
    SELECT pg_get_expr(conbin, conrelid) INTO wanted FROM pg_constraint
     WHERE conname = 'ck_events_event_id_format_probe'
       AND conrelid = '_ck_probe_events'::regclass;
    DROP TABLE _ck_probe_events;

    SELECT pg_get_expr(conbin, conrelid) INTO current_def FROM pg_constraint
     WHERE conname = 'ck_events_event_id_format' AND conrelid = 'events'::regclass;

    IF current_def IS DISTINCT FROM wanted THEN
        ALTER TABLE events DROP CONSTRAINT IF EXISTS ck_events_event_id_format;
        EXECUTE format('ALTER TABLE events ADD CONSTRAINT ck_events_event_id_format'
                       ' CHECK (%s) NOT VALID', ck_expr);
    END IF;
END $$;

-- sender 格式（Matrix user_id）
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'ck_events_sender_format' AND conrelid = 'events'::regclass) THEN
        ALTER TABLE events ADD CONSTRAINT ck_events_sender_format
            CHECK (sender IS NULL OR sender ~ '^@[a-zA-Z0-9._=+./-]+:[a-zA-Z0-9.-]+$');
    END IF;
END $$;

-- mxc:// URL 格式（允许 NULL 与空字符串，空串常见于客户端未设置头像/内容时）
DO $$
DECLARE
    rec RECORD;
BEGIN
    -- Same reasoning as the user_id loop above: target schema only, and guard
    -- per-iteration so a table that already carries the constraint is skipped
    -- instead of erroring.
    FOR rec IN
        SELECT table_name, column_name FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND column_name IN ('mxc_url', 'avatar_url', 'content_url')
          AND data_type = 'text'
    LOOP
        IF NOT EXISTS (
            SELECT 1 FROM pg_constraint
            WHERE conname = 'ck_' || rec.table_name || '_mxc_format'
              AND conrelid = rec.table_name::regclass
        ) THEN
            EXECUTE format(
                    'ALTER TABLE %I ADD CONSTRAINT ck_%I_mxc_format
                        CHECK (%I IS NULL OR %I = '''' OR %I ~ ''^mxc://[a-zA-Z0-9.-]+(/[a-zA-Z0-9._~-]+)?$'');',
                    rec.table_name, rec.table_name, rec.column_name, rec.column_name, rec.column_name
                );
        END IF;
    END LOOP;
END $$;

-- ----------------------------------------------------------------------------
-- v11-04: room_summaries.member_count 触发器同步
-- ----------------------------------------------------------------------------

-- 触发器函数
CREATE OR REPLACE FUNCTION sync_room_member_count()
RETURNS TRIGGER AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.membership = 'join' THEN
            UPDATE room_summaries
            SET joined_member_count = joined_member_count + 1,
                member_count = member_count + 1
            WHERE room_id = NEW.room_id;
        ELSIF NEW.membership = 'invite' THEN
            UPDATE room_summaries
            SET invited_member_count = invited_member_count + 1,
                member_count = member_count + 1
            WHERE room_id = NEW.room_id;
        END IF;
        RETURN NEW;
    ELSIF TG_OP = 'DELETE' THEN
        IF OLD.membership = 'join' THEN
            UPDATE room_summaries
            SET joined_member_count = GREATEST(joined_member_count - 1, 0),
                member_count = GREATEST(member_count - 1, 0)
            WHERE room_id = OLD.room_id;
        ELSIF OLD.membership = 'invite' THEN
            UPDATE room_summaries
            SET invited_member_count = GREATEST(invited_member_count - 1, 0),
                member_count = GREATEST(member_count - 1, 0)
            WHERE room_id = OLD.room_id;
        END IF;
        RETURN OLD;
    ELSIF TG_OP = 'UPDATE' AND OLD.membership IS DISTINCT FROM NEW.membership THEN
        -- membership 状态切换
        IF OLD.membership = 'join' AND NEW.membership != 'join' THEN
            UPDATE room_summaries
            SET joined_member_count = GREATEST(joined_member_count - 1, 0),
                member_count = GREATEST(member_count - 1, 0)
            WHERE room_id = NEW.room_id;
        ELSIF OLD.membership != 'join' AND NEW.membership = 'join' THEN
            UPDATE room_summaries
            SET joined_member_count = joined_member_count + 1,
                member_count = member_count + 1
            WHERE room_id = NEW.room_id;
        END IF;
        IF OLD.membership = 'invite' AND NEW.membership != 'invite' THEN
            UPDATE room_summaries
            SET invited_member_count = GREATEST(invited_member_count - 1, 0),
                member_count = GREATEST(member_count - 1, 0)
            WHERE room_id = NEW.room_id;
        ELSIF OLD.membership != 'invite' AND NEW.membership = 'invite' THEN
            UPDATE room_summaries
            SET invited_member_count = invited_member_count + 1,
                member_count = member_count + 1
            WHERE room_id = NEW.room_id;
        END IF;
        RETURN NEW;
    END IF;
    RETURN COALESCE(NEW, OLD);
END;
$$ LANGUAGE plpgsql;

-- 触发器
DROP TRIGGER IF EXISTS trg_sync_member_count ON room_memberships;
CREATE TRIGGER trg_sync_member_count
AFTER INSERT OR UPDATE OR DELETE ON room_memberships
FOR EACH ROW EXECUTE FUNCTION sync_room_member_count();

-- ----------------------------------------------------------------------------
-- v11-10: UNIQUE 约束与显式 UNIQUE INDEX 冗余清理
-- ----------------------------------------------------------------------------

-- v10 中 token_hash 等字段同时有 CONSTRAINT UNIQUE 和 CREATE UNIQUE INDEX
-- 在 v11 中保留 CONSTRAINT（PG 自动建索引），删除显式 INDEX
--
-- 策略：删除所有 uq_* 命名的显式 UNIQUE INDEX（v10 baseline 中 CREATE UNIQUE INDEX 显式定义的）
-- 例外：uq_to_device_txn_msgid 是应用层 to-device 去重依赖（INSERT ... ON CONFLICT
-- (sender_user_id, sender_device_id, message_id)，见增量迁移 20260710120000），
-- 必须保留，否则 record_transaction 报 "no unique constraint matching the ON CONFLICT specification"。
-- 例外：uq_thumbnails_variant 是缩略图索引的业务唯一键，upsert_thumbnail 的
-- ON CONFLICT (media_id, width, height, method, is_animated) 依赖它做仲裁，
-- 同样必须保留，否则报 "no unique or exclusion constraint matching the ON CONFLICT specification"。

DO $$
DECLARE
    idx RECORD;
BEGIN
    FOR idx IN
        SELECT n.nspname AS schema_name, c.relname AS index_name, t.relname AS table_name
        FROM pg_index i
        JOIN pg_class c ON c.oid = i.indexrelid
        JOIN pg_class t ON t.oid = i.indrelid
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE i.indisunique
          AND i.indisprimary = false
          -- 目标 schema，而非硬编码 'public'：本基线也会被应用到
          -- `search_path = <测试 schema>, public` 的克隆里，硬编码会让克隆
          -- 保留 public 已删除的冗余索引（镜像失真）。
          AND n.nspname = current_schema()
          AND c.relname LIKE 'uq_%'
          -- uq_notifications_user_event_unread 同为 ON CONFLICT 仲裁索引：它是**部分**
          -- 唯一索引（WHERE 排除已读行），写不成 UNIQUE 约束，只能是显式索引；本块若把它
          -- 当"冗余 uq_*"删掉，record_room_event_notifications 的 ON CONFLICT 会报 42P10。
          AND c.relname NOT IN (
              'uq_to_device_txn_msgid',
              'uq_thumbnails_variant',
              'uq_notifications_user_event_unread',
              -- WEB-07：SAML 绑定令牌的「每个用户每个 IdP 仅一个未消费绑定」仲裁索引。
              -- 同为**部分**唯一索引（WHERE consumed_at IS NULL），写不成 UNIQUE 约束；
              -- 若被本块删除，upsert_pending_binding 的 ON CONFLICT 会报 42P10。
              'uq_saml_pending_bindings_active'
          )
          -- 排除 CONSTRAINT 创建的索引（它们通常叫 <table>_<col>_key）
          AND NOT EXISTS (
              SELECT 1 FROM pg_constraint con
              WHERE con.conindid = c.oid
          )
    LOOP
        EXECUTE format('DROP INDEX IF EXISTS %I.%I',
            idx.schema_name, idx.index_name);
        RAISE NOTICE 'Dropped redundant UNIQUE INDEX: %.%', idx.schema_name, idx.index_name;
    END LOOP;
END $$;

-- ----------------------------------------------------------------------------
-- v11-06: e2ee_audit_log + message_log TTL cleanup
-- ----------------------------------------------------------------------------
-- 提供幂等的清理函数，应用层或外部 cron 工具可定期调用。
-- 默认 TTL 通过 GUC 变量控制（可在 postgresql.conf 或启动时设置）：
--   synapse.e2ee_audit_log_retention_days   (default 90)
--   synapse.message_log_retention_days      (default 30)
-- 批量 LIMIT 1000 循环避免长事务。
-- ----------------------------------------------------------------------------

-- e2ee_audit_log 清理
CREATE OR REPLACE FUNCTION cleanup_e2ee_audit_log()
RETURNS INTEGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_retention_days INT;
    v_total_deleted INT := 0;
    v_batch_deleted INT;
BEGIN
    -- 读取 GUC，缺失则使用默认值 90
    BEGIN
        v_retention_days := current_setting('synapse.e2ee_audit_log_retention_days', true)::INT;
    EXCEPTION WHEN OTHERS THEN
        v_retention_days := 90;
    END;
    IF v_retention_days IS NULL OR v_retention_days <= 0 THEN
        v_retention_days := 90;
    END IF;

    -- 批量删除，每次 1000 行（基于 created_ts 字段）
    LOOP
        WITH deleted AS (
            DELETE FROM e2ee_audit_log
            WHERE created_ts < (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT - (v_retention_days::BIGINT * 86400000)
            RETURNING 1
        )
        SELECT count(*) INTO v_batch_deleted FROM deleted;
        v_total_deleted := v_total_deleted + v_batch_deleted;
        EXIT WHEN v_batch_deleted = 0;
    END LOOP;

    RETURN v_total_deleted;
END;
$$;

-- message_log 清理（如果表存在）
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM information_schema.tables WHERE table_schema = current_schema() AND table_name='message_log') THEN
        EXECUTE $func$
            CREATE OR REPLACE FUNCTION cleanup_message_log()
            RETURNS INTEGER
            LANGUAGE plpgsql
            AS $body$
            DECLARE
                v_retention_days INT;
                v_total_deleted INT := 0;
                v_batch_deleted INT;
            BEGIN
                BEGIN
                    v_retention_days := current_setting('synapse.message_log_retention_days', true)::INT;
                EXCEPTION WHEN OTHERS THEN
                    v_retention_days := 30;
                END;
                IF v_retention_days IS NULL OR v_retention_days <= 0 THEN
                    v_retention_days := 30;
                END IF;

                LOOP
                    WITH deleted AS (
                        DELETE FROM message_log
                        WHERE created_ts < (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT - (v_retention_days::BIGINT * 86400000)
                        RETURNING 1
                    )
                    SELECT count(*) INTO v_batch_deleted FROM deleted;
                    v_total_deleted := v_total_deleted + v_batch_deleted;
                    EXIT WHEN v_batch_deleted = 0;
                END LOOP;
                RETURN v_total_deleted;
            END;
            $body$;
        $func$;
    END IF;
END $$;

-- 一次性总清理函数（同时清理两张表）
CREATE OR REPLACE FUNCTION cleanup_retention_logs()
RETURNS TABLE(table_name TEXT, rows_deleted INT)
LANGUAGE plpgsql
AS $$
DECLARE
    v_e2ee INT;
    v_msg INT;
    v_msg_exists BOOLEAN;
BEGIN
    v_e2ee := cleanup_e2ee_audit_log();
    RETURN QUERY SELECT 'e2ee_audit_log'::TEXT, v_e2ee;
    SELECT EXISTS(
        SELECT 1 FROM information_schema.tables t
        WHERE t.table_schema = current_schema() AND t.table_name='message_log'
    ) INTO v_msg_exists;
    IF v_msg_exists THEN
        v_msg := cleanup_message_log();
        RETURN QUERY SELECT 'message_log'::TEXT, v_msg;
    END IF;
END;
$$;

-- ----------------------------------------------------------------------------
-- v11-11: 关键索引补齐
-- ----------------------------------------------------------------------------
-- device_lists_changes: 缺少 (user_id, stream_id DESC) 和 (user_id, device_id, stream_id)
-- device_lists_stream:  缺少 (user_id, stream_id DESC)
-- 这些索引对联邦设备列表同步和 device list 更新查询至关重要。
-- ----------------------------------------------------------------------------

-- device_lists_changes: user_id + stream_id 复合查询
CREATE INDEX IF NOT EXISTS idx_device_lists_changes_user_stream
    ON device_lists_changes (user_id, stream_id DESC);

-- device_lists_changes: (user_id, device_id, stream_id) 三列复合（精确匹配查询）
CREATE INDEX IF NOT EXISTS idx_device_lists_changes_user_device_stream
    ON device_lists_changes (user_id, device_id, stream_id DESC)
    WHERE device_id IS NOT NULL;

-- device_lists_stream: user_id + stream_id 查询（查找某用户最新设备变更）
CREATE INDEX IF NOT EXISTS idx_device_lists_stream_user
    ON device_lists_stream (user_id, stream_id DESC);

-- PRF-10: 两张设备列表流表都由 pruning 按 `created_ts < $1` 清理；
-- 上面按 user_id 排序的索引无法服务这个时间范围谓词，缺索引时每轮清理全表扫描。
CREATE INDEX IF NOT EXISTS idx_device_lists_changes_created ON device_lists_changes(created_ts);
CREATE INDEX IF NOT EXISTS idx_device_lists_stream_created ON device_lists_stream(created_ts);


-- ============================================================================
-- 完整性约束与性能索引折入块（append-only，只定义一次，不可删除）
--
-- 内容：
--   - P0-5 完整性约束 / P0-6 热点索引
--   - P1 增量迁移 20260904010000_schema_p1_federation_and_integrity 的 FK/CHECK/索引
--   - P2 增量迁移 20260904020000_schema_p2_data_integrity 的 UQ/CHECK/索引
--   - P3 增量迁移 20260904030000_schema_p3_perf 的索引与 backup_keys 约束
--
-- 这些对象在 baseline 主体中**没有**等价定义，删除本块会让全新库缺 10 个索引与
-- 9 个约束。本块内的 CREATE INDEX CONCURRENTLY 不能在事务内执行，故保留
-- `--no-transaction` 标记。索引清单见 migrations/INDEXES.md。
-- ============================================================================

--no-transaction

-- Migration: 20260904010000_schema_p1_federation_and_integrity.sql
-- Author: DB Schema Audit 2026-09-04
-- Purpose: P1 blocking fixes
--
-- P1-1: device_signatures 0-index federation hotpath
--   /keys/query 热点查询 WHERE user_id = ? AND device_id = ?
--   当前全表扫，在大型 homeserver 上可累积数十万行
--

-- ============================================================
-- P1-1: device_signatures 索引（联邦热点）
-- ============================================================
-- 联邦查询: SELECT * FROM device_signatures WHERE user_id = $1 AND device_id = $2;
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_device_signatures_user_device
    ON device_signatures(user_id, device_id);

-- 签名验证: SELECT * FROM device_signatures WHERE target_user_id = $1 AND target_device_id = $2;
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_device_signatures_target
    ON device_signatures(target_user_id, target_device_id);

-- ============================================================
-- P1-2: room_memberships CHECK 约束
-- ============================================================
-- 注意：PostgreSQL ADD CONSTRAINT 不支持 IF NOT EXISTS
-- 需要先检查是否已存在同名约束
-- 2026-10-01：MSC4267 的 "leave + forget" 会把 membership 置为 'forget'
-- （`synapse-services/src/room/membership/actions.rs::leave_and_forget`
-- → `synapse-storage/src/membership/mod.rs::forget_member`：`SET membership = 'forget'`），
-- 而本约束原先只允许 invite/join/knock/leave/ban ⇒ 每次 forget 都 23514 失败。
-- 用 DROP IF EXISTS + ADD 重建：既让已存在该约束的库（生产库/public）拿到新定义，
-- 又天然按当前 search_path 定位表，不再依赖"全库同名约束"这种非 schema 级判断。
-- ⚠️ B4.5：改成"只在定义变化时才重建"；写法与三条理由见 `ck_rooms_room_id_format` 上方说明块。
DO $$
DECLARE
    ck_expr text := $chk$membership IN ('invite', 'join', 'knock', 'leave', 'ban', 'forget')$chk$;
    wanted text;
    current_def text;
BEGIN
    CREATE TEMP TABLE _ck_probe_memberships (membership text);
    EXECUTE format('ALTER TABLE _ck_probe_memberships ADD CONSTRAINT %I CHECK (%s)',
                   'ck_room_memberships_valid_probe', ck_expr);
    SELECT pg_get_expr(conbin, conrelid) INTO wanted FROM pg_constraint
     WHERE conname = 'ck_room_memberships_valid_probe'
       AND conrelid = '_ck_probe_memberships'::regclass;
    DROP TABLE _ck_probe_memberships;

    SELECT pg_get_expr(conbin, conrelid) INTO current_def FROM pg_constraint
     WHERE conname = 'ck_room_memberships_valid'
       AND conrelid = 'room_memberships'::regclass;

    IF current_def IS DISTINCT FROM wanted THEN
        ALTER TABLE room_memberships DROP CONSTRAINT IF EXISTS ck_room_memberships_valid;
        EXECUTE format('ALTER TABLE room_memberships ADD CONSTRAINT ck_room_memberships_valid'
                       ' CHECK (%s) NOT VALID', ck_expr);
    END IF;
END $$;

-- ============================================================
-- P1-2b: 三条 CHECK 的独立 VALIDATE（B4.4）
-- ============================================================
-- 上面三处（`ck_rooms_room_id_format` / `ck_events_event_id_format` /
-- `ck_room_memberships_valid`）把 `ADD CONSTRAINT … CHECK (…)` 补了 `NOT VALID`，
-- 全表校验**统一移到了本段**。两种写法的锁语义差异：
--
--   - `ADD CONSTRAINT … CHECK (…)`（原写法）
--     ⇒ 持 `AccessExclusiveLock`，时长 = 全表扫描时长（扫描期间**所有**读写都被挡）；
--   - `ADD CONSTRAINT … CHECK (…) NOT VALID`
--     ⇒ 仍持 `AccessExclusiveLock`，但不扫表 ⇒ 时长 ≈ 0；
--   - `ALTER TABLE … VALIDATE CONSTRAINT …`（本段）
--     ⇒ 持 `ShareUpdateExclusiveLock`，时长 = 全表扫描时长（**不挡读写**）。
--
-- 即：扫描量没变，但它不再挡写。`NOT VALID` 只豁免"ADD 那一刻已存在的行"，
-- 之后的新写入照样被 CHECK 拦住（实测：含违规既有行时 ADD 成功，而新增的违规行
-- 仍报 23514）。收益只体现在**带数据的库**上（新建库里两张表是空的、两者等价），
-- 所以这条对"把 baseline 重放到已有库"这条路径才有意义。
--
-- ⚠️ 本段**不能省**：`verify_data_integrity`（`synapse-storage/src/monitoring.rs`）
-- 会对**核心表**上任何 `NOT VALID` 的 CHECK 报 `UnvalidatedConstraint`，而
-- `monitoring::db_tests` 断言该报告恒为 "0 违规 / 100 分" ⇒ 漏了 VALIDATE 会直接
-- 让测试变红。新增 CHECK 时，`ADD … NOT VALID` 与其 VALIDATE 必须成对出现。
-- ⚠️ `VALIDATE` 会**如实失败**（`… check constraint "…" of relation "…" is violated
-- by some row`）——那说明库里存在违反该格式约束的历史数据，应作为真实数据缺陷处理，
-- 不要"改成 NOT VALID 了事"（那只会把约束变成摆设，并被上面那条检查抓出来）。
ALTER TABLE rooms VALIDATE CONSTRAINT ck_rooms_room_id_format;
ALTER TABLE events VALIDATE CONSTRAINT ck_events_event_id_format;
ALTER TABLE room_memberships VALIDATE CONSTRAINT ck_room_memberships_valid;

-- ============================================================
-- STO-34a: event_edges 已删除
-- ============================================================
-- DAG 邻接关系以 `events.prev_events`（JSONB，保真源）为唯一来源；反向查询由
-- `idx_events_prev_events_gin`（GIN）服务。旧库中的 `event_edges` 由文件尾部
-- 「废弃表清理」段的 `DROP TABLE IF EXISTS event_edges` 收敛。
--
-- ============================================================
-- P1-4: events.redacted_by FK（bonus：同一表的 self-referential FK）
-- ============================================================
DO $$
DECLARE
    events_tbl text := format('%I.%I', current_schema(), 'events');
BEGIN
    IF to_regclass(events_tbl) IS NULL THEN
        RAISE NOTICE 'events not present in schema %, skipping P1-4', current_schema();
        RETURN;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint
                   WHERE conname = 'fk_events_redacted_by' AND conrelid = to_regclass(events_tbl)) THEN
        EXECUTE format(
            'ALTER TABLE %s ADD CONSTRAINT fk_events_redacted_by '
            'FOREIGN KEY (redacted_by) REFERENCES %I.events(event_id) ON DELETE SET NULL',
            events_tbl,
            current_schema()
        );
    END IF;
END $$;
-- Migration: 20260904020000_schema_p2_data_integrity.sql
-- Author: DB Schema Audit 2026-09-04
-- Purpose: P2 medium-priority data integrity fixes
--
-- P2-1: device_keys UQ 补 algorithm
--   Spec §10.2: key_id 格式 <algorithm>:<key_id>，UQ 漏 algorithm 会冲突
--
-- P2-2: e2ee_audit_log 补 device/room/event 索引
--   审计查询: 设备/房间/事件维度的 audit log 检索
--
-- P2-3: cross_signing_keys FK VALIDATE
--   增量迁移时用 NOT VALID 跳过历史数据校验，生产低峰期补做
--
-- P2-4: events.depth / state_key 缺约束
--   depth 应 >= 0；state_key is NULL 仅非 state event

-- ============================================================
-- P2-1: device_keys UQ 补 algorithm
-- ============================================================
-- 注意：此 ALTER 需要重写整表（添加新的 UQ 约束）
-- 在生产部署前需要先验证无重复数据
DO $$
DECLARE
    dup_count BIGINT;
BEGIN
    -- 检查是否有重复数据会被新 UQ 阻止
    SELECT COUNT(*) INTO dup_count
    FROM (
        SELECT user_id, device_id, algorithm, key_id, COUNT(*)
        FROM device_keys
        GROUP BY user_id, device_id, algorithm, key_id
        HAVING COUNT(*) > 1
    ) sub;
    IF dup_count = 0 THEN
        -- 旧 UQ 仍然保留（向后兼容），新 UQ 叠加
        IF NOT EXISTS (
            SELECT 1 FROM pg_constraint WHERE conname = 'uq_device_keys_user_device_algorithm_keyid'
              AND conrelid = 'device_keys'::regclass
        ) THEN
            ALTER TABLE device_keys
                ADD CONSTRAINT uq_device_keys_user_device_algorithm_keyid
                UNIQUE (user_id, device_id, algorithm, key_id);
        END IF;
    ELSE
        RAISE WARNING 'device_keys has % duplicate rows for new UQ constraint, skipping', dup_count;
    END IF;
END $$;

-- ============================================================
-- P2-2: e2ee_audit_log 索引
-- ============================================================
-- 设备维度查询: WHERE device_id = ?
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_e2ee_audit_log_device
    ON e2ee_audit_log(device_id) WHERE device_id IS NOT NULL;

-- 房间维度查询: WHERE room_id = ? AND event_id = ?
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_e2ee_audit_log_room_event
    ON e2ee_audit_log(room_id, event_id)
    WHERE room_id IS NOT NULL AND event_id IS NOT NULL;

-- ============================================================
-- P2-3: cross_signing_keys FK VALIDATE
-- ============================================================
-- 生产部署后独立运行（耗时但仅持有 ShareUpdateExclusiveLock）
--
-- ⚠️ 2026-10-15 修正：本块原先查/校验的是 **旧名** `fk_cross_signing_keys_user`，
-- 而本文件创建的实际是 `fk_cross_signing_keys_user_id`（见上面的 DO 块）⇒
-- `IF EXISTS` 永不成立、**整块是死代码**（由 `scripts/report_orphan_db_objects.py`
-- 的"VALIDATE 引用了从未创建的名字"一节测出）。实测库里该外键本就是 VALIDATED
-- （创建语句没写 `NOT VALID`），故修正后仍是 no-op —— 这是**纯一致性清理**，
-- 但保留了防御性：若某个老库上它是 `NOT VALID`，现在会真的被校验。
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'fk_cross_signing_keys_user_id'
        AND conrelid = 'cross_signing_keys'::regclass
        AND NOT convalidated
    ) THEN
        ALTER TABLE cross_signing_keys VALIDATE CONSTRAINT fk_cross_signing_keys_user_id;
    END IF;
END $$;

-- ============================================================
-- P2-4: events 表约束补强
-- ============================================================
-- depth >= 0 检查（事件深度为负数无意义）
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'ck_events_depth_nonneg'
          AND conrelid = 'events'::regclass
    ) THEN
        ALTER TABLE events
            ADD CONSTRAINT ck_events_depth_nonneg
            CHECK (depth IS NULL OR depth >= 0);
    END IF;
END $$;

-- events.not_before 时间约束
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'ck_events_not_before_nonneg'
          AND conrelid = 'events'::regclass
    ) THEN
        ALTER TABLE events
            ADD CONSTRAINT ck_events_not_before_nonneg
            CHECK (not_before IS NULL OR not_before >= 0);
    END IF;
END $$;
-- Migration: 20260904030000_schema_p3_perf.sql
-- Author: DB Schema Audit 2026-09-04
-- Purpose: P3 performance optimizations
--
-- P3-1: push_notification_queue 热点查询索引
--   推送 worker 取出待发通知：按 user_id + priority + created_ts
--   调度重试：按 next_attempt_at
--
-- P3-2: federation_queue 发送顺序索引
--   发送队列按 destination 先进先出
--   重试策略：status + retry_count + created_ts
--
-- P3-3: backup_keys 约束
--   缺 (backup_id, room_id, session_id) UNIQUE
--   缺 room_id FK

-- ============================================================
-- P3-1: push_notification_queue 索引
-- ============================================================
-- 推送 worker 取待发通知
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_push_queue_user_pending
    ON push_notification_queue(user_id, priority DESC, created_ts)
    WHERE is_processed = FALSE AND status = 'pending';

-- 调度重试
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_push_queue_retry
    ON push_notification_queue(next_attempt_at)
    WHERE is_processed = FALSE AND status = 'retry';

-- STO-11: 推送 worker 的实际热查询（`get_pending_notifications`）是
--   WHERE status = 'pending' AND next_attempt_at <= $1
--   ORDER BY priority DESC, created_ts ASC LIMIT $2 FOR UPDATE SKIP LOCKED
-- 它不按 user_id 过滤，因此上面的 idx_push_queue_user_pending 用不上；而
-- idx_push_queue_retry 的谓词 status = 'retry' 与代码实际写入的状态字面量
-- （仅 'pending' / 'sent' / 'failed'，失败重排仍回到 'pending' 并推迟
-- next_attempt_at）不一致，故从未命中。这里按真实过滤/排序建一条部分索引，
-- 并带出 next_attempt_at 以便仅索引扫描时直接过滤到期时间。
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_push_queue_pending_claim
    ON push_notification_queue(priority DESC, created_ts ASC, next_attempt_at)
    WHERE status = 'pending';

-- ============================================================
-- P3-2: federation_queue 索引
-- ============================================================
-- 按 destination 先进先出

-- 重试策略
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_federation_queue_retry
    ON federation_queue(destination, status, retry_count, created_ts)
    WHERE status = 'pending';

-- ============================================================
-- P3-3: backup_keys 约束
-- ============================================================
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'uq_backup_keys_room_session'
          AND conrelid = 'backup_keys'::regclass
    ) THEN
        ALTER TABLE backup_keys
            ADD CONSTRAINT uq_backup_keys_room_session
            UNIQUE (backup_id, room_id, session_id);
    END IF;
END $$;

-- 表名用 current_schema() 显式限定，不依赖 search_path：public 中若残留同名
-- 表（rooms 由 `CREATE TABLE IF NOT EXISTS` 创建，可能被静默跳过），未限定的
-- REFERENCES 会绑定到 public 副本。事故背景见
-- 20260831070000_room_summary_members_fk_not_deferred.sql 头部。
DO $$
DECLARE
    backup_keys_tbl text := format('%I.%I', current_schema(), 'backup_keys');
BEGIN
    IF to_regclass(backup_keys_tbl) IS NULL OR to_regclass(format('%I.%I', current_schema(), 'rooms')) IS NULL THEN
        RAISE NOTICE 'backup_keys/rooms not present in schema %, skipping P3 FK', current_schema();
        RETURN;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_constraint
                   WHERE conname = 'fk_backup_keys_room' AND conrelid = to_regclass(backup_keys_tbl)) THEN
        EXECUTE format(
            'ALTER TABLE %s ADD CONSTRAINT fk_backup_keys_room '
            'FOREIGN KEY (room_id) REFERENCES %I.rooms(room_id) ON DELETE CASCADE',
            backup_keys_tbl,
            current_schema()
        );
    END IF;
END $$;

-- ============================================================
-- P3-4: rooms.is_federated 索引
-- ============================================================
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_rooms_federated
    ON rooms(is_federated) WHERE is_federated = TRUE;

-- ============================================================
-- 2026-09-17 DB review 优先级 4：为缺前导索引的外键列补索引
-- 无索引时，父行删除/更新会让 PG 扫子表找引用行（级联删除退化为全表扫）。
-- 见 docs/audit/DB_REVIEW_2026-09-17.md §4。
-- ============================================================
CREATE INDEX IF NOT EXISTS idx_blocked_users_blocked_id ON blocked_users(blocked_id);
CREATE INDEX IF NOT EXISTS idx_friend_categories_user_id ON friend_categories(user_id);
CREATE INDEX IF NOT EXISTS idx_friends_friend_id ON friends(friend_id);
CREATE INDEX IF NOT EXISTS idx_presence_subscriptions_target_id ON presence_subscriptions(target_id);
CREATE INDEX IF NOT EXISTS idx_qr_login_transactions_user_id ON qr_login_transactions(user_id);
CREATE INDEX IF NOT EXISTS idx_room_summary_update_queue_room_id ON room_summary_update_queue(room_id);
CREATE INDEX IF NOT EXISTS idx_scheduled_notifications_notification_id ON scheduled_notifications(notification_id);
CREATE INDEX IF NOT EXISTS idx_secure_backup_session_keys_backup_id ON secure_backup_session_keys(backup_id);
CREATE INDEX IF NOT EXISTS idx_server_notices_user_id ON server_notices(user_id);
CREATE INDEX IF NOT EXISTS idx_user_directory_room_id ON user_directory(room_id);
CREATE INDEX IF NOT EXISTS idx_user_notification_status_notification_id ON user_notification_status(notification_id);
CREATE INDEX IF NOT EXISTS idx_widget_permissions_user_id ON widget_permissions(user_id);
CREATE INDEX IF NOT EXISTS idx_widget_sessions_user_id ON widget_sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_widget_sessions_widget_id ON widget_sessions(widget_id);
CREATE INDEX IF NOT EXISTS idx_widgets_user_id ON widgets(user_id);

-- `events.redacted_by` 是自引用外键（→ events.event_id, ON DELETE SET NULL）：
-- 无索引时删除一条事件要全表扫 events 找 `redacted_by = ?`。绝大多数行为 NULL，
-- 故用部分索引（与既有 idx_events_redacts 同构），避免在 21 个索引之上再加一棵全量 btree。
CREATE INDEX IF NOT EXISTS idx_events_redacted_by ON events(redacted_by) WHERE redacted_by IS NOT NULL;

-- STO-34a：`events.prev_events` 是 DAG 的保真源（含原始数组顺序）。反向查询
-- （`prev_events @> jsonb_build_array($1)`）由这条 GIN 索引服务；它取代了被删除的
-- `event_edges` 关系表与 `idx_event_edges_prev*`。
CREATE INDEX IF NOT EXISTS idx_events_prev_events_gin ON events USING GIN (prev_events jsonb_path_ops);

-- 2026-10-14: MSC/上游 20273 —— appservice 的 `url` 允许为 NULL（"无推送端点"）。
--
-- 上面的 `CREATE TABLE IF NOT EXISTS application_services` 只对**新库**生效；
-- 存量库的表已经存在，`IF NOT EXISTS` 是 no-op，因此必须由这条幂等 ALTER 摘掉约束
-- （与 `ALTER TABLE e2ee_audit_log ALTER COLUMN device_id DROP NOT NULL` 同构）。
ALTER TABLE application_services ALTER COLUMN url DROP NOT NULL;

-- 2026-10-14: MSC4354 / 上游 changelog 20324 —— sticky 置顶需要**过期**语义。
--
-- 上面的 `CREATE TABLE IF NOT EXISTS room_sticky_events` 只对**新库**生效；
-- 存量库的表已存在，`IF NOT EXISTS` 是 no-op，因此新列必须由幂等 ALTER 补上
-- （与上面的 `application_services.url` 同构）。
ALTER TABLE room_sticky_events ADD COLUMN IF NOT EXISTS sticky_duration_ms BIGINT;
ALTER TABLE room_sticky_events ADD COLUMN IF NOT EXISTS expires_at BIGINT;

-- 存量行：`sticky_duration_ms` / `expires_at` 都是 NULL ⇒ 永不过期，语义与改动前一致。
-- 约束用 `NOT VALID` 添加：存量行必然满足（两列同为 NULL），但显式声明避免
-- 在大表上做一次全量校验扫描。
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'ck_room_sticky_events_expiry_pair'
    ) THEN
        ALTER TABLE room_sticky_events
            ADD CONSTRAINT ck_room_sticky_events_expiry_pair
            CHECK ((sticky_duration_ms IS NULL) = (expires_at IS NULL)) NOT VALID;
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'ck_room_sticky_events_duration_positive'
    ) THEN
        ALTER TABLE room_sticky_events
            ADD CONSTRAINT ck_room_sticky_events_duration_positive
            CHECK (sticky_duration_ms IS NULL OR sticky_duration_ms > 0) NOT VALID;
    END IF;
END $$;

-- 过期扫描只关心「仍是置顶且带失效时刻」的行，用部分索引避免在既有
-- `idx_room_sticky_events_user_sticky` 之上再加一棵全量 btree。
CREATE INDEX IF NOT EXISTS idx_room_sticky_events_expires_at
    ON room_sticky_events(expires_at) WHERE is_sticky AND expires_at IS NOT NULL;

-- 2026-10-29（UG-7 联邦置顶）：摘掉 `room_sticky_events.user_id` → `users.user_id` 的外键。
--
-- 上面的 `CREATE TABLE IF NOT EXISTS room_sticky_events` 只对**新库**生效；存量库/测试
-- 模板里的旧外键必须由幂等 DROP 摘掉（与 `application_services.url`、上面两条 `ck_*`
-- 同构），否则远端 EDU 落库仍是外键违约。
--
-- 为什么移除：远端置顶以 **origin 服务器名**（裸 server name）作 `user_id` 写房级行，
-- 该值不在 `users` 表里；旧外键让 `handle_sticky_event_edu` 的每次写入都失败
-- （`synapse-web/src/federation/edu.rs`），远端置顶因此从未落库。
-- 代价与补偿：删用户不再由外键级联清理其置顶行 ⇒ `UserStorage::delete_user` 在同一
-- 事务里显式 `DELETE FROM room_sticky_events WHERE user_id = $1`。房级行随房间删除，
-- 由 `fk_room_sticky_events_room` 照常级联。
ALTER TABLE room_sticky_events DROP CONSTRAINT IF EXISTS fk_room_sticky_events_user;

-- 同一张表还有**第二道**闸门：上面 v11-02 的 `ck_%I_user_id_format` DO 循环按
-- 「所有 text `user_id` 都是 Matrix id」统一生成 `ck_room_sticky_events_user_id_format`，
-- 裸 server name（房级行）会被判 23514 直接拒绝 —— 与刚摘掉的外键是同一病症。
-- 这里按表覆盖（DROP + 重声明），放宽为「Matrix 用户 id **或** 裸 server name」：
-- 两支互斥（用户 id 以 `@` 开头，server name 的字符类不含 `@`），且都非空 ⇒ 空串仍被拒。
-- 不加 `NOT VALID`：新约束比旧约束更宽松，存量行必然满足，无需全表校验之外的特权。
ALTER TABLE room_sticky_events DROP CONSTRAINT IF EXISTS ck_room_sticky_events_user_id_format;
ALTER TABLE room_sticky_events ADD CONSTRAINT ck_room_sticky_events_user_id_format
    CHECK (user_id ~ '^@[a-zA-Z0-9._=+./-]+:[a-zA-Z0-9.-]+$' OR user_id ~ '^[a-zA-Z0-9.-]+$');

-- 2026-10-29（UG-7 catch-up #20165 / #20233）：存量库补 `revision` 与补发游标表。
--
-- 上面的 `CREATE TABLE IF NOT EXISTS room_sticky_events` 只对**新库**生效；存量库已存在，
-- 因此新列必须由幂等 ALTER 补上（与 `sticky_duration_ms` / `expires_at` 同构）。
-- 分四步是为了不重写表：加可空列 → 回填 → 建默认 → 收紧 NOT NULL。
CREATE SEQUENCE IF NOT EXISTS room_sticky_events_revision_seq;
ALTER TABLE room_sticky_events ADD COLUMN IF NOT EXISTS revision BIGINT;
UPDATE room_sticky_events
   SET revision = nextval('room_sticky_events_revision_seq')
 WHERE revision IS NULL;
ALTER TABLE room_sticky_events ALTER COLUMN revision SET DEFAULT nextval('room_sticky_events_revision_seq');
ALTER TABLE room_sticky_events ALTER COLUMN revision SET NOT NULL;

-- 游标表 `room_sticky_event_destinations` 是**整张新表**，上面的
-- `CREATE TABLE IF NOT EXISTS` 对新库与存量库都会执行 ⇒ 不需要在这里重复建表
-- （重复写两份定义只会让两边漂移）。

-- 补发扫描 = `WHERE room_id = $1 AND revision > $2 ORDER BY revision`，走复合索引。
CREATE INDEX IF NOT EXISTS idx_room_sticky_events_room_revision
    ON room_sticky_events(room_id, revision);

-- ============================================================
-- 废弃表清理：让老库与新库收敛（2026-10-15，方案 B5.3）
-- ============================================================
-- 为什么要有这一段（本基线此前 `DROP TABLE` 计数 = 0）：
--   基线是 **create-only + `IF NOT EXISTS`**。"曾经创建、后来从基线移除"的表在
--   **老库上永久残留**、在**全新库上不存在** ⇒ 同一个版本号、两种库形态
--   （既有门禁 `check_schema_table_coverage.py` 只做「代码 → 基线」方向，看不见这个）。
--
-- 实测残留（2026-10-15，dev 栈真实库；均 **0 行**、代码侧**零引用**，全仓只剩注释记录）：
--   | 表 | 行 | 列 | 索引 | 代码侧记录 |
--   |---|---|---|---|---|
--   | `device_lists_outbound_pokes` | 0 | 5 | 4 | 注释：已按铁律 1 整表删除（2026-10-03） |
--   | `room_state_events`           | 0 | 7 | 2 | D-100（该表没有读者，`copy_room_state` 是唯一写入者） |
--   | `leak_alerts`                 | 0 | 10 | 4 | 零引用 |
--   | `push_devices`                | 0 | 14 | 3 | 零引用（代码实际使用单数表 `push_device`） |
--   | `event_edges`                 | - | 3 | 2 | STO-34a（与 `events.prev_events` 重复；DAG 改以 JSONB 为唯一来源） |
--
-- 删除前取证（唯一恢复路径，落在**仓库之外**）：
--   `…/hu_ts/backups/pre-drop-evidence-2026-10-15/<表名>.dump`（`pg_dump -Fc`，逐表）
--   ＋ 同目录 `SNAPSHOT.txt`（行/列/索引数）
--   ＋ 当次全量备份 `synapse_pg_20261015_161059.dump`（17MB，`pg_restore --list` 1990 条目通过）。
--
-- 语义：对**已有库**是幂等清理；对**全新库**是无害 no-op（表从未存在）。
-- 已实测**无需 `CASCADE`**（无外部外键指向它们；事务内 DROP + ROLLBACK 演练通过）。
-- 生效方式：基线按 checksum 变更整体重放（`db_migrate.sh` / Rust `database_initializer`）。
DROP TABLE IF EXISTS device_lists_outbound_pokes;
DROP TABLE IF EXISTS room_state_events;
DROP TABLE IF EXISTS leak_alerts;
DROP TABLE IF EXISTS push_devices;
-- STO-34a：`event_edges` 只覆盖 prev、无 auth 边，且无 ordinal ⇒ 无法保真重建
-- `events.prev_events` 的顺序。删除关系表，DAG 以 JSONB 为唯一来源。
DROP TABLE IF EXISTS event_edges;

-- ------------------------------------------------------------
-- 账本表（schema_migrations）的口径收敛（2026-10-15，方案 B5.4）
-- ------------------------------------------------------------
-- 这张表有**四个**定义方：本基线 ＋ `docker/db_migrate.sh` ＋
-- `docker/deploy/scripts/init-db.sql` ＋ `synapse-services/src/database_initializer/mod.rs`。
-- 而**引导路径必然先建它**（迁移器要先有账本表才能记录迁移）⇒ `CREATE TABLE IF NOT EXISTS`
-- 让"引导那份"赢，本基线的定义在实践上**从不生效** —— 这正是它的四处不一致长期无人发现的原因。
-- 实测到的两条漂移及处置：
--
-- ① **冗余索引**：`uq_schema_migrations_version UNIQUE (version)` 已经提供 (version) 上的唯一
--    btree，而早期引导又额外建了一棵同列的 `idx_schema_migrations_version`（纯重复：双倍写放大
--    ＋双倍空间）。更糟的是三处引导对它的定义还不一致 —— `db_migrate.sh` 建的是 **UNIQUE**、
--    另两处建非唯一 ⇒ `IF NOT EXISTS` 下**谁先跑谁赢**，同一版本号在不同机器上得到不同语义。
--    三方已统一为"不建"，老库在此收敛（判据：该索引在 `uq_..._version` 之上不提供任何新能力）。
DROP INDEX IF EXISTS idx_schema_migrations_version;
--
-- ② **PK 命名**：本基线声明 `pk_schema_migrations`，而三处引导此前写内联 `PRIMARY KEY`
--    ⇒ 实际名字由 PostgreSQL 自动生成为 `schema_migrations_pkey`（列相同、名字不同）。
--    三方已改为命名式，这里把老库收敛。幂等：已命名时 `IF EXISTS` 不成立。
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'schema_migrations_pkey'
        AND conrelid = 'schema_migrations'::regclass
    ) THEN
        ALTER TABLE schema_migrations
            RENAME CONSTRAINT schema_migrations_pkey TO pk_schema_migrations;
    END IF;
END $$;

-- ============================================================
-- I-01: `room_summary_members` 投影回填（2026-10-18）
-- ============================================================
-- 背景：join / leave / kick / ban 长期只写权威表 `room_memberships`，从未同步
-- 投影表 `room_summary_members`，导致 `/summaries` 的可见性与真实成员状态双向
-- 漂移（离开者仍可见、加入者不可见）。服务层现在已在同一事务内维护投影；
-- 本段修复**存量**漂移，幂等，可随基线重放反复执行。
--
-- 三段必须是三条独立语句：同一条 WITH 里的数据修改 CTE 共享同一快照，
-- 后续聚合看不到前面的 INSERT / DELETE。
-- ① 补齐缺失的 join / invite 投影行
INSERT INTO room_summary_members (
    room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
)
SELECT
    m.room_id,
    m.user_id,
    m.display_name,
    m.avatar_url,
    m.membership,
    FALSE,
    CASE WHEN m.membership = 'join' THEN m.joined_ts ELSE m.invited_ts END,
    (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT,
    COALESCE(m.joined_ts, m.invited_ts, m.updated_ts, (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT)
FROM room_memberships m
WHERE m.membership IN ('join', 'invite')
ON CONFLICT (room_id, user_id) DO NOTHING;

-- ② 删除真实状态不是 join / invite 的投影行（leave / ban / knock / 已无成员记录）
DELETE FROM room_summary_members rsm
WHERE NOT EXISTS (
    SELECT 1
    FROM room_memberships m
    WHERE m.room_id = rsm.room_id
      AND m.user_id = rsm.user_id
      AND m.membership IN ('join', 'invite')
);

-- ③ 重算聚合计数；只更新实际漂移的房间，避免无谓写放大。
UPDATE room_summaries rs
SET
    member_count = counts.member_count,
    joined_member_count = counts.joined_member_count,
    invited_member_count = counts.invited_member_count,
    updated_ts = (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT
FROM (
    SELECT
        rs2.room_id,
        COALESCE(agg.member_count, 0)::BIGINT AS member_count,
        COALESCE(agg.joined_member_count, 0)::BIGINT AS joined_member_count,
        COALESCE(agg.invited_member_count, 0)::BIGINT AS invited_member_count
    FROM room_summaries rs2
    LEFT JOIN (
        SELECT
            room_id,
            COUNT(*)::BIGINT AS member_count,
            COUNT(*) FILTER (WHERE membership = 'join')::BIGINT AS joined_member_count,
            COUNT(*) FILTER (WHERE membership = 'invite')::BIGINT AS invited_member_count
        FROM room_summary_members
        GROUP BY room_id
    ) agg ON agg.room_id = rs2.room_id
) AS counts
WHERE rs.room_id = counts.room_id
  AND (
      rs.member_count IS DISTINCT FROM counts.member_count
      OR rs.joined_member_count IS DISTINCT FROM counts.joined_member_count
      OR rs.invited_member_count IS DISTINCT FROM counts.invited_member_count
  );

-- 2026-10-21: B-34 —— `PUT /_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}`
-- 的 `before` / `after` 查询参数要求规则在**同类内**有可变次序。
--
-- 上面的 `CREATE TABLE IF NOT EXISTS push_rules` 只对**新库**生效；存量库的表已存在，
-- `IF NOT EXISTS` 是 no-op，因此新列必须由幂等 ALTER 补上。
-- 默认 `0` 使存量行全部落在同一次序，读路径 `ORDER BY priority ASC, rule_id ASC`
-- 退化为改动前的 `ORDER BY rule_id ASC`：升级不改变任何可见次序。
ALTER TABLE push_rules ADD COLUMN IF NOT EXISTS priority BIGINT NOT NULL DEFAULT 0;

-- 读路径与写路径（`FOR UPDATE` 快照）都按键 `(user_id, scope, kind)` 再按 priority
-- 取整组，故补一条覆盖索引，避免每写一条规则都回表排序整张 `push_rules`。
CREATE INDEX IF NOT EXISTS idx_push_rules_user_scope_kind_priority
    ON push_rules(user_id, scope, kind, priority, rule_id);

-- 2026-10-21: 全文检索改为物化的 `event_search`（对齐上游 Synapse）。
--
-- 改动前搜索直接对 `events.content`（jsonb）求 `to_tsvector`，索引 `events_fts_idx`
-- 用同一表达式，所以**查询走得了索引**；问题在别处：
--   1) `to_tsvector(regconfig, jsonb)` 会把 content 里**所有**字符串值都切成词元
--      （`msgtype` 的值 `m.text`、`format`、`url` 等），搜 "m.text" 会命中全部文本消息；
--   2) 该索引由 `SearchService` 在**启动时** `CREATE INDEX CONCURRENTLY` 创建，不在迁移里
--      ⇒ 测试库 / CI / 任何未走 wiring 的环境根本没有索引。实测 2026-10-21：
--      `synapse_test.events` 上 377 个索引里没有 `events_fts_idx`。
--
-- `event_search` 只物化三个**语义字段**（`content.body` / `content.topic` /
-- `content.name`），与上游 `event_search(event_id, room_id, key, vector,
-- stream_ordering, origin_server_ts)` 同构；`key` 记住字段来源，为将来按字段搜索与
-- 多语言（`lang` 列）留位置。
--
-- 写入由**触发器**维护而不是应用层：`INSERT INTO events` 在生产代码里分散在 11 处
-- （`event/create.rs` ×3、`room/mod.rs` ×2、`federation`、`state_groups`、`retention`、
-- `voice`、`sticky_event`、`monitoring`），应用层写必漏；触发器对测试里直接
-- `INSERT INTO events` 同样生效。
CREATE TABLE IF NOT EXISTS event_search (
    event_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    key TEXT NOT NULL,
    vector tsvector NOT NULL,
    stream_ordering BIGINT NOT NULL,
    origin_server_ts BIGINT NOT NULL,
    CONSTRAINT pk_event_search PRIMARY KEY (event_id, key),
    -- 删房间 / 删事件时随 `events` 一起清理，因此不需要 DELETE 触发器。
    CONSTRAINT fk_event_search_event FOREIGN KEY (event_id) REFERENCES events(event_id) ON DELETE CASCADE
);

COMMENT ON TABLE event_search IS
    '物化的全文检索索引；由 sync_event_search 触发器从 events 维护，只索引 content.body/topic/name';

-- 一个函数服务 INSERT 与 UPDATE：先删后插天然覆盖「内容被改 / 被 redact」两种情况，
-- 不满足条件时只剩删除，语义正确。
CREATE OR REPLACE FUNCTION sync_event_search() RETURNS TRIGGER AS $$
BEGIN
    DELETE FROM event_search WHERE event_id = NEW.event_id;
    IF NOT COALESCE(NEW.is_redacted, FALSE) AND COALESCE(NEW.stream_ordering, 0) > 0 THEN
        INSERT INTO event_search (event_id, room_id, key, vector, stream_ordering, origin_server_ts)
        SELECT NEW.event_id, NEW.room_id, src.field,
               to_tsvector('english', src.value),
               COALESCE(NEW.stream_ordering, 0), COALESCE(NEW.origin_server_ts, 0)
        FROM (VALUES
            ('content.body',  NEW.content->>'body'),
            ('content.topic', NEW.content->>'topic'),
            ('content.name',  NEW.content->>'name')
        ) AS src(field, value)
        WHERE src.value IS NOT NULL AND btrim(src.value) <> '';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- `WHEN` 让不相关的事件类型根本不进函数体（每次 INSERT 都进 plpgsql 是有成本的）。
DROP TRIGGER IF EXISTS trg_event_search_insert ON events;
CREATE TRIGGER trg_event_search_insert
    AFTER INSERT ON events
    FOR EACH ROW
    WHEN (NEW.event_type IN ('m.room.message', 'm.room.name', 'm.room.topic'))
    EXECUTE FUNCTION sync_event_search();

-- UPDATE 只在这几个字段真的变了时才跑：`status` / `processed_at` 这类高频更新不触发。
DROP TRIGGER IF EXISTS trg_event_search_update ON events;
CREATE TRIGGER trg_event_search_update
    AFTER UPDATE ON events
    FOR EACH ROW
    WHEN (OLD.content IS DISTINCT FROM NEW.content
          OR OLD.is_redacted IS DISTINCT FROM NEW.is_redacted
          OR OLD.event_type IS DISTINCT FROM NEW.event_type)
    EXECUTE FUNCTION sync_event_search();

CREATE INDEX IF NOT EXISTS event_search_fts_idx ON event_search USING GIN (vector);
CREATE INDEX IF NOT EXISTS idx_event_search_room_stream ON event_search(room_id, stream_ordering);

-- 存量库 backfill（新库为空，此语句是 no-op，故放在基线里也安全）：
-- 幂等，可重复执行；大表建议在低峰期单独跑，避免长事务。
INSERT INTO event_search (event_id, room_id, key, vector, stream_ordering, origin_server_ts)
SELECT e.event_id, e.room_id, src.field,
       to_tsvector('english', src.value),
       COALESCE(e.stream_ordering, 0), COALESCE(e.origin_server_ts, 0)
FROM events e
CROSS JOIN LATERAL (VALUES
    ('content.body',  e.content->>'body'),
    ('content.topic', e.content->>'topic'),
    ('content.name',  e.content->>'name')
) AS src(field, value)
WHERE e.event_type IN ('m.room.message', 'm.room.name', 'm.room.topic')
  AND NOT COALESCE(e.is_redacted, FALSE)
  AND COALESCE(e.stream_ordering, 0) > 0
  AND src.value IS NOT NULL AND btrim(src.value) <> ''
ON CONFLICT (event_id, key) DO NOTHING;

-- ============================================================
-- C-6 收尾：`room_tags` → `m.tag` 账户数据 回填（2026-10-25）
-- ============================================================
-- 背景：2026-10-25 之前 `PUT/DELETE /user/{uid}/rooms/{rid}/tags/{tag}` 只写
-- `room_tags` 表，而 `/sync` 的房间账号数据来自 `room_account_data` ⇒ 历史标签
-- **从未到达客户端**（SDK 侧实测，见 `artifacts/sdk-audit-and-plan-2026-10-20.md` 的 C-6）。
--
-- 服务层现在双写（`m.tag` 为准，`room_tags` 仅作跨房索引）并保留回退读；本段把
-- **存量** `room_tags` 行投影成缺失的 `m.tag` 账户数据，让历史标签不必依赖回退路径
-- 也能被 `/sync` 带到客户端。
--
-- 幂等性：
--   * `NOT EXISTS` 保证「已有 `m.tag` 行」的房间一律不动 —— 包括用户删空标签后
--     留下的 `{"tags":{}}`（服务层删空时会直接删掉该行，见 `write_tag_map`）；
--   * `ON CONFLICT (user_id, room_id, data_type) DO NOTHING` 兜住并发与重放。
-- 重放代价：`room_tags` 一次 anti-join（探测走唯一索引
-- `uq_room_account_data_user_room_type`），首次之后即为 no-op。
--
-- `order_value` 为 NULL 的存量行按 `0` 落库，与改动前回退读的
-- `order.unwrap_or(0.0)` 一致 —— 升级不改变任何可见标签次序。
INSERT INTO room_account_data (user_id, room_id, data_type, data, created_ts, updated_ts)
SELECT
    rt.user_id,
    rt.room_id,
    'm.tag',
    jsonb_build_object(
        'tags',
        jsonb_object_agg(rt.tag, jsonb_build_object('order', COALESCE(rt.order_value, 0)))
    ),
    MIN(rt.created_ts),
    (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT
FROM room_tags rt
WHERE NOT EXISTS (
    SELECT 1
    FROM room_account_data rad
    WHERE rad.user_id = rt.user_id
      AND rad.room_id = rt.room_id
      AND rad.data_type = 'm.tag'
)
GROUP BY rt.user_id, rt.room_id
ON CONFLICT (user_id, room_id, data_type) DO NOTHING;

CREATE TABLE IF NOT EXISTS burn_events (
    event_id    TEXT PRIMARY KEY,
    room_id     TEXT NOT NULL,
    sender      TEXT NOT NULL,
    ttl_ms      BIGINT NOT NULL,
    state       TEXT NOT NULL DEFAULT 'sent',
    created_at  BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_burn_events_state_created
    ON burn_events (state, created_at);

CREATE TABLE IF NOT EXISTS burn_event_media (
    event_id      TEXT NOT NULL,
    media_url     TEXT NOT NULL,
    thumbnail_url TEXT,
    uploader      TEXT NOT NULL,
    created_at    BIGINT NOT NULL,
    PRIMARY KEY (event_id, media_url)
);
CREATE INDEX IF NOT EXISTS idx_burn_media_url ON burn_event_media (media_url);

CREATE TABLE IF NOT EXISTS burn_redaction_jobs (
    id          BIGSERIAL PRIMARY KEY,
    event_id    TEXT NOT NULL UNIQUE,
    room_id     TEXT NOT NULL,
    sender      TEXT NOT NULL,
    due_ts      BIGINT NOT NULL,
    retry_count INT NOT NULL DEFAULT 0,
    last_error  TEXT,
    state       TEXT NOT NULL DEFAULT 'queued',
    created_at  BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_burn_redaction_jobs_due
    ON burn_redaction_jobs (state, due_ts);

-- SEC-02: 管理员 per-user TOTP 密钥 + 单次使用（防重放）计数。
--
-- 为什么不建独立表：密钥与账号是 1:1，且校验路径在每次管理请求上都会读它；
-- 放 `users` 列可以省掉一次 JOIN，也避免多一张表的生命周期治理。
--
-- `admin_totp_secret` 为 NULL 表示该管理员尚未配置个人密钥，校验侧回落
-- `security.admin_mfa_shared_secret`（存量管理员升级后不会被锁在门外）。
-- `admin_totp_last_used_step` 记录最近一次成功校验命中的 30 秒时间步，校验侧用
-- `UPDATE ... WHERE admin_totp_last_used_step < $1` 做**单调**认领，同一时间步
-- （或更早的时间步）无法二次通过 —— 这是 TOTP 重放保护，不影响 `_ts`/`_at` 命名规范。
ALTER TABLE users ADD COLUMN IF NOT EXISTS admin_totp_secret TEXT;
ALTER TABLE users ADD COLUMN IF NOT EXISTS admin_totp_last_used_step BIGINT;

-- ERR-03: HTTP pusher 投递失败的持久化重试队列。
--
-- 背景：`HttpPusher::deliver_event` 此前在 `send_notification` 失败时只记一条
-- warn —— pusher 的 `data.url` 由客户端登记，对端重启/瞬时 5xx/网关抖动的窗口里
-- 事件被**永久丢弃**，客户端不会再去拉 `/notifications` 之前就以为丢了通知。
-- 事件本身已落库（投递在提交之后），所以这里只需要补一条"可重放"的待办：
-- 失败时把 `url + payload` 落库，后台任务按退避序列重投，成功即删行。
--
-- 为什么存 `payload` 整包而不是 `event_id`：重投发生在数分钟后，届时房间状态
-- （成员、未读数）已变，按 id 重新构造会发出与首次不同的通知；存整包才能保证
-- "补发的是同一条通知"。上限由 `retry_count` 控制（默认 3 次，见
-- `PushGatewayConfig::max_retries`），超限即丢弃并记 warn，避免失联 URL 永久占表。
CREATE TABLE IF NOT EXISTS push_delivery_retries (
    id            BIGSERIAL PRIMARY KEY,
    user_id       TEXT NOT NULL,
    device_id     TEXT NOT NULL,
    url           TEXT NOT NULL,
    payload       JSONB NOT NULL,
    retry_count   INT NOT NULL DEFAULT 0,
    next_retry_ts BIGINT NOT NULL,
    last_error    TEXT,
    created_ts    BIGINT NOT NULL
);
-- 取到期行是唯一热路径（`WHERE next_retry_ts <= now ORDER BY next_retry_ts LIMIT n`）。
CREATE INDEX IF NOT EXISTS idx_push_delivery_retries_due
    ON push_delivery_retries (next_retry_ts);

-- ERR-03（批次 A）: 本地事件在**签名之前**失败时的持久化补偿队列。
--
-- 与 `federation_queue` 的分工：那张表存的是**已签名的出站事务**（按 destination 重投，
-- 重投即重发同一份签名 JSON，避免重签）。但 `sign_and_broadcast_event` 的失败发生在
-- "拿到 PDU 之前"——签名密钥读取报错、成员列表查询报错等瞬时故障会让事件根本到不了
-- 那一层，此前只记一条 warn 就永久丢弃：本地可见、所有远端不可见，而远端也不会主动
-- 来补（它连这个事件的存在都不知道）。
--
-- 因此这张表的**重试单元是事件，不是事务**：worker 按 `event_id` 重读事件行与图元数据
-- 后**重新签名再广播**，而不是重放缓存下来的签名包。唯一键 `event_id` 让同一事件的
-- 多次失败收敛为一行（`ON CONFLICT` 只刷新 `next_retry_ts` / `last_error`，
-- 保留已有的 `retry_count`），避免故障窗口里堆积重复行。
--
-- 生命周期：成功即删除；`sign_and_broadcast_event` 的确定性跳过（图元数据缺失等）
-- 同样删除——重投不会改变结果，留着只会空转。上限由 worker 的
-- `FEDERATION_OUTBOUND_MAX_RETRIES` 控制，超限删除并记 warn。
CREATE TABLE IF NOT EXISTS federation_outbound_retries (
    id            BIGSERIAL PRIMARY KEY,
    event_id      TEXT NOT NULL,
    room_id       TEXT NOT NULL,
    retry_count   INT NOT NULL DEFAULT 0,
    next_retry_ts BIGINT NOT NULL,
    last_error    TEXT,
    created_ts    BIGINT NOT NULL,
    CONSTRAINT federation_outbound_retries_event_id_key UNIQUE (event_id)
);
-- 取到期行是唯一热路径（`WHERE next_retry_ts <= now ORDER BY next_retry_ts LIMIT n`）。
CREATE INDEX IF NOT EXISTS idx_federation_outbound_retries_due
    ON federation_outbound_retries (next_retry_ts);

-- IMP-01（MSC2228）: 自毁事件调度表。
--
-- 事件内容里的 `m.self_destruct.expiry_ts` 只是**声明**；真正"到期后消失"要靠这一行：
-- 发送路径在同一条事务里写入 `(event_id, room_id, expiry_ts)`，后台 sweeper 扫描到期行、
-- 把事件内容抹成 `{}`（`events.is_redacted = TRUE`），再置 `is_done = TRUE`。
--
-- 为什么不直接从 `events.content` 里算到期时间：那需要 `content->'m.self_destruct'`
-- 的全表扫描，而 sweeper 每几秒就要跑一次。这张表把"待办"物化出来，热路径只走
-- `expiry_ts <= now` 的部分索引。
--
-- 状态机的三种终态（部分索引保证只扫未终结的行）：
--   * `is_done = TRUE`            —— 已成功抹除；
--   * `vanished_ts IS NOT NULL`   —— 事件行已不存在（保留期清理 / 房间 purge 先删了它）；
--   * `retry_count >= max_retry`  —— 死信，保留 `last_error` 供运维排查，不再重试。
-- `next_retry_ts` 是失败退避时刻（成功/从未失败恒为 0），所以到期条件为
-- `expiry_ts <= now AND next_retry_ts <= now AND is_done = FALSE AND vanished_ts IS NULL`。
CREATE TABLE IF NOT EXISTS event_self_destruct (
    event_id        TEXT PRIMARY KEY,
    room_id         TEXT NOT NULL,
    expiry_ts       BIGINT NOT NULL,
    created_ts      BIGINT NOT NULL,
    is_done         BOOLEAN NOT NULL DEFAULT FALSE,
    vanished_ts     BIGINT,
    retry_count     INTEGER NOT NULL DEFAULT 0,
    next_retry_ts   BIGINT NOT NULL DEFAULT 0,
    last_error      TEXT
);
-- 取到期行是唯一热路径（`WHERE expiry_ts <= now ... ORDER BY expiry_ts, event_id LIMIT n`）。
CREATE INDEX IF NOT EXISTS idx_event_self_destruct_due
    ON event_self_destruct (expiry_ts)
    WHERE is_done = FALSE AND vanished_ts IS NULL;
-- 运维视角：到期前就被 retention/purge 删掉的事件（#20493 的现象），与"已抹除"区分开。
CREATE INDEX IF NOT EXISTS idx_event_self_destruct_vanished
    ON event_self_destruct (vanished_ts)
    WHERE is_done = FALSE AND vanished_ts IS NOT NULL;

-- ============================================================================
-- v12.0.6 (2026-12-13): `updated_ts` 的 NOT NULL 自愈 + saml_logout_requests 补列
--
-- 事故（2026-12-13 部署验证实测）：`POST /_synapse/admin/v1/register` 返回 500，
-- 应用日志是
--   `context=Failed to create user error=error occurred while decoding column 8: unexpected null`
-- 位置索引 8 是 `users.updated_ts`。`sqlx` 的 `query_as!` 按**位置**解码，列的
-- 可空性取自**编译期**的库 catalog：基线里它是 `BIGINT NOT NULL DEFAULT ...`，
-- 于是生成的是非 `Option` 解码；而存量库里这一列仍是 `is_nullable = YES` 且
-- 无默认值 —— 值本身不为空也没用，驱动走的是"列声明可空"的分支。
--
-- 根因不止 `users` 一张表：基线重放是 **add-only** 的
-- （`CREATE TABLE IF NOT EXISTS` 对已存在的表整体空转），所以「事后把列收紧成
-- NOT NULL / 补默认值」这类变更永远落不到存量库。线上实测 42 张表停在旧形态。
--
-- 逐表收敛，三步按顺序做：
--   1. 补默认值，与各表基线定义一致：
--      `DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT`；
--   2. 回填历史 NULL（优先同表 `created_ts`，无该列时取当前毫秒）；
--   3. `SET NOT NULL`。
--
-- 条件全部挂在 `is_nullable = 'YES'` 上，重复执行零副作用；`.sqlx/` 离线元数据
-- 也因此无需重生成 —— 它记录的本来就是收敛后的形态。
DO $$
DECLARE
    target RECORD;
    has_created_ts BOOLEAN;
BEGIN
    FOR target IN
        SELECT c.table_name
        FROM information_schema.columns c
        JOIN information_schema.tables t
          ON t.table_schema = c.table_schema
         AND t.table_name = c.table_name
        WHERE c.table_schema = current_schema()
          AND c.column_name = 'updated_ts'
          AND c.is_nullable = 'YES'
          AND c.data_type = 'bigint'
          AND t.table_type = 'BASE TABLE'
        ORDER BY c.table_name
    LOOP
        EXECUTE format(
            'ALTER TABLE %I ALTER COLUMN updated_ts SET DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT',
            target.table_name
        );

        SELECT EXISTS (
            SELECT 1
            FROM information_schema.columns
            WHERE table_schema = current_schema()
              AND table_name = target.table_name
              AND column_name = 'created_ts'
        ) INTO has_created_ts;

        IF has_created_ts THEN
            EXECUTE format(
                'UPDATE %I SET updated_ts = COALESCE(created_ts, (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT) WHERE updated_ts IS NULL',
                target.table_name
            );
        ELSE
            EXECUTE format(
                'UPDATE %I SET updated_ts = (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT WHERE updated_ts IS NULL',
                target.table_name
            );
        END IF;

        EXECUTE format('ALTER TABLE %I ALTER COLUMN updated_ts SET NOT NULL', target.table_name);
    END LOOP;
END;
$$;

-- `saml_logout_requests`：存量库建表早于这两列，`CREATE TABLE IF NOT EXISTS` 对已存在
-- 的表整体空转，故显式补列（与上文表定义保持同一形态）。
ALTER TABLE saml_logout_requests ADD COLUMN IF NOT EXISTS idp_entity_id TEXT;
ALTER TABLE saml_logout_requests ADD COLUMN IF NOT EXISTS expires_at BIGINT;

-- ============================================================================
-- v12.0.7 (2026-12-15): ARCH-04 `events` 冷归档 manifest 表
--
-- 方案见 docs/audit/ARCH04_EVENTS_ARCHIVE_PLAN_2026-12-15.md（S1 Schema）。
-- 归档任务默认关闭；本表只记录「导出 → 校验 → 删除」批次状态与对象元数据，
-- 不修改 `events` / `room_memberships` 现有形态。
-- ============================================================================
CREATE TABLE IF NOT EXISTS event_archive_manifests (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    cutoff_ts BIGINT NOT NULL,
    object_key TEXT NOT NULL,
    format TEXT NOT NULL CHECK (format IN ('ndjson.zst')),
    row_count BIGINT NOT NULL DEFAULT 0 CHECK (row_count >= 0),
    bytes BIGINT NOT NULL DEFAULT 0 CHECK (bytes >= 0),
    checksum TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN ('exporting', 'exported', 'deleting', 'deleted', 'failed')),
    started_ts BIGINT NOT NULL,
    completed_ts BIGINT,
    error_message TEXT
);

CREATE INDEX IF NOT EXISTS idx_event_archive_manifests_status
    ON event_archive_manifests (status, started_ts);

CREATE INDEX IF NOT EXISTS idx_event_archive_manifests_room
    ON event_archive_manifests (room_id, cutoff_ts DESC);

-- 同一房间同时只允许一个未完成 manifest（防并发重复导出/重复删除）
CREATE UNIQUE INDEX IF NOT EXISTS uq_event_archive_manifests_active_room
    ON event_archive_manifests (room_id)
    WHERE status IN ('exporting', 'exported', 'deleting');

-- ============================================================================
-- v12.0.8 (2026-12-17): K-40 `spaces.space_id = spaces.room_id` 收敛
--
-- 旧实现给每个空间合成 `!space_<uuid>:<server>` 作为 `space_id`，与真实房间
-- `room_id` 脱节：客户端拿到的空间 ID 不是任何真实房间，`/rooms/{spaceId}/...`
-- 无从路由，且重复注册同一房间会产生多行。基线现已声明
-- `room_id TEXT NOT NULL`、`uq_spaces_room_id`、`ck_spaces_space_id_is_room_id`；
-- 存量库（已是旧形态，`CREATE TABLE IF NOT EXISTS` 对已存在表整体空转）在下面
-- 先回填并合并旧伪空间到其真实 `room_id`，再把约束补齐。
--
-- 合并顺序（真实旧库演练教训）：`space_summaries` / `space_events` 都带
-- `REFERENCES spaces(space_id)` 外键，而旧实现先改挂子表再改父行 ⇒ 目标父行
-- 尚不存在，直接触发 `fk_space_summary_space` 违例；直接 UPDATE `spaces.space_id`
-- 又会因为引用方外键没有 ON UPDATE CASCADE 而失败。因此改为：
--   复制目标父行（已存在则跳过）→ 改挂所有子表 → 改写 parent_space_id → 删除旧父行。
-- 旧库若已存在 `uq_spaces_room_id`，旧伪空间行与其复制出的新行 `room_id` 相同会
-- 冲突，所以在存在伪空间行时先临时摘下唯一/检查约束，收敛后再统一补回。
-- 所有子表冲突都以 DO NOTHING / 去重方式处理，全流程幂等。
-- ============================================================================
DO $$
DECLARE
    old_id TEXT;
    new_id TEXT;
BEGIN
    -- 1. 历史 room_id 为空的记录：以 space_id 回填（此形态从不合法，只补不丢）。
    UPDATE spaces SET room_id = space_id WHERE room_id IS NULL OR room_id = '';

    -- 2. 迁移历史伪空间 `!space_<uuid>` 到真实房间 ID，并合并所有引用子表。
    IF EXISTS (SELECT 1 FROM spaces WHERE space_id <> room_id) THEN
        ALTER TABLE spaces DROP CONSTRAINT IF EXISTS uq_spaces_room_id;
        ALTER TABLE spaces DROP CONSTRAINT IF EXISTS ck_spaces_space_id_is_room_id;
    END IF;

    LOOP
        old_id := NULL;
        new_id := NULL;
        SELECT s.space_id, s.room_id
          INTO old_id, new_id
          FROM spaces s
         WHERE s.space_id <> s.room_id
         ORDER BY s.created_ts, s.space_id
         LIMIT 1;
        EXIT WHEN old_id IS NULL;

        -- 2.1 先补齐目标父行（已存在则跳过），后续带 FK 的子表改挂才有落点。
        INSERT INTO spaces (
            space_id, room_id, name, creator, created_ts, is_public, is_private,
            member_count, topic, avatar_url, canonical_alias, history_visibility,
            join_rule, visibility, parent_space_id, room_type, updated_ts
        )
        SELECT
            new_id, new_id, name, creator, created_ts, is_public, is_private,
            member_count, topic, avatar_url, canonical_alias, history_visibility,
            join_rule, visibility, parent_space_id, room_type, updated_ts
          FROM spaces
         WHERE space_id = old_id
        ON CONFLICT (space_id) DO NOTHING;

        -- 2.2 改挂无外键子表。
        INSERT INTO space_children (space_id, room_id, sender, is_suggested, via_servers, added_ts)
        SELECT new_id, room_id, sender, is_suggested, via_servers, added_ts
          FROM space_children
         WHERE space_id = old_id
        ON CONFLICT (space_id, room_id) DO NOTHING;
        DELETE FROM space_children WHERE space_id = old_id;

        INSERT INTO space_members (space_id, user_id, membership, joined_ts, updated_ts, left_ts, inviter)
        SELECT new_id, user_id, membership, joined_ts, updated_ts, left_ts, inviter
          FROM space_members
         WHERE space_id = old_id
        ON CONFLICT (space_id, user_id) DO NOTHING;
        DELETE FROM space_members WHERE space_id = old_id;

        INSERT INTO space_hierarchy (space_id, room_id, parent_space_id, depth, children, via_servers, created_ts, updated_ts)
        SELECT new_id, room_id, parent_space_id, depth, children, via_servers, created_ts, updated_ts
          FROM space_hierarchy
         WHERE space_id = old_id
        ON CONFLICT (space_id, room_id) DO NOTHING;
        DELETE FROM space_hierarchy WHERE space_id = old_id;

        -- 2.3 改挂带外键子表（目标父行已在 2.1 补齐）。
        DELETE FROM space_summaries
         WHERE space_id = old_id
           AND EXISTS (SELECT 1 FROM space_summaries WHERE space_id = new_id);
        UPDATE space_summaries SET space_id = new_id WHERE space_id = old_id;

        DELETE FROM space_statistics
         WHERE space_id = old_id
           AND EXISTS (SELECT 1 FROM space_statistics WHERE space_id = new_id);
        UPDATE space_statistics SET space_id = new_id WHERE space_id = old_id;

        UPDATE space_events SET space_id = new_id WHERE space_id = old_id;

        -- 2.4 改写父子引用，再删除已无引用的旧父行（不会级联丢子表数据）。
        UPDATE spaces SET parent_space_id = new_id WHERE parent_space_id = old_id;
        UPDATE space_hierarchy SET parent_space_id = new_id WHERE parent_space_id = old_id;

        DELETE FROM spaces WHERE space_id = old_id;
    END LOOP;

    -- 3. 约束收敛（新库已内联创建，此处分支幂等跳过）。
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conrelid = 'spaces'::regclass AND conname = 'uq_spaces_room_id'
    ) THEN
        ALTER TABLE spaces ADD CONSTRAINT uq_spaces_room_id UNIQUE (room_id);
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conrelid = 'spaces'::regclass AND conname = 'ck_spaces_space_id_is_room_id'
    ) THEN
        ALTER TABLE spaces ADD CONSTRAINT ck_spaces_space_id_is_room_id CHECK (space_id = room_id);
    END IF;

    ALTER TABLE spaces ALTER COLUMN room_id SET NOT NULL;
END;
$$;

-- ============================================================================
-- client_access: 官方客户端设备安装与 Token 绑定（TJG-Client-Proof v1）
-- 不修改现有 access_tokens / refresh_tokens 表。
-- ============================================================================
CREATE TABLE IF NOT EXISTS client_installations (
    install_id      TEXT PRIMARY KEY,
    user_id         TEXT NOT NULL,
    platform        TEXT NOT NULL,
    app_version     TEXT NOT NULL,
    key_id          TEXT NOT NULL UNIQUE,
    public_key_jwk  TEXT NOT NULL,
    algorithm       TEXT NOT NULL DEFAULT 'ES256',
    status          TEXT NOT NULL DEFAULT 'active',
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_seen_at    TIMESTAMPTZ NULL,
    revoked_at      TIMESTAMPTZ NULL,
    revoke_reason   TEXT NULL
);

CREATE TABLE IF NOT EXISTS token_client_bindings (
    token_hash  TEXT PRIMARY KEY,
    install_id  TEXT NOT NULL,
    key_id      TEXT NOT NULL,
    token_kind  TEXT NOT NULL,
    signing_kid TEXT NOT NULL DEFAULT '',
    token_store_hash TEXT NOT NULL DEFAULT '',
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_client_installations_user_id ON client_installations(user_id);
CREATE INDEX IF NOT EXISTS idx_client_installations_status ON client_installations(status);
CREATE INDEX IF NOT EXISTS idx_token_client_bindings_install_id ON token_client_bindings(install_id);
-- 已建表环境补齐新增列（token_store_hash 用于关联 access_tokens/refresh_tokens 哈希，
-- signing_kid 用于应急密钥轮换按 kid 吊销绑定）。
ALTER TABLE token_client_bindings ADD COLUMN IF NOT EXISTS signing_kid TEXT NOT NULL DEFAULT '';
ALTER TABLE token_client_bindings ADD COLUMN IF NOT EXISTS token_store_hash TEXT NOT NULL DEFAULT '';

-- B-05: 同一设备安装实例可关联多个账号；安装记录保留首次绑定的 user_id 作为主账号，
-- 账号维度关系写入 client_installation_users，Token 绑定记录 user_id/device_id 归属，
-- 以支持按账号、按设备精确清理而不影响同设备上的其他账号。
CREATE TABLE IF NOT EXISTS client_installation_users (
    install_id  TEXT NOT NULL,
    user_id     TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (install_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_client_installation_users_user_id ON client_installation_users(user_id);
ALTER TABLE token_client_bindings ADD COLUMN IF NOT EXISTS user_id TEXT NOT NULL DEFAULT '';
ALTER TABLE token_client_bindings ADD COLUMN IF NOT EXISTS device_id TEXT NOT NULL DEFAULT '';

INSERT INTO client_installation_users (install_id, user_id)
SELECT install_id, user_id FROM client_installations
ON CONFLICT (install_id, user_id) DO NOTHING;

UPDATE token_client_bindings b
SET user_id = ci.user_id
FROM client_installations ci
WHERE b.install_id = ci.install_id AND b.user_id = '';

UPDATE token_client_bindings b
SET device_id = COALESCE(
    (SELECT a.device_id FROM access_tokens a
     WHERE b.token_kind = 'access' AND a.token_hash = b.token_store_hash AND a.device_id IS NOT NULL),
    (SELECT r.device_id FROM refresh_tokens r
     WHERE b.token_kind = 'refresh' AND r.token_hash = b.token_store_hash AND r.device_id IS NOT NULL),
    ''
)
WHERE b.device_id = '';

-- ============================================================================
-- Key Transparency (Top 10 #5): append-only device-key bindings, signed tree
-- heads and witness STH gossip observations. Rows are insert-only; the
-- `(log_id, leaf_index)` primary key plus the advisory-lock append path make
-- leaf order total, so inclusion/consistency proofs are reproducible.
-- ============================================================================
CREATE TABLE IF NOT EXISTS key_transparency_entries (
    log_id TEXT NOT NULL,
    leaf_index BIGINT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    key_id TEXT NOT NULL,
    public_key TEXT NOT NULL,
    leaf_hash BYTEA NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_key_transparency_entries PRIMARY KEY (log_id, leaf_index),
    CONSTRAINT uq_key_transparency_entries_binding UNIQUE (log_id, user_id, device_id, key_id, public_key),
    CONSTRAINT ck_key_transparency_entries_leaf_index CHECK (leaf_index >= 0),
    CONSTRAINT ck_key_transparency_entries_leaf_hash CHECK (octet_length(leaf_hash) = 32)
);

CREATE INDEX IF NOT EXISTS idx_key_transparency_entries_lookup
    ON key_transparency_entries (log_id, user_id, device_id, created_ts);

CREATE TABLE IF NOT EXISTS key_transparency_heads (
    log_id TEXT NOT NULL,
    tree_size BIGINT NOT NULL,
    root_hash BYTEA NOT NULL,
    signed_ts BIGINT NOT NULL,
    signature TEXT NOT NULL,
    created_ts BIGINT NOT NULL,
    CONSTRAINT pk_key_transparency_heads PRIMARY KEY (log_id, tree_size),
    CONSTRAINT ck_key_transparency_heads_tree_size CHECK (tree_size >= 0),
    CONSTRAINT ck_key_transparency_heads_root_hash CHECK (octet_length(root_hash) = 32)
);

CREATE TABLE IF NOT EXISTS key_transparency_gossip_observations (
    observation_id BIGSERIAL PRIMARY KEY,
    log_id TEXT NOT NULL,
    tree_size BIGINT NOT NULL,
    root_hash TEXT NOT NULL,
    source TEXT NOT NULL,
    signed_ts BIGINT NOT NULL,
    signature TEXT NOT NULL,
    observed_ts BIGINT NOT NULL,
    CONSTRAINT uq_key_transparency_gossip_observation UNIQUE (log_id, tree_size, root_hash, source),
    CONSTRAINT ck_key_transparency_gossip_tree_size CHECK (tree_size >= 0)
);
