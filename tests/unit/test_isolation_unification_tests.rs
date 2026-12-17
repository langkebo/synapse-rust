//! Static guards for the unified test-isolation design (plan
//! `2026-09-13-unify-test-isolation`, Task 6).
//!
//! ## Failure modes these guards exist to catch
//!
//! Two crates grew independent schema-per-test fixtures, and both failed
//! *silently*:
//!
//! * `synapse-storage::test_isolation` replayed the whole v12 baseline
//!   statement-by-statement on **every** call (~4.4s per test, 99% of fixture
//!   cost, tail timeouts under parallel load).
//! * `synapse-services::test_utils::prepare_isolated_test_pool` created an
//!   *empty* schema and let the runtime `DatabaseInitService` fill it. That
//!   initializer does not create every baseline table (notably the retention
//!   tables), so unqualified queries fell back to the shared `public` schema
//!   through `search_path = <schema>, public`, producing order-dependent
//!   cross-test failures.
//!
//! The shared implementation lives in `synapse-common::test_isolation`
//! (fingerprint-named template + one-round-trip clone + inventory check), and
//! both fixtures delegate to it.
//!
//! A third, quieter failure mode: the template name is a **content
//! fingerprint** (`FNV-1a 64`) of the `baseline_sql` string the fixture passes
//! in. `v11 ++ extensions`, with no separator, hashes to `7c3a89659a56940f`
//! (2026-09-14: changed from `bec240fb79ed438b` when the burn_after_read retry
//! columns were folded into v11 — the fingerprint follows baseline content).
//! Inserting a separator (`"\n"`) or swapping the order mints a *second*
//! template, so the suite silently rebuilds the entire baseline once more and
//! stops sharing the template the database already has. Guard 5 therefore
//! re-evaluates each fixture's `concat!` and hashes the resulting string,
//! rather than pattern-matching its text.
//!
//! These tests are static: they read the fixture sources (and, through
//! `include_str!`, the two baseline migrations), so they need no database and
//! no `TEST_DATABASE_URL`.

use std::fs;

const STORAGE: &str = "synapse-storage/src/test_isolation.rs";
const SERVICES: &str = "synapse-services/src/test_utils.rs";
/// The shared `synapse-test-utils` crate (formerly the ROOT crate's
/// `src/test_utils.rs`). Unlike storage/services, it does not call
/// `synapse_common::test_isolation::ensure_template_schema` because the CI
/// script `scripts/ci/prepare_test_db.sh` builds the template schema ahead
/// of time (`test_template_ci`). It only delegates clone.
///
/// 2026-12-12：`2510fef7d` 把该 crate 拆成子模块后，`lib.rs` 只剩 re-export，
/// clone 委托本体在 `template_clone.rs`。守卫要断言的是**真正执行 clone 的那份
/// 生产代码**，所以指向子模块；继续指向 `lib.rs` 会让锚点检查直接 panic。
const ROOT: &str = "synapse-test-utils/src/template_clone.rs";
/// 共享实现的模块**目录**（2026-12-10 `2510fef7d` 由单文件拆成目录）。
///
/// 守卫必须读目录下**全部**生产文件：只读某一个路径时，7 条断言会以「文件不可读」
/// 的 panic 失效，而不是继续测量它声称的事实。
const COMMON: &str = "synapse-common/src/test_isolation";
const COMMON_LIB: &str = "synapse-common/src/lib.rs";
/// `synapse-e2ee`'s DB-backed tests that build their own `IsolatedTestPool` and
/// therefore must feed it the same baseline bytes as every other caller, or they
/// mint a second template.
///
/// This is a **list** for two reasons. First, `synapse-e2ee` has more than one
/// carrier (`backup/storage/db_tests.rs` since C19b, `olm/storage.rs` since C25), and the
/// guard's property is about *every* fixture, not one representative. Second, the
/// original single entry (`verification/service.rs`) was left dangling when
/// `88001b4a9` deleted that module, so the guard panicked on a missing file and
/// stopped checking the property at all (D-52). Re-point a path here whenever its
/// module is removed; keeping all carriers listed makes that failure visible for
/// each of them.
const E2EE: &[&str] = &[
    "synapse-e2ee/src/backup/service/db_tests.rs",
    "synapse-e2ee/src/backup/storage/db_tests.rs",
    "synapse-e2ee/src/key_request/service.rs",
    "synapse-e2ee/src/key_request/storage.rs",
    "synapse-e2ee/src/key_rotation/db_tests.rs",
    "synapse-e2ee/src/key_rotation/service/db_tests.rs",
    "synapse-e2ee/src/megolm/storage/db_tests.rs",
    "synapse-e2ee/src/olm/storage.rs",
];

/// D-79（2026-09-26）：`synapse-federation` 补上了自己的 per-test schema 适配器，于是它
/// 也持有一份 `BASELINE_SQL` 副本 —— 「每个副本都要被扫到」正是本守卫自己的要求，
/// 因此把它一并列进来（漏列就等于让第 4 份副本可以悄悄漂移）。
const FEDERATION: &[&str] = &["synapse-federation/src/test_isolation.rs"];

/// The baseline migration, compiled in. Guard 5 hashes it to pin the template
/// the database already holds.
///
/// The former `00000001_extensions_v10.sql` was a byte-for-byte no-op duplicate
/// of objects this baseline already defines (14 tables + 1 index, all
/// `IF NOT EXISTS`) and was deleted, so the baseline is the single source.
const V12: &str = include_str!("../../migrations/00000000_unified_schema_v12.sql");

/// The v12 baseline content the shared template was built from. Any other string
/// mints a SECOND template.
///
/// This is a **content** hash, so it changes whenever the baseline is
/// legitimately edited (e.g. dropping dead tables). When that happens, update
/// the constant to the newly reported `left:` value — the guard then goes back to
/// doing its real job: pinning each fixture's input to the **single** v12
/// baseline, byte for byte. `00000001_extensions_v10.sql` no longer exists (it
/// was a no-op duplicate of objects v12 already defines and was deleted), so
/// there is no concatenation left to preserve; a leading or trailing separator,
/// an extra `include_str!`, or a pointer to a different migration all change the
/// hash and would silently build a *second* template. The old two-file values
/// (`a05fa4488475fe1d` for `v11 ++ "\n" ++ extensions`, `4137af770181767b` for the
/// reversal) are kept only as history from before the single-baseline
/// consolidation.
// 2026-09-18：`e2ee_audit_log.device_id` 改为可空（用户级审计事件没有单一设备），
// 基线内容变化 ⇒ 按上面这段说明把常量更新为新报告的 `left:` 值。
// 2026-09-18（第二次）：`ck_room_memberships_valid` 加入 'forget' 并把 15 处
// 约束守卫改为 schema 级判断，基线内容再次变化 ⇒ 按本守卫说明更新为最新 `left:` 值。
// 2026-09-18（第三次）：删除 `moderation_actions` / `moderation_rules` /
// `moderation_logs` 三张表及其索引（moderation 域整体下线），基线内容变化 ⇒
// 更新为最新 `left:` 值。旧值 42002cba863738f8 对应的陈旧模板
// `test_isolation_template_42002cba863738f8` 会在下次模板重建时被清理。
// 2026-09-19（`d77d1fcf`，Task 7 收口）：更正基线内 to_device 索引注释（不再引用
// 从未存在的 idx_to_device_recipient / idx_to_device_stream）—— 只动注释也会改变
// 内容哈希，而该提交没有同步本常量，守卫在 `212dad12` 上因此是红的。
// Task 7 按本守卫说明把常量更新为新报告的 `left:` 值 `45483ffa0a28b5d5`；旧值
// `4b492b815f02197b` 对应的 `test_isolation_template_4b492b815f02197b` 会在下次
// 模板重建时被清理。
// 2026-09-19（`98a90a58`，E2EE 优化批次）：给 `megolm_key_shares` 加
// `recipient_user_id`、主键改三元组并新增 `idx_megolm_key_shares_recipient` ——
// 基线内容变化，但该提交同样没同步本常量，于是 `main` 上的 `--test unit` 是红的
// （复现：left=b6a8b06fb13d22f9 / right=45483ffa0a28b5d5）。
// 这里按本守卫自身的说明更新为新报告的 `left:` 值 `b6a8b06fb13d22f9`。
// 2026-09-24（`483dfc045`，worker 心跳 load_stats 落库）：给 `worker_statistics`
// 加心跳列 —— 基线内容再次变化、该提交同样没同步本常量，于是 `main` 上的
// `--test unit` 又是红的（复现：left=7ba7be4ff51c6d50 / right=7d0fa95f2729793e）。
// 这里按本守卫自身的说明更新为新报告的 `left:` 值 `7ba7be4ff51c6d50`。
// 2026-09-24（W1 `c128cdeab`，D-11 删除 `room_invites` 的 6 个死列族）：基线内容
// 再次变化、该提交同样没同步本常量（复现：left=7212ca6632ca4075 /
// right=7ba7be4ff51c6d50），直到 W4 跑完整 `--test unit` 才暴露。
// 2026-09-24（W5 `password_auth_providers` 建表，D-40）：基线再次变化，常量同步为
// `0297744eb28ae814`。本次**不再靠"跑一次看报错"**取值，而是独立复算了 FNV-1a 64
// 并先用两个已知值自检：`2192a6d99` 的基线 → `7ba7be4ff51c6d50`（= 旧常量）、
// `cd3ec6221` 的基线 → `7212ca6632ca4075`（= W1 后实测值），两者都逐字节吻合后才用
// 同一实现算出新值 —— 避免"跑守卫取 left 值"这条路径在门禁本身失效时也照样能过。
// 纪律（已经踩过六次：`d77d1fcf`、`98a90a58`、`2fba9c2d9`、`483dfc045`、`c128cdeab`、本次）：
// **改 `migrations/` 后必须跑一次本守卫**，哪怕只改注释 —— 模板指纹按文件字节哈希，
// 内容一变常量就必须同步，否则每个新库都会铸出第二份模板。
// 2026-09-25（C19b，D-46）：`key_backups.version` 收紧为 `NOT NULL`（唯一写者
// `create_backup` 恒写该列，Rust 类型非 `Option`），常量同步为 `a58420543eb97db2`；
// 同样独立复算 FNV-1a 64，并先自检旧值 `0297744eb28ae814` 逐字节吻合后取值。
// 2026-09-25（E2EE 去服务端私钥重构）：基线删除 7 张设备验证/设备信任表
// （`device_trust_status`、`cross_signing_trust`、`e2ee_security_events`、
// `verification_requests`、`verification_sas`、`verification_qr`、
// `device_verification_request`）及 6 条索引，常量同步为 `e151e5956fb64914`；
// 同样独立复算 FNV-1a 64，并先自检旧值 `a58420543eb97db2` 逐字节吻合后取值。
// 2026-09-25（C26，D-48 + D-49）：三列可空性收紧 —— `olm_sessions.message_index`
// （`INTEGER NOT NULL DEFAULT 0`）、`megolm_sessions.message_index`
// （`BIGINT NOT NULL DEFAULT 0`）、`rendezvous_session.content`
// （`JSONB NOT NULL DEFAULT '{}'`），常量同步为 `a20182b71fb77e7e`；
// 同样独立复算 FNV-1a 64，并先自检旧值 `e151e5956fb64914` 逐字节吻合后取值。
// 2026-09-25（D-40）：删除 `search_index` 遗留表及 4 条索引（代码已无消费方），
// 常量同步为 `793304d36eee7917`；同样独立复算 FNV-1a 64，并先自检旧值
// `a20182b71fb77e7e` 逐字节吻合后取值。
// 2026-09-25（U-3 §6.2）：`media_metadata` 增可空 `content_hash TEXT` 列及
// `idx_media_metadata_content_hash` 索引（hash 级自动隔离），常量同步为
// `38dcd5e818c7bfc0`；同样独立复算 FNV-1a 64，并先自检旧值
// `24e2c50ee8543673` 逐字节吻合后取值。
// 2026-09-25（C28，D-53 + D-54）：E-12 迁移词汇表与三个死列清理 ——
// `megolm_sessions` 删 `pickle_format`（含其注释块、`chk_megolm_sessions_pickle_format`
// CHECK 与 `idx_megolm_sessions_pickle_format` 部分索引）与 `vodozemac_pickle`；
// `user_privacy_settings` 删 `allow_presence_lookup` / `allow_profile_lookup` /
// `allow_room_invites`（三列全仓零引用、无写入者），常量同步为 `beb0fb1facabd2ff`；
// 同样独立复算 FNV-1a 64，并先自检旧值 `38dcd5e818c7bfc0` 逐字节吻合后取值。
// 2026-09-26（U-13 第 2 步接线）：`ck_events_event_id_format` 放宽为两种合法形态
// （v1/v2 的 `$opaque:domain`、v3+ 的 `$` + 43 位 unpadded Base64 reference hash），
// 并改为 DROP + ADD 以便既有库同步；常量同步为 `efd39fc561affd7a`；
// 同样独立复算 FNV-1a 64，并先自检旧值 `beb0fb1facabd2ff` 逐字节吻合后取值。
// 2026-09-27（room v12 / MSC4291 C-3）：`ck_rooms_room_id_format` 放宽为两种合法形态
// （v1–v11 的 `!opaque:domain`、v12+ 的 `!` + 43 位 unpadded URL-safe Base64），
// 并同样改为 DROP + 重声明以便既有库同步；常量同步为 `16d86ee4035cd351`。
// 复算方式与 R10 第①条一致：先用旧值自检哈希实现 —— 旧常量 `efd39fc561affd7a`
// 逐字节对应 `75ff09099` 的迁移内容（自检通过），随后发现 `656a54699`
// （invite-policy 合并）已改过迁移却**未同步**该常量（Guard 5 在 HEAD 上因此已是
// 红项：left `a372634a466b7be2`），本次一并校正。
// 2026-09-28（D-73）：`e2ee_audit_log` 的动作列收敛 —— 删掉恒等值且零读者的 `action`
// 列及其索引 `idx_e2ee_audit_log_action`，把唯一读取路径 `operation` 收紧为 `NOT NULL`
// （迁移内用幂等 DO 块先回填历史 NULL）；常量同步为 `d36d33bfe358346c`；
// 同样独立复算 FNV-1a 64，并先自检旧值 `efd39fc561affd7a` 逐字节吻合后取值。
// 2026-09-28（合并 `merge/room-v12-into-opt`，把 feat/room-v12-complete 合回 opt/consolidated 线）：
// 复算发现上一行记的 `2125469d3aa756a1` **与实际迁移内容不符** —— `bc56930a7`
// （合并 feat/room-v12-complete）改了迁移却没同步该常量，与 155-157 行记录的是**同一类失误**
// （Guard 5 因此在 opt/consolidated 上本就是红项）。按 R10 第①条独立复算 FNV-1a 64
// （`bytes=218573`）得 `f6e8cb1fdbe20a67`，并先用旧值自检哈希实现后取值。
// 2026-09-28（D-89 修正 `fk_event_edges_prev` 的动作 `ON DELETE SET NULL` → `ON DELETE CASCADE`）：
// 迁移内容变了 ⇒ 按 R10 第①条独立复算 FNV-1a 64（`bytes=219632`）得 `5906517503a8cdc6`；
// 先用**旧值**自检哈希实现（旧字节 218573 ⇒ `f6e8cb1fdbe20a67` 逐字节吻合）后才取新值。
// 2026-09-29（D-100 删除 `room_state_events`：该表全仓没有读者，`copy_room_state` 是唯一写入者）：
// 迁移内容变了（−379 字节，`bytes=219253`）⇒ 按 R10 第①条独立复算 FNV-1a 64 得
// `c75360a28b6d51f2`；先用**旧值**自检哈希实现（旧字节 219632 ⇒ `5906517503a8cdc6` 逐字节吻合）后才取新值。
// 2026-09-29（D-99 删除 `event_signatures.algorithm`：该列从来没有读者、且语义与 `key_id` 前缀重复）：
// 迁移内容再变（−47 字节，`bytes=219206`）⇒ 同样先自检旧值（219253 ⇒ `c75360a28b6d51f2` 吻合）
// 后取新值 `b48cab73065bb618`。
// 2026-09-30（C69-1：`9ba2e8da9` 清除 `events.reference_image` 死字段时**漏同步本常量**）：
// 迁移内容变了（−26 字节，`bytes=219180`）⇒ 同样先自检旧值（219206 ⇒ `b48cab73065bb618` 逐字节吻合，
// 证明哈希实现未变）后取新值 `265b755aa151de70`。该漏同步让 `--test unit` 的
// `baseline_fingerprint_is_the_single_v12_source` 在 main 上常红，是 R10 checklist 第①条的漏项。
// 2026-10-06（`362bae446` 为存量 admin 回填 user_type 时**漏同步本常量**）：迁移内容再变
// （+965 字节，`bytes=217782`）⇒ 按 R10 第①条独立复算 FNV-1a 64 得 `0de025c8669e0c96`；
// 先用**旧值**自检哈希实现（`9508229d2` 的迁移字节 216817 ⇒ `33f8a783ed0d2e8b` 逐字节吻合，
// 证明哈希实现未变）后才取新值。该漏同步让 `--test unit` 的
// `baseline_fingerprint_is_the_single_v12_source` 在 HEAD 上再次常红，是 R10 checklist 第①条的又一漏项。
// 2026-10-14（上游对齐 B3：`application_services.url` 改为可空）：
// baseline 内容再变（+803 字节，`bytes=218585`）⇒ 按 R10 第①条独立复算；
// 先用**旧值**自检哈希实现（HEAD 的迁移字节 217782 ⇒ `0de025c8669e0c96` 逐字节吻合，
// 证明哈希实现未变）后才取新值 `5076e5daa3c35b1d`。
// 2026-10-15（方案 B5.3：基线末尾新增「废弃表清理」段，4 条 `DROP TABLE IF EXISTS`）：
// baseline 再变（+2030 字节，`bytes=223361`）⇒ 按 R10 第①条独立复算 FNV-1a 64 得
// `48e404226830f749`；先用**改动前的实际常量** `5654afa2ea622aff` 自检哈希实现
// （改动前字节 221331 逐字节吻合，证明哈希实现未变）后才取新值。
// ⚠️ 本节改动同时把基线从"create-only"变成"含幂等清理"：目的是让**老库**（残留 4 张
// 废弃表）与**全新库**（从未有这些表）收敛到同一形态；对全新库是 no-op。
// （注：上一行记的 `5076e5daa3c35b1d` 与本次改动前的实际常量不一致 ⇒ 2026-10-14 之后
//  还有一次改动未补记，与 155-157 / 181-184 行记录的是**同一类漏同步**。故本次一律以
//  「改动前的实际常量」作自检基线，而不是以上一行的文字记录。）
// 2026-10-15（方案 B5.4：账本表口径收敛 + 死引用修正）：
// baseline 再变（三处改动：① `schema_migrations.executed_at` 默认值改为**先乘再取整**
// 以保住毫秒精度 —— 原写法 `::BIGINT * 1000` 让毫秒恒为 `000`；② 末尾新增
// 「账本表口径收敛」段：`DROP INDEX IF EXISTS idx_schema_migrations_version`（与
// `uq_schema_migrations_version` 完全重复）＋ 幂等 `RENAME CONSTRAINT` 把老库的
// `schema_migrations_pkey` 收敛为 `pk_schema_migrations`；③ 修正 `P2-3` 块里
// VALIDATE 的**旧名** `fk_cross_signing_keys_user` → 实际创建名 `..._user_id`
// （原为死分支）。共 +3196 字节，`bytes=226557`）⇒ 按 R10 第①条独立复算 FNV-1a 64 得
// `306314fd1316fa2d`；先用**改动前的实际常量** `48e404226830f749` 自检哈希实现
// （改动前字节 223361 逐字节吻合，证明哈希实现未变）后才取新值。
// 2026-10-15（方案 B4.4：三条 CHECK 改 `NOT VALID` + 独立 `VALIDATE`，见 §13.9）：
// baseline 再变（`ck_rooms_room_id_format` / `ck_events_event_id_format` /
// `ck_room_memberships_valid` 的 `ADD CONSTRAINT … CHECK (…)` 末尾补 `NOT VALID`，
// 全表校验改由新增的 "P1-2b" 段统一 `VALIDATE CONSTRAINT`；另加说明与两处交叉指认
// 注释。共 +2570 字节，`bytes=229127`）⇒ 按 R10 第①条独立复算 FNV-1a 64 得
// `9e954f0c9c50755e`；先用**改动前的实际常量** `306314fd1316fa2d` 自检哈希实现
// （改动前字节 226557 逐字节吻合，证明哈希实现未变）后才取新值。
// 2026-10-15（方案 B4.5：三条 CHECK 只在**定义变化**时才 DROP+ADD，见 §13.11）：
// baseline 再变（三处 `DO $$` 块改为「临时探针表反解析期望定义 + `pg_get_expr` 比对 +
// `IS DISTINCT FROM` 守卫」，表达式经 `$chk$…$chk$` 单一定义源传给探针与真实 DDL；
// 三条覆盖全表校验的说明与写法约束注释。共 +4957 字节，`bytes=234084`）⇒ 按 R10 第①条
// 独立复算 FNV-1a 64 得 `46adae9a7958a336`；先用**改动前的实际常量** `9e954f0c9c50755e`
// 自检哈希实现（改动前字节 229127 逐字节吻合，证明哈希实现未变）后才取新值。
// 2026-10-16（交接单 Q1：全局邀请名单补 per-user 端点，两张全局表各加审计列）：
// baseline 再变（`global_invite_blocklist` / `global_invite_allowlist` 各加
// `reason` / `created_by` 两列，并补 4 条 `ADD COLUMN IF NOT EXISTS` 让**老库**
// 重放基线时也能取到这两列；共 +964 字节，`bytes=235048`）⇒ 按 R10 第①条独立复算
// FNV-1a 64 得 `c1894a91182775f0`；先用**改动前的实际常量** `46adae9a7958a336`
// 对 HEAD 基线自检哈希实现（234084 字节逐字节吻合，证明哈希实现未变）后才取新值。
// 2026-10-16（B1/UG-5：lazy-load 成员缓存补「响应位置」= 上游 #20289 同族修复）：
// baseline 再变（`lazy_loaded_members` 加**可空**列 `last_sent_position BIGINT`，
// 并补 1 条 `ADD COLUMN IF NOT EXISTS` 让**老库**重放基线时也能取到该列；
// 共 1062 字节，`bytes=236110`）⇒ 按 R10 第①条独立复算 FNV-1a 64 得
// `0bea2dcc031b8c94`；先用**改动前的实际常量** `c1894a91182775f0` 对 HEAD 基线自检哈希实现
// （235048 字节逐字节吻合，证明哈希实现未变）后才取新值。
// 2026-10-17（B3/MSC2409：新增 `event_receipts_stream` 追加式回执日志表）：
// baseline 再变（+820 字节，`bytes=237198`）⇒ 按 R10 第①条独立复算 FNV-1a 64 得
// `7a9773b755bea292`；先用**改动前的实际常量** `dda1c0d97cc60b47` 自检哈希实现
// （改动前字节 236378 逐字节吻合，证明哈希实现未变）后才取新值。
// （注：上一行记的 `0bea2dcc031b8c94` 与本次改动前的实际常量不一致 ⇒ 2026-10-16 之后
//  还有一次改动未补记，与 155-157 / 181-184 行记录的是**同一类漏同步**。）
// 2026-10-17（R-1：订正上一段写错的新值）：上一段记的 `7a9773b755bea292` **不是**该次改动后的
// 真实指纹，且记的 `bytes=237198` 也与实际不符（实际 237691）—— 即 `0063f09ff` 改了迁移、
// 也改了常量，但两者不符。本行按 R10 第①条重新独立复算：当前文件 `237691` 字节
// ⇒ FNV-1a 64 = `65b6701ed356b3d1`。自检：改动前一次迁移提交 `36221e71b` 为 `236378` 字节
// ⇒ `dda1c0d97cc60b47`，与该提交之后、`0063f09ff` 之前的实际常量吻合，证明哈希实现未变。
// 2026-10-17（L-1：移除 MSC4242 死列 `events.prev_state_events` 与两个 partial index）：
// baseline 由 `237691` 降到 `236554` 字节 ⇒ FNV-1a 64 = `16a162d3c01f87ce`。
// 自检：改动前常量 `65b6701ed356b3d1` 与改动前的 `237691` 字节逐字节吻合（本轮已实测），
// 证明哈希实现未变。
// 2026-10-18（I-01：`room_summary_members` 投影一次性回填，三段幂等 DML）：
// baseline 由 `236554` 增到 `239515` 字节 ⇒ FNV-1a 64 = `639e79110cb63fd3`。
// 自检：用**改动前**的常量 `16a162d3c01f87ce` 复算 `HEAD:migrations/…v12.sql`（236554 字节）
// 逐字节吻合，证明哈希实现未变后才取新值。
// 2026-10-20（闭环 R-1…R-6 之后的两笔迁移改动 `ff56f3638`（B-9 一次性邀请 +
// 私密 DM 默认 retention）与 `0b845fe0b`（thread `redact_reply` 保留 reason 的
// sidecar body 手动解析））：两笔都改了基线却**都没同步本常量**，于是 HEAD 上的
// `--test unit` 又是红的（复现：left=0055b1f8de02eeda / right=639e79110cb63fd3）。
// 按 R10 第①条独立复算 FNV-1a 64：当前文件 `240985` 字节 ⇒ `0055b1f8de02eeda`。
// 自检：`9df1f1d31`（I-01 最后一次同步常量的提交）的基线 `239515` 字节 ⇒
// `639e79110cb63fd3`，与改动前的实际常量逐字节吻合，证明哈希实现未变后才取新值。
// 2026-10-21（`event_search` 物化 FTS 索引）：基线 241317 → 247241 字节 ⇒
// `a7a511c0179c92e0`。复算时发现 HEAD 上常量已与文件脱节（241317 字节的实际指纹是
// `9d1a3c08514b3bb0`，常量仍是 `0055b1f8de02eeda`）—— 又有一笔改基线的提交没同步本
// 常量，本行同时修掉这个既有红。
// 2026-10-22（W4 第一层 `2358c0f5a`：房间/消息搜索改 ILIKE + `pg_trgm` 表达式索引，
// `event_search` 补 trgm 索引）：基线 247241 → 247716 字节 ⇒ FNV-1a 64 = `f151aaa3c500793e`。
// 自检：复算改动前的 `2358c0f5a^:migrations/…v12.sql`（247241 字节）得 `a7a511c0179c92e0`，
// 与改动前常量逐字节吻合，证明哈希实现未变后才取新值。
// 2026-10-23（W6 批次 4：删 `notification_delivery_log`、`user_locks` 两张零引用表与
// `users` 三个密码生命周期列）：基线 247716 → 245636 字节 ⇒ FNV-1a 64 =
// `90f2bf165cb2f005`。自检：复算改动前的 `HEAD:migrations/…v12.sql`（247716 字节）得
// `f151aaa3c500793e`，与改动前常量逐字节吻合，证明哈希实现未变后才取新值。
// 2026-10-26（tags 收口：为只有 `room_tags` 的存量补 `m.tag` 幂等回填）：基线 245636 →
// 247657 字节 ⇒ FNV-1a 64 = `1694426daf4fb659`。自检：复算改动前的
// `aeb48b283^:migrations/…v12.sql`（245636 字节）得 `90f2bf165cb2f005`，
// 与改动前常量逐字节吻合，证明哈希实现未变后才取新值。
// 2026-10-27（缩略图索引闭环：`thumbnails` 补 `is_animated` 列与 `uq_thumbnails_variant`
// 唯一索引，并把该索引登记进 v11-10 `uq_%` 清理 DO 块的例外清单）：基线 247657 →
// 248615 字节 ⇒ FNV-1a 64 = `5abd723ba9424fd6`。自检：复算改动前的
// `1ab01c9a9^:migrations/…v12.sql`（247657 字节）得 `1694426daf4fb659`，
// 与改动前常量逐字节吻合，证明哈希实现未变后才取新值。
// 2026-10-29（UG-7 联邦置顶：摘掉 `room_sticky_events.user_id` → `users.user_id` 外键，
// 让联邦 EDU 以裸 origin 落"房级行"；建表处删约束 + 尾部补一条
// `DROP CONSTRAINT IF EXISTS` 让存量库/测试模板也能收敛）：基线 248615 →
// 250174 字节 ⇒ FNV-1a 64 = `04fe5b9e7cd338c7`。自检：复算改动前的
// `HEAD:migrations/…v12.sql`（248615 字节）得 `5abd723ba9424fd6`，
// 与改动前常量逐字节吻合，证明哈希实现未变后才取新值。
// 2026-10-29（UG-7 补第二道闸门：v11-02 的 `ck_%I_user_id_format` 循环给该表生成的
// `ck_room_sticky_events_user_id_format` 只接受 Matrix id，裸 origin 的房级行被 23514
// 拒绝 ⇒ 同一段尾部按表 DROP 后重声明为「Matrix id 或裸 server name」）：基线
// 250174 → 251100 字节 ⇒ FNV-1a 64 = `927f107dfec99a29`。自检：复算改动前常量
// `04fe5b9e7cd338c7` 那个版本（250174 字节）时，测试模板名实测即为
// `test_isolation_template_04fe5b9e7cd338c7`（运行期证据）；另复算 `HEAD`（248615
// 字节）得 `5abd723ba9424fd6`，与上一轮记录吻合。
// 2026-10-29（UG-7 catch-up：`room_sticky_events.revision` + 新表
// `room_sticky_event_destinations` 承载 per-destination 补发游标，尾部补幂等
// ALTER/回填/索引）：基线 251100 → 254571 字节 ⇒ FNV-1a 64 = `5693201fe10bed35`。
// 自检：复算改动前的 `HEAD:migrations/…v12.sql`（251100 字节）得 `927f107dfec99a29`，
// 与改动前常量逐字节吻合，证明哈希实现未变后才取新值。
// 2026-11-06（BE-12：`idx_events_sync_covering` 的 INCLUDE 去掉 `content`，避免 btree
// v4 单索引元组 2704B 上限让大事件写不进去；旧定义在基线重放时由 DO 块重建）：基线
// 254571 → 255874 字节 ⇒ FNV-1a 64 = `040353c24e20c141`。自检：复算改动前的
// `HEAD:migrations/…v12.sql`（254571 字节）得 `5693201fe10bed35`，
// 与改动前常量逐字节吻合，证明哈希实现未变后才取新值。
// 2026-11-09（通知幂等闭环：`notifications` 补部分唯一索引
// `uq_notifications_user_event_unread (user_id, event_id) WHERE 未读`，供
// `record_room_event_notifications` 的 `ON CONFLICT DO NOTHING` 仲裁；并把该索引登记进
// v11-10 `uq_%` 清理 DO 块的例外清单 —— 否则该块会把索引建完就删掉，ON CONFLICT 报 42P10）：
// 基线 255874 → 257123 字节 ⇒ FNV-1a 64 = `64dcf2a96c3ccf11`。自检：复算改动前的
// `HEAD:migrations/…v12.sql`（255874 字节）得 `040353c24e20c141`，
// 与改动前常量逐字节吻合，证明哈希实现未变后才取新值。
// 2026-11-10（D20：`devices` 主键改为 `(user_id, device_id)`，三个设备外键改复合
// `ON DELETE CASCADE`，并加幂等 DO 块迁移旧库）：基线 257123 → 259775 字节 ⇒
// FNV-1a 64 = `06266ea26f48bfbb`。自检：复算改动前的 `HEAD:migrations/…v12.sql`
// （257123 字节）得 `64dcf2a96c3ccf11`，与改动前常量逐字节吻合，证明哈希实现未变后才取新值。
// 同日补 `idx_devices_device_id`（复合主键不再携带 device_id 前缀索引）：259775 → 260123
// 字节 ⇒ `5c7f1e0c449268fa`。
// 2026-11-12（B5：基线补记 v12.0.3 分片索引自愈说明，并同步好友域 W5 索引改动）：
// baseline 262564 → 263021 字节 ⇒ 按 R10 第①条独立复算 FNV-1a 64 得 `c78e9ee4a7cf8dc7`。
// 自检：复算改动前的 `HEAD:migrations/…v12.sql`（262564 字节）得 `005fdb83213e0aa5`，
// 与当时的常量 `5c7f1e0c449268fa` 不一致 —— W5 索引改动（`785d10653`）合入基线时漏同步本常量，
// 本次一并纠正。
// 2026-11-14（B7/B9 基线自愈：`room_type` 列 + token 唯一键改 token + 旧索引 DROP）：
// baseline 263021 → 265522 字节 ⇒ 按 R10 第①条独立复算 FNV-1a 64 得 `f159b11a69fdbdc2`。
// 自检：复算改动前的 `HEAD:migrations/…v12.sql`（264160 字节）得 `49cb0bb1193742d3`，
// 与当时的常量 `c78e9ee4a7cf8dc7` 不一致（该值对应 `HEAD~1` 的 263021 字节）——
// B7/B9 合入基线时（`8edc4113f`）漏同步本常量，本次一并纠正。
// 2026-12-02（B10：阅后即焚三表 `burn_events` / `burn_event_media` /
// `burn_redaction_jobs` 与索引合入基线）：baseline 265522 → 266662 字节 ⇒
// 按 R10 第①条独立复算 FNV-1a 64 得 `400226b38a171683`。
// 自检：复算改动前的 `HEAD:migrations/…v12.sql`（265522 字节）得 `f159b11a69fdbdc2`
// 与当时的常量一致；`f0666099` 合入三表时漏同步本常量，本次一并纠正。
// 2026-12-02（P1-3：`burn_after_read_pending.next_retry_ts` 列）：
// baseline 266662 → 267934 字节 ⇒ 按 R10 第①条独立复算 FNV-1a 64 得
// `8cc404eefe6a31a5`。自检：复算改动前的 `HEAD:migrations/…v12.sql`
// （266662 字节）得 `400226b38a171683`，与当时的常量一致。
// 2026-12-06（STO-34a：删除 `event_edges` 关系表、其两个 FK 与两个索引，
// 改以 `events.prev_events` JSONB 为 DAG 唯一来源，并新增
// `idx_events_prev_events_gin`）：baseline 274732 → 271119 字节 ⇒
// 按 R10 第①条独立复算 FNV-1a 64 得 `9d2d1b2815e79925`。自检：复算改动前的
// `HEAD:migrations/…v12.sql`（274732 字节）得 `4e8a07bba1b900d4`，与上一提交
// （修正 2026-12-02 起六次漏同步）的常量一致。
// 2026-12-06（批次 2 遗留：STO-26 给 `federation_access_stats` 补
// `total_response_time_ms` / `timed_requests` 两列，STO-23 新增
// `federation_blacklist_config` 键值表，使 `get_config*` 成为真实持久化配置）：
// baseline 271380 → 272376 字节 ⇒ 按 R10 第①条独立复算 FNV-1a 64 得
// `7f8e702933faf620`。自检：复算改动前的 `HEAD:migrations/…v12.sql`
// （271380 字节）得 `792db1630e6032e1`，与当时的常量一致。
// 2026-12-06（2-R1：为 `event_receipts` / `event_receipts_stream` /
// `notifications` 补 room/user 外键（ON DELETE CASCADE），新增存量库 NOT VALID
// 补加块与两个 user_id 索引）：baseline 272376 → 275332 字节 ⇒ 按 R10 第①条
// 独立复算 FNV-1a 64 得 `ee69de61a3023fb5`。自检：复算改动前的
// `HEAD:migrations/…v12.sql`（272376 字节）得 `7f8e702933faf620`，与当时的常量一致。
// 2026-12-06（STO-34b 阶段 1：`room_memberships` 改为 HASH(room_id) 分区表，
// 主键改 `(room_id, id)`，新增 `room_memberships_id_seq` 序列与 16 个分区守卫块）：
// baseline 275332 → 276742 字节 ⇒ 按 R10 第①条独立复算 FNV-1a 64 得
// `68be423e3b80f41d`。自检：复算改动前的 `HEAD:migrations/…v12.sql`
// （275332 字节）得 `ee69de61a3023fb5`，与当时的常量一致。
// 2026-12-07（STO-34b 阶段 2：`events` 改为 HASH(event_id) 16 分区表；两条
// `CREATE INDEX CONCURRENTLY` 改普通索引 —— 分区表不支持 CONCURRENTLY；新增
// 16 分区守卫块与存量库转换/验收脚本说明）：baseline 276742 → 278575 字节 ⇒
// 按 R10 第①条独立复算 FNV-1a 64 得 `a026e174461bef45`。自检：复算改动前的
// `HEAD:migrations/…v12.sql`（276742 字节）得 `68be423e3b80f41d`，与当时的常量一致。
// 2026-12-12：两件事共同改动了基线，一并在此登记。
// ① 守卫修复：`2510fef7d` 拆分源文件后本文件 7 条断言失效（`COMMON` 指向已不
//    存在的单文件、`ROOT` 的 clone 委托已移入 `template_clone.rs`）；
// ② 补记 ARCH-06（`33b7cbabf`，42 处可空 `updated_ts` 收敛为 `NOT NULL DEFAULT`）
//    的漏同步：基线 278575 → 284081 字节，按 R10 第①条独立复算
//    `HEAD:migrations/…v12.sql` 得 `59714778ce708c64`（main 自那次提交起本守卫即为红）。
// 本批（PRF-10：为 `event_receipts_stream` / `worker_events` / `spam_check_results` /
// `device_lists_changes` / `device_lists_stream` 补 `created_ts` 单列索引，对齐
// `pruning.rs` 的 `created_ts < $1` 清理谓词）改动后 285095 字节 ⇒ 取新值
// `09ea16c841abd6aa`。
// ③ IMP-01（MSC2228 自毁事件）新增 `event_self_destruct` 表与
//    `idx_event_self_destruct_due` 部分索引，基线 288541 → 290248 字节
//    ⇒ 取新值 `7d460f9e32eb4d2c`。顺带修正：`3719a0892`（ERR-03）改基线后未同步本常量，
//    该守卫自那次提交起一直为红（`HEAD` 实测 `619d61d9eb1842ec`），本次一并收口。
// ④ 上一条的 290248 / `7d460f9e32eb4d2c` 是**落盘前的中间态**：`f6f0ff539` 实际提交的
//    基线是 290644 字节，独立复算 `HEAD:migrations/…v12.sql` 得 `afedb3ad73964c25`
//    （FNV-1a 64，与下面测试相同的算法）—— 该守卫自 `f6f0ff539` 起即为红。本次按实测收口。
// ⑤ `8fbec9947`（存量库 updated_ts 收敛为 NOT NULL，修管理注册 500）在基线末尾追加
//    `DO $$ … $$` 自愈块与 `saml_logout_requests` 两列，290644 → 294393 字节 ⇒
//    取新值 `b317a71760634843`。R10 自检：复算改动前 `HEAD~1` 的 290644 字节得
//    `afedb3ad73964c25`，与本条改动前的常量逐字节一致。
// ⑥ ARCH-04（`docs/audit/ARCH04_EVENTS_ARCHIVE_PLAN_2026-12-15.md` S1）新增
//    `event_archive_manifests` 表与 3 个索引（2 个 `idx_` + 1 个部分唯一 `uq_`），
//    基线 294393 → 295956 字节 ⇒ 取新值 `5ac8a67491fa7826`。R10 自检：复算改动前
//    `HEAD` 的 294393 字节得 `b317a71760634843`，与本条改动前的常量一致。
// ⑦ K-40（`spaces.space_id` 对齐真实 `room_id`）：`spaces` 表 `room_id` 收紧为
//    `NOT NULL` 并内联 `uq_spaces_room_id` / `ck_spaces_space_id_is_room_id`，文件
//    末尾追加旧伪空间 `!space_<uuid>` 的存量数据收敛 DO 块，基线 295956 → 300570
//    字节 ⇒ 取新值 `a844580e19bfc829`。R10 自检：复算改动前 `HEAD` 的 295956 字节得
//    `5ac8a67491fa7826`，与本条改动前的常量一致。
const EXPECTED_BASELINE_FINGERPRINT: &str = "a844580e19bfc829";

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{path} must be readable: {error}"))
}

/// [`COMMON`] 下全部生产代码（每个文件先按 [`production_half`] 截断，再按文件名排序拼接）。
///
/// 拼接**在截断之后**是刻意的：`mod.rs` 的 `#[cfg(test)] mod tests;` 排在
/// `template_build.rs` 之前，若先拼接再截断，`build_template` 会被一起切掉，守卫 3
/// 就会以"找不到 build_template"误报。
fn read_common() -> String {
    let mut files: Vec<std::path::PathBuf> = fs::read_dir(COMMON)
        .unwrap_or_else(|error| panic!("{COMMON} must be readable: {error}"))
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|extension| extension.to_str()) == Some("rs"))
        .collect();
    files.sort();
    assert!(files.len() > 1, "{COMMON} must hold the split module files, found {}", files.len());
    files.iter().map(|path| production_half(&read(&path.to_string_lossy())).to_string()).collect::<Vec<_>>().join("\n")
}

/// The non-`#[cfg(test)]` half of a fixture: the code that actually runs when a
/// test calls the fixture.
///
/// Guard 1 needs this because `synapse-storage`'s `#[cfg(test)]` module
/// legitimately unit-tests the shared `split_sql_statements` parser against
/// literal SQL. That is not a per-test baseline replay, so a whole-file
/// `contains` check would fail on correct code.
///
/// The marker must be a **real attribute** (the only non-whitespace text on its
/// line), not a mention inside a doc comment — `synapse-storage/src/test_isolation.rs`
/// documents its `#[cfg(test)]` reachability in its module docs, and a naive
/// `find` would truncate the production half to the first 7 lines, silently
/// disabling every negative assertion this guard makes on that file. That is
/// the exact failure mode `AGENTS.md` rule 8 describes for guards that stop
/// measuring what they claim to measure.
///
/// The marker must also be **item-level** (see [`cfg_test_introduces_an_item`]).
/// A statement-level gate — the `#[cfg(test)] crate::test_exit_hook::ensure();`
/// idiom that keeps test-only setup out of production builds — sits *inside* a
/// production function. Truncating there does not cut at a test boundary: it
/// cuts halfway through `prepare_isolated_test_pool`, so the anchor check fires
/// and the fixture looks broken while the code is correct.
fn production_half(src: &str) -> &str {
    for (i, marker) in src.match_indices("#[cfg(test)]") {
        let line_start = src[..i].rfind('\n').map_or(0, |newline| newline + 1);
        if src[line_start..i].trim().is_empty() && cfg_test_introduces_an_item(src, i + marker.len()) {
            return &src[..i];
        }
    }
    src
}

/// Tokens that begin a Rust **item** whose definition follows an attribute.
///
/// A `#[cfg(test)]` attribute ends the production half only when it introduces
/// one of these. A statement-level gate introduces a statement instead, and
/// truncating on it would end the window mid-function.
const CFG_TEST_ITEM_HEADS: [&str; 15] = [
    "pub ", "pub(", "fn ", "async ", "mod ", "impl ", "struct ", "enum ", "trait ", "type ", "const ", "static ",
    "use ", "extern ", "unsafe ",
];

/// Whether the `#[cfg(test)]` ending at byte `marker_end` introduces an item.
///
/// Stacked attributes (`#[cfg(test)]` followed by `#[path = "…"]`, as in
/// `synapse-common/src/test_schema_guard.rs`) and doc lines are skipped before
/// the item itself is inspected, and the attribute's own line is considered in
/// case rustfmt ever puts the item on it.
fn cfg_test_introduces_an_item(src: &str, marker_end: usize) -> bool {
    let tail = &src[marker_end..];
    let same_line = tail.split('\n').next().unwrap_or("");
    for raw in std::iter::once(same_line).chain(tail.lines().skip(1)) {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("#[") || line.starts_with("//") {
            continue;
        }
        return CFG_TEST_ITEM_HEADS.iter().any(|head| line.starts_with(head));
    }
    false
}

/// A production symbol every fixture's window must still contain.
///
/// Truncating at the first real `#[cfg(test)]` is correct for the fixtures whose
/// test module legitimately sits at the end, but it is also the weak edge sweep
/// B18 names: a *small* `#[cfg(test)]` item near the top of the file ends the
/// window before the production code, and then every negative assertion below
/// passes vacuously against a comment-sized prefix. Pinning a known production
/// anchor turns that silent shrink into a red test.
fn production_anchor(path: &str) -> &'static str {
    if path == STORAGE {
        "pub async fn isolated_test_pool"
    } else if path == SERVICES {
        "pub async fn prepare_isolated_test_pool"
    } else if path == ROOT {
        "synapse_common::test_isolation::clone_schema_from_template"
    } else {
        panic!("no production anchor registered for {path}")
    }
}

/// [`production_half`] plus the non-vacuity control above.
fn production_half_checked(path: &str) -> String {
    let source = read(path);
    let production = production_half(&source).to_string();
    let anchor = production_anchor(path);
    assert!(
        production.contains(anchor),
        "{path}: `production_half` stopped before `{anchor}` — an earlier `#[cfg(test)]` item \
         shrank the window, so the negative assertions that follow would pass vacuously (sweep \
         B18). Remove the foreign `#[cfg(test)]` item from the production half, or register the \
         fixture's new production anchor in `production_anchor`."
    );
    production
}

/// Column-0 spellings that start (or end) a top-level item, used to bound the
/// slice returned by [`item_body`].
///
/// The keyword allowlist is a heuristic and can never be complete, so a
/// column-0 `}` is also a stop: rustfmt closes every top-level item's body with
/// `}` in column 0, while inner blocks are indented. That single rule keeps the
/// window honest even for an item form this list has not learned yet
/// (`macro_rules!`, `extern `, `unsafe `, `pub(crate) `, …).
const ITEM_HEADS: [&str; 20] = [
    "pub ",
    "pub(",
    "fn ",
    "async ",
    "impl ",
    "struct ",
    "enum ",
    "mod ",
    "use ",
    "const ",
    "static ",
    "type ",
    "trait ",
    "macro_rules!",
    "extern ",
    "unsafe ",
    "#[",
    "///",
    "//!",
    "}",
];

/// Slice `src` from the line containing `marker` up to (but not including) the
/// next top-level item or the column-0 `}` that closes the item.
///
/// Guard 4 must inspect **only** the body of `prepare_isolated_test_pool`:
/// `synapse-services/src/test_utils.rs` also owns the unrelated shared-pool
/// path (`prepare_shared_test_pool` -> `init_template_schema`), whose body must
/// not be able to satisfy or violate this guard. A whole-file `contains` check
/// would therefore be over-broad. Stopping at the column-0 `}` (or, for
/// an item that has none, the next column-0 keyword) keeps the window tight
/// without hand-maintained line numbers, and still includes the function's last
/// statement before its closing brace.
fn item_body<'a>(src: &'a str, marker: &str) -> &'a str {
    let start = src.find(marker).unwrap_or_else(|| panic!("source must contain `{marker}`"));
    // Walk line by line after the marker's own line; stop at the first
    // non-empty, non-indented line that starts a top-level item.
    let after_marker_line = src[start..].find('\n').map_or(src.len(), |i| start + i + 1);
    let mut end = src.len();
    let mut pos = after_marker_line;
    while pos < src.len() {
        let line_end = src[pos..].find('\n').map_or(src.len(), |i| pos + i + 1);
        let trimmed = src[pos..line_end].trim_end_matches(['\n', '\r']);
        let unindented = !trimmed.is_empty() && !trimmed.starts_with(' ') && !trimmed.starts_with('\t');
        if unindented && ITEM_HEADS.iter().any(|head| trimmed.starts_with(head)) {
            end = pos;
            break;
        }
        pos = line_end;
    }
    &src[start..end]
}

/// Remove `//` line comments and `/* */` block comments, leaving string
/// literals intact.
///
/// Guard 4 must test *code*, not prose: `prepare_isolated_test_pool` carries an
/// in-body note about the initializer block that was removed there, and a naive
/// `contains` would fail on that comment while a real re-added call would be
/// equally invisible under a comment-only check.
fn strip_rust_comments(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if c == '"' {
            out.push(c);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                if chars[i] == '"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Returns the inner expression text so that `fixture_baseline_sql`
/// can parse `include_str!` paths from it.
fn baseline_concat_body(path: &str) -> String {
    let src = read(path);

    // Try to find a `concat!(include_str!(...))` wrapper first.
    for (offset, _) in src.match_indices("concat!(") {
        let open = offset + "concat!".len();
        let body = balanced_parens(&src, open);
        if body.contains("include_str!") {
            return body.to_string();
        }
    }

    // Fall back to bare `include_str!(...)` — fixtures may use direct
    // include_str! without a concat! wrapper. Only the first occurrence is
    // considered, matching the `concat!` search above.
    if let Some((offset, _)) = src.match_indices("include_str!(").next() {
        let open = offset + "include_str!".len();
        let close = src[open..]
            .find(')')
            .map_or_else(|| panic!("{path}: unterminated include_str! invocation"), |offset| open + offset);
        // Return the raw `include_str!(...)` text so fixture_baseline_sql
        // can parse the path argument and resolve it against the directory.
        return src[offset..close + 1].to_string();
    }

    panic!("{path} must build its baseline with a `concat!` or `include_str!` of migrations");
}

/// Return the text between the `(` at `open` (byte index) and its matching `)`.
///
/// Skips over string literals so a `)` inside a path can never close the block
/// early.
fn balanced_parens(src: &str, open: usize) -> &str {
    let bytes = src.as_bytes();
    assert_eq!(bytes[open], b'(', "balanced_parens must start on an opening parenthesis");
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return &src[open + 1..i];
                }
            }
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        break;
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unbalanced parentheses in source");
}

/// FNV-1a 64 over `bytes` — the hash `synapse_common::test_isolation` uses to
/// name the baseline template.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// [`fnv1a64`] as the 16 lowercase hex chars that end the template schema name.
fn fingerprint_hex(sql: &str) -> String {
    format!("{:016x}", fnv1a64(sql.as_bytes()))
}

/// Read the Rust string literal starting at byte `open` (which must be `"`),
/// returning its decoded contents and the byte index just past the closing `"`.
///
/// Only escapes that can plausibly appear in a baseline `concat!` are decoded;
/// anything else panics rather than silently hashing the wrong string.
fn read_string_literal(path: &str, src: &str, open: usize) -> (String, usize) {
    let bytes = src.as_bytes();
    assert_eq!(bytes.get(open), Some(&b'"'), "{path}: expected a string literal at byte {open}");
    let mut decoded = String::new();
    let mut i = open + 1;
    let mut chunk_start = i;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                decoded.push_str(&src[chunk_start..i]);
                return (decoded, i + 1);
            }
            b'\\' => {
                decoded.push_str(&src[chunk_start..i]);
                i += 1;
                let escaped = *bytes.get(i).unwrap_or_else(|| panic!("{path}: unterminated string literal"));
                match escaped {
                    b'n' => decoded.push('\n'),
                    b'r' => decoded.push('\r'),
                    b't' => decoded.push('\t'),
                    b'0' => decoded.push('\0'),
                    b'\\' => decoded.push('\\'),
                    b'"' => decoded.push('"'),
                    b'\'' => decoded.push('\''),
                    other => panic!(
                        "{path}: unsupported escape `\\{}` in a baseline string literal; teach \
                         `read_string_literal` about it so the fingerprint stays honest",
                        char::from(other)
                    ),
                }
                i += 1;
                chunk_start = i;
            }
            _ => i += 1,
        }
    }
    panic!("{path}: unterminated string literal");
}

/// Evaluate a fixture's baseline `concat!` the way the compiler does:
/// `include_str!("…")` arguments become the contents of the file they name
/// (resolved relative to the fixture), and string literals contribute their
/// decoded text. Whitespace, commas and everything else is ignored, exactly as
/// `concat!` ignores it.
///
/// Reading the fixture's *expression* — rather than asserting its text shape —
/// is what makes guard 5 property-based: a leading, embedded or trailing
/// separator, a reversed order, or a pointer to a different migration all
/// change the resulting string and therefore its fingerprint. A rename that
/// keeps the content and the order intact does not, so a harmless rename
/// passes.
fn fixture_baseline_sql(path: &str) -> String {
    let body = baseline_concat_body(path);
    let directory = std::path::Path::new(path).parent().expect("fixture path must have a parent");
    let bytes = body.as_bytes();
    let mut sql = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if body[i..].starts_with("include_str!(") {
            let open = i + "include_str!".len();
            let close = body[open..]
                .find(')')
                .map_or_else(|| panic!("{path}: unterminated include_str! invocation"), |offset| open + offset);
            let (argument, _) = read_string_literal(path, &body, open + 1);
            let resolved = directory.join(argument);
            sql.push_str(&read(resolved.to_str().expect("migration path must be UTF-8")));
            i = close + 1;
            continue;
        }
        if bytes[i] == b'"' {
            let (literal, next) = read_string_literal(path, &body, i);
            sql.push_str(&literal);
            i = next;
            continue;
        }
        i += 1;
    }
    sql
}

/// Guard 1: every fixture delegates the shared work to `synapse-common`.
///
/// If any fixture goes back to its own implementation — `synapse-storage`
/// replaying the baseline per test, `synapse-services` filling an empty schema
/// with `DatabaseInitService`, `src/test_utils.rs` resurrecting its ~170-line
/// hand-rolled clone — the other guards' invariants no longer describe the code
/// that actually runs, and the divergence starts again.
///
/// The positive `contains` checks alone are not enough: a fixture can keep
/// calling the shared module *and* re-add the historical per-test baseline
/// replay (`for stmt in …split_sql_statements(baseline_sql) { … }`), which is
/// the exact regression this plan removed. Both replay signals are therefore
/// asserted absent, on the production half of each fixture (see
/// [`production_half`]).
///
/// `ROOT` is the only fixture that does NOT delegate `ensure_template_schema`:
/// the CI script `scripts/ci/prepare_test_db.sh` seeds the pinned
/// `TEST_DB_TEMPLATE_SCHEMA` template directly, so ROOT's template is a
/// guarantee of the environment, not of this function. ROOT must still
/// delegate clone — a hand-rolled clone there is the third implementation this
/// guard exists to prevent.
///
/// `STORAGE` no longer names either primitive: the per-test pool lifecycle
/// (`IsolatedTestPool`) moved into `COMMON`, because a `#[cfg(test)]` module in
/// a dependency crate is invisible to sibling crates' fixtures — which is how
/// `synapse-e2ee` ended up hand-rolling a pool against `public`. STORAGE is now
/// a thin adapter and is asserted to go through the shared pool instead.
#[test]
fn every_fixture_delegates_clone_to_the_shared_module() {
    // The shared module is the one implementation: it owns both the template
    // builder and the clone. Asserting them on COMMON keeps the guard honest
    // after the pool moved here.
    let common = read_common();
    for symbol in ["pub async fn ensure_template_schema", "pub async fn clone_schema_from_template"] {
        assert!(common.contains(symbol), "{COMMON} must own `{symbol}` — it is the single implementation");
    }

    // storage now reaches the primitives through the shared pool wrapper.
    let storage = read(STORAGE);
    assert!(
        storage.contains("IsolatedTestPool"),
        "{STORAGE} must build its per-test pool through the shared `IsolatedTestPool` (the shared \
         module is the single implementation of the pool lifecycle)"
    );

    // services drives the shared primitives directly.
    let services = read(SERVICES);
    for symbol in [
        "synapse_common::test_isolation::clone_schema_from_template",
        "synapse_common::test_isolation::ensure_template_schema",
    ] {
        assert!(services.contains(symbol), "{SERVICES} must delegate to `{symbol}`");
    }

    // ROOT cannot delegate template building (the CI script pre-builds the
    // pinned template) but must delegate the clone.
    let root = read(ROOT);
    assert!(
        root.contains("synapse_common::test_isolation::clone_schema_from_template"),
        "{ROOT} must clone its per-test schema from the shared template module"
    );

    for path in [ROOT, STORAGE, SERVICES] {
        let production = production_half_checked(path);
        assert!(
            !production.contains("split_sql_statements"),
            "{path} must not replay the baseline per test (it must delegate to the shared clone)"
        );
        assert!(
            !production.contains("for stmt in"),
            "{path} must not loop over baseline statements per test (it must delegate to the shared \
             clone); a fixture has no legitimate reason for that loop"
        );
    }
}

/// Guard 1b: no fixture carries a second clone implementation.
///
/// The shared template builder is the sole owner of
/// `CREATE TABLE %I.%I (LIKE %I.%I INCLUDING ALL)` — the single-round-trip
/// table copy. A fixture that re-introduces that literal has resurrected the
/// hand-rolled clone: the one this plan removed from `src/test_utils.rs` was a
/// 170-line DO block that combined that `LIKE ... INCLUDING ALL` with an index
/// rename loop, a seed-copy loop, a sequence re-bind loop and a view-recreation
/// loop, and it silently diverged from the shared implementation on foreign
/// keys, triggers and functions. Re-adding it here would be a regression of
/// the exact §2 finding.
///
/// `COMMON` is deliberately excluded: it *is* the implementation and must keep
/// the literal (Guard 2 asserts that). The exclusion list is a design choice,
/// not an oversight.
#[test]
fn no_fixture_resurrects_a_hand_rolled_clone() {
    for path in [ROOT, STORAGE, SERVICES] {
        let production = production_half_checked(path);
        assert!(
            !production.contains("LIKE %I.%I INCLUDING ALL"),
            "{path} must not contain the shared clone's `LIKE ... INCLUDING ALL` DDL: a fixture \
             that emits it is a second clone implementation and diverges from the shared module"
        );
        assert!(
            !production.contains("CREATE SEQUENCE IF NOT EXISTS"),
            "{path} must not hand-roll sequence re-binding — the shared clone owns that"
        );
        assert!(
            !production.contains("pg_get_triggerdef"),
            "{path} must not hand-roll trigger cloning — the shared clone owns that"
        );
    }
}

/// Guard 2: the shared module exists, is exported, and keeps its mechanisms.
///
/// Deleting or renaming any of these symbols is how the unification gets
/// undone: an unexported module (or a dropped advisory lock / readiness
/// marker) reintroduces concurrent template builds, and a dropped
/// single-round-trip `LIKE ... INCLUDING ALL` reintroduces the per-statement
/// replay this plan removed.
#[test]
fn the_shared_module_exists_is_exported_and_keeps_its_mechanisms() {
    // Comment-stripped: `// pub mod test_isolation;` must not satisfy an export
    // guard that claims the module *is* exported (sweep B18). A commented-out
    // declaration is exactly the shape a "temporarily disabled" export takes.
    let lib = strip_rust_comments(&read(COMMON_LIB));
    assert!(lib.contains("pub mod test_isolation;"), "synapse-common must export the shared test-isolation module");

    let src = read_common();
    for symbol in ["ensure_template_schema", "clone_schema_from_template", "pg_advisory_lock"] {
        assert!(src.contains(symbol), "{COMMON} must keep `{symbol}`");
    }
    assert!(
        src.contains("CREATE TABLE %I.%I (LIKE %I.%I INCLUDING ALL)"),
        "{COMMON} must keep the single-round-trip `LIKE ... INCLUDING ALL` clone"
    );
}

/// Guard 2b: the clone reads sequence metadata from `pg_sequence`, never from
/// the `pg_sequences` view.
///
/// `pg_sequences` is a view over `pg_sequence JOIN pg_class`; a filter on its
/// `schemaname` column cannot be pushed below that join, so the planner runs one
/// `Seq Scan on pg_class (relkind = 'S')` **per sequence-defaulted column of the
/// chunk**. The cost therefore scales with (every sequence in the database) x
/// (922 defaulted columns in the v12 template), not with the chunk: measured
/// 2026-12-08 on a database holding 116 leaked schemas (9,812 sequences), one
/// phase-1c query took 1,835 ms and read 868,740 buffers, and a storage CRUD
/// test spent 120-196 s in its clone. Reading `pg_sequence` by `seqrelid` is
/// the same answer (verified equal for all 9,812) in 0.6 ms.
#[test]
fn the_clone_never_reads_the_pg_sequences_view() {
    // Comment-stripped: the call site's own explanation names the view.
    let src = strip_rust_comments(&read_common());
    assert!(
        !src.contains("pg_sequences"),
        "{COMMON} must read sequence metadata from `pg_sequence` by `seqrelid`; the `pg_sequences` view \
         seq-scans pg_class once per defaulted column"
    );
}

/// Guard 2c: phase 1d probes `pg_constraint` by `conrelid`, never by
/// `conindid` alone.
///
/// `pg_constraint` has no index on `conindid`, so an anti-join keyed on it
/// alone can only be a `Seq Scan on pg_constraint` **per outer row**. The
/// planner picks exactly that for a clone: the schema was created moments ago
/// and has no statistics, so the outer side is estimated at 1 row while a
/// chunk really has a few hundred indexes. Measured 2026-12-08 on a database
/// whose catalog had grown with months of test churn (`pg_constraint` 281 MB):
/// 11 phase-1d queries took 44.7 s of a 47.7 s clone, the slowest 16.1 s. On a
/// fresh database the same plan is cheap, which is why a fresh CI never sees
/// it. Adding `conrelid` (indexed by `pg_constraint_conrelid_index`) keeps the
/// answer identical for table constraints and gives the planner an index scan.
#[test]
fn phase_1d_never_probes_pg_constraint_by_conindid_alone() {
    let src = strip_rust_comments(&read_common());
    let mut probes = 0;
    let mut rest = src.as_str();
    while let Some(at) = rest.find("conindid =") {
        probes += 1;
        let window = &rest[at.saturating_sub(120).min(rest.len())..at + "conindid =".len() + 40];
        assert!(
            window.contains("conrelid"),
            "{COMMON} probes `pg_constraint` by `conindid` without `conrelid`: that column is \
             unindexed, so the anti-join seq-scans pg_constraint once per row"
        );
        rest = &rest[at + "conindid =".len()..];
    }
    // The guard must not pass by finding nothing: phase 1d has exactly two
    // such probes, one per side of the index pairing.
    assert_eq!(probes, 2, "phase 1d is expected to pair indexes with two `conindid` probes");
}

/// Guard 3: the per-test hot path is one clone, not a statement-by-statement
/// baseline replay.
///
/// `build_template` legitimately parses the baseline once with
/// `split_sql_statements` when it builds the shared template — that call is the
/// one-time cost the unification bought. The hazard is a *second* call site on
/// the per-test path: that is the 4.4s-per-test replay coming back, and because
/// it would sit next to the clone it is easy to add by accident.
///
/// This deliberately does not use the weak literal
/// `for stmt in split_sql_statements(baseline_sql)` check: the real one-time
/// call passes `&baseline_sql`, so that literal is vacuously absent and would
/// guard nothing. Instead: exactly one production call site, it must be inside
/// `build_template`, and the clone path must not mention the parser at all.
#[test]
fn the_clone_path_does_not_replay_the_baseline_per_test() {
    let src = read_common();
    let production = production_half(&src);

    assert!(
        production.contains("CREATE TABLE %I.%I (LIKE %I.%I INCLUDING ALL)"),
        "the per-test hot path must be the single `LIKE ... INCLUDING ALL` clone"
    );

    let calls = production.matches("split_sql_statements(").count();
    let definitions = production.matches("pub fn split_sql_statements(").count();
    assert_eq!(definitions, 1, "{COMMON} must still define the parser exactly once");
    assert_eq!(
        calls - definitions,
        1,
        "{COMMON}: the production code must invoke `split_sql_statements` exactly once — the \
         one-time template build. A second call site is a per-test baseline replay (the ~4.4s/test \
         DDL storm this plan removed)."
    );

    // Positive control: the single call lives in the one-time template build,
    // so the count above is not satisfied by some unrelated call site. The
    // exact shape inside `build_template` is deliberately NOT pinned: a future
    // one-time `raw_sql(baseline)` optimisation would still be a single build
    // of the template, not a per-test replay, and must not fail this guard.
    let build = item_body(production, "async fn build_template");
    assert!(
        build.contains("split_sql_statements"),
        "the single `split_sql_statements` invocation must be inside the one-time `build_template`"
    );

    for marker in ["fn clone_statement", "pub async fn clone_schema_from_template"] {
        let body = item_body(production, marker);
        assert!(
            !body.contains("split_sql_statements"),
            "`{marker}` is on the per-test path and must clone the template, never replay the \
             baseline statement-by-statement"
        );
        assert!(!body.contains("for stmt in"), "`{marker}` must not loop over baseline statements per test");
    }
}

/// Guard 3b: the clone is emitted as **several** statements (one implicit
/// transaction each), with every chunk bounded to
/// [`synapse_common::test_isolation::CLONE_TABLES_PER_STATEMENT`] tables.
///
/// This is the structural fix for the CI failure this file's fixture caused:
/// the clone used to be one `DO` block, i.e. one transaction holding locks on
/// every template object from the first `LIKE` to the last trigger. Against the
/// GitHub `postgres:16` service container's default
/// `max_locks_per_transaction = 64`, four concurrent clones (CI runs
/// `--test-threads 4`) exhausted the shared lock table and the clone failed with
/// `out of shared memory` inside `prepare_media_test_pool` (measured 2026-09-20
/// on `postgres:16 -c max_locks_per_transaction=64`: `pg_locks` peaked at 23,313
/// rows and the media fixture failed with the exact CI message). The fix only
/// works if the statements stay separate: joining them back into one `raw_sql`
/// string re-wraps them in a single transaction, restores the lock peak and
/// brings the failure back.
///
/// It is deliberately a pure function test (no database): `clone_statements`
/// takes the table list as an argument, which is what makes the partition
/// inspectable here at all.
///
/// **RED-able:** replacing the `.chunks(CLONE_TABLES_PER_STATEMENT)` in
/// `clone_statements` with a single whole-list chunk makes `statements.len()`
/// 3 for one chunk (and the chunk-block count 1 instead of 4), so the
/// assertions below fail. That was verified by doing exactly that.
#[test]
fn clone_statements_split_the_clone_into_per_chunk_transactions() {
    use synapse_common::test_isolation::{clone_statements, SeedSource, CLONE_TABLES_PER_STATEMENT};

    // Three full chunks plus a partial fourth, so the expected chunk count is
    // not a function of the bound's exact value. The list is strictly larger
    // than one chunk, which is what makes the "more than one statement"
    // assertion below non-vacuous.
    let tables: Vec<String> = (0..CLONE_TABLES_PER_STATEMENT * 3 + 1).map(|i| format!("tbl_{i:04}")).collect();

    let statements = clone_statements("clone_schema", "template_schema", SeedSource::Everything, &tables)
        .expect("a valid table list must build clone statements");

    // RED-able non-vacuity: the pre-fix clone was exactly one statement.
    assert!(
        statements.len() > 1,
        "the clone must be split across more than one statement/transaction, got {} statement(s)",
        statements.len()
    );

    let chunk_blocks: Vec<&String> =
        statements.iter().filter(|statement| statement.contains("LIKE %I.%I INCLUDING ALL")).collect();
    assert_eq!(
        chunk_blocks.len(),
        4,
        "expected one phase-1 block per chunk of {} tables (3 full + 1 partial), got {}",
        CLONE_TABLES_PER_STATEMENT,
        chunk_blocks.len()
    );

    // The blocks that do not carry `LIKE ... INCLUDING ALL` must be exactly the
    // two global statements: the once-only unowned-sequence block and phase 2.
    assert_eq!(
        statements.len(),
        chunk_blocks.len() + 2,
        "beyond the chunk blocks there must be exactly the unowned-sequence statement and the \
         global phase-2 statement; got {} statement(s) for {} chunk block(s)",
        statements.len(),
        chunk_blocks.len()
    );

    // Every baseline table lands in exactly one chunk block, and no block covers
    // more than the bound. This is the property that bounds the locks a single
    // transaction can hold, so it is asserted per block rather than in aggregate.
    for table in &tables {
        let quoted = format!("'{table}'");
        let owners = chunk_blocks.iter().filter(|block| block.contains(&quoted)).count();
        assert_eq!(owners, 1, "table {table} must be cloned by exactly one chunk block, found {owners}");
    }
    for block in &chunk_blocks {
        let covered = tables.iter().filter(|table| block.contains(&format!("'{table}'"))).count();
        assert!(
            covered > 0 && covered <= CLONE_TABLES_PER_STATEMENT,
            "a phase-1 block must cover between 1 and {CLONE_TABLES_PER_STATEMENT} tables, got {covered}"
        );
    }

    // The global phase 2 must be the LAST statement: it is the one that needs
    // every table present and holding its copied rows (foreign keys, views and
    // materialized views).
    let last = statements.last().expect("the builder always emits a phase-2 statement");
    for marker in [
        "CREATE MATERIALIZED VIEW",
        "pg_get_viewdef",
        "ALTER TABLE %I.%I ADD CONSTRAINT",
        "pg_get_triggerdef",
        "pg_get_functiondef",
    ] {
        assert!(last.contains(marker), "the last statement must be the global phase 2; it is missing `{marker}`");
    }
    assert!(
        !last.contains("LIKE %I.%I INCLUDING ALL"),
        "phase 2 must not create tables — those come from the chunk statements that run first"
    );

    // Seed selection still reaches phase 1b, and the error contract is intact:
    // a non-identifier allowlist name must be an `Err`, never an empty clone.
    let only = clone_statements("clone_schema", "template_schema", SeedSource::Only(&["server_media_quota"]), &tables)
        .expect("a valid allowlist must build clone statements");
    let only_chunk = only
        .iter()
        .find(|statement| statement.contains("LIKE %I.%I INCLUDING ALL"))
        .expect("the allowlist clone must still emit its phase-1 block");
    assert!(
        only_chunk.contains("tablename IN ('server_media_quota')"),
        "phase 1b must still be restricted to the allowlist"
    );
    assert!(
        clone_statements("clone_schema", "template_schema", SeedSource::Only(&["x; DROP TABLE y"]), &tables).is_err(),
        "a non-identifier allowlist name must surface as Err, not be swallowed"
    );
}

/// Guard 4: `prepare_isolated_test_pool` does not fill the schema with a
/// hand-rolled initializer.
///
/// The removed runtime initializer did not create every baseline table (notably
/// the retention tables), so an isolated schema built that way made unqualified
/// queries resolve against the shared `public` schema through
/// `search_path = <schema>, public` — the order-dependent `media::tests` /
/// `*::db_tests` failures.
///
/// ARC-04 deleted that initializer (`synapse-services/src/database_initializer/`)
/// outright and routed the shared-pool template through the one shared baseline
/// builder. The check stays as a tripwire against reintroducing it, so it is
/// still scoped to the function body: a whole-file `contains` would flag the
/// historical notes in the module header instead of the code that runs.
#[test]
fn prepare_isolated_test_pool_does_not_use_the_runtime_initializer() {
    let src = read(SERVICES);
    let body = item_body(&src, "pub async fn prepare_isolated_test_pool");

    // Non-vacuity controls: prove the window really is the whole function body
    // and not an empty or truncated slice. `ensure_test_schema_contract(...)`
    // runs mid-body, and `register_schema_cleanup(...)` / `Ok(pool)` are its
    // last two statements, immediately before the column-0 `}` that ends the
    // window. Requiring all three means the window reaches the true end of the
    // function, so a real call injected as the final statement cannot hide.
    assert!(
        body.contains("synapse_common::test_isolation::clone_schema_from_template"),
        "the extracted window must cover `prepare_isolated_test_pool`'s body"
    );
    assert!(
        body.contains("ensure_test_schema_contract")
            && body.contains("register_schema_cleanup")
            && body.contains("Ok(pool)"),
        "the extracted window must reach the end of `prepare_isolated_test_pool`: its final \
         statements are `ensure_test_schema_contract(...)`, then `register_schema_cleanup(...)`, \
         then `Ok(pool)`"
    );

    assert!(
        !strip_rust_comments(body).contains("DatabaseInitService"),
        "`prepare_isolated_test_pool` must not fill the isolated schema with the runtime \
         initializer: it does not create every baseline table, so queries silently fall back to \
         the shared `public` schema through search_path"
    );
}

/// Guard 5: the baseline string each fixture feeds the template builder must be
/// exactly the **single** v12 baseline file — that file's bytes, with nothing
/// added around them or between them.
///
/// The template schema name is `test_isolation_template_<FNV-1a 64 of the
/// baseline string>`. The v12-only input hashes to the constant below
/// (`9d2d1b2815e79925`). Extra text — a leading or trailing separator, an
/// additional `include_str!`, a pointer at a different migration — changes the
/// hash and silently builds a *second* full template, so the suite pays the whole
/// baseline rebuild again while believing it is sharing a template. Historical
/// two-file values, kept only as history: `7c3a89659a56940f`
/// (`v11 ++ extensions`), `a05fa4488475fe1d` (with a `"\n"` separator) and
/// `4137af770181767b` (reversed).
///
/// This is a property assertion, not a text heuristic. The repository-side
/// check pins the migration's bytes via `include_str!`; the
/// fixture-side check re-evaluates each fixture's `concat!` (string literals
/// included) and hashes the result, so a leading or trailing separator — which
/// an adjacency check misses — is caught exactly like an embedded one. Extra
/// bytes, a third migration, or a pointer at a different file are all caught
/// the same way; a rename that preserves content is not.
#[test]
fn baseline_fingerprint_is_the_single_v12_source() {
    assert_eq!(
        fingerprint_hex(V12),
        EXPECTED_BASELINE_FINGERPRINT,
        "the baseline fingerprint changed: the fixture must hash the v12 baseline byte-for-byte, \
         or a SECOND template is minted"
    );

    for path in [STORAGE, SERVICES].into_iter().chain(E2EE.iter().copied()).chain(FEDERATION.iter().copied()) {
        let baseline = fixture_baseline_sql(path);
        assert_eq!(
            fingerprint_hex(&baseline),
            EXPECTED_BASELINE_FINGERPRINT,
            "{path}: the baseline string passed to `ensure_template_schema` does not hash to the \
             expected template. It must be the v12 baseline with nothing added or \
             around them — a separator hashes to a05fa4488475fe1d, a reversal to 4137af770181767b \
             — otherwise the suite silently builds and keeps a SECOND full template instead of \
             reusing the existing one."
        );
    }
}

/// Guard 6: the seed allowlist must stay equal to what the baseline actually seeds.
///
/// `SeedSource::Everything` (what every production call site passes) copies
/// whatever the template holds; `SeedSource::Only(SEED_REFERENCE_TABLES)` copies
/// a written-down list. Those two agree **only** because the baseline's `INSERT`
/// statements happen to target exactly the allowlisted tables. That is an
/// empirical fact about today's migrations, so it has to be re-checked whenever
/// the migrations change — nothing else in the build notices a new seed.
///
/// The failure this prevents: a migration adds `INSERT INTO some_new_table`, the
/// template is rebuilt under a new fingerprint, and from then on full clones
/// carry a row that allowlist clones lack. Every test in the allowlist lane then
/// diverges from the full lane with no compiler error and no red test — the exact
/// silent fork that made the previous multi-implementation fixtures disagree.
///
/// It parses the migrations through the same `include_str!` constants Guard 5
/// hashes, so an `INSERT` added to either file is seen even if it is added to a
/// file the fixture `concat!` does not mention yet.
#[test]
fn the_seed_allowlist_matches_what_the_baseline_seeds() {
    const SEED_REFERENCE_TABLES: &[&str] = synapse_common::test_isolation::SEED_REFERENCE_TABLES;

    let mut seeded = Vec::new();
    for (name, sql) in [("00000000_unified_schema_v12.sql", V12)] {
        for statement in insert_statements(sql) {
            let rest = statement.split_once("INTO").map_or_else(
                || panic!("{name}: INSERT statement without INTO: {}", &statement[..80.min(statement.len())]),
                |(_, rest)| rest,
            );
            let table = rest
                .trim_start()
                .split(|c: char| c.is_whitespace() || c == '(')
                .next()
                .unwrap_or("")
                .trim_matches('"')
                .to_ascii_lowercase();
            assert!(
                !table.is_empty(),
                "{name}: could not parse the table out of: {}",
                &statement[..80.min(statement.len())]
            );
            seeded.push(table);
        }
    }
    seeded.sort();
    seeded.dedup();

    let declared: Vec<&str> = SEED_REFERENCE_TABLES.to_vec();
    let mut declared_sorted = declared.clone();
    declared_sorted.sort();
    declared_sorted.dedup();

    assert_eq!(
        seeded, declared_sorted,
        "the baseline's seeded tables and `synapse_common::test_isolation::SEED_REFERENCE_TABLES` \
         have diverged. A migration now seeds rows into a table the allowlist does not name, so \
         `SeedSource::Everything` clones and `SeedSource::Only(SEED_REFERENCE_TABLES)` clones no \
         longer start from the same data. Update the constant to match the migrations."
    );

    // `users` is the specific trap this guard exists for: the hardcoded
    // `@admin:localhost` seed was removed from v11 (DB-04), so re-adding a users
    // INSERT — or re-adding it to the allowlist out of old habit — must be a
    // deliberate, visible decision rather than a silent fixture fork.
    assert!(
        !declared_sorted.contains(&"users"),
        "`users` must not be in the seed allowlist: a freshly migrated database has no users row, \
         and most DB tests assert an empty users table"
    );
}

/// Every `INSERT INTO ...` statement in `sql`, comment lines and contents of
/// `'...'` string literals ignored.
///
/// Deliberately simple rather than a full SQL lexer: it only has to be exact for
/// the baseline files, and being simple means a reader can check it. Comment
/// stripping matters because v11 mentions a removed `INSERT` in prose:
/// "Hardcoded admin INSERT moved to scripts/create-default-admin.sql".
fn insert_statements(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in sql.lines() {
        let line = raw.trim_start();
        if line.starts_with("--") || line.is_empty() {
            continue;
        }
        if !line.to_ascii_uppercase().starts_with("INSERT INTO") {
            continue;
        }
        // Drop single-quoted literals (VALUES rows can contain `--`, `;`, `INTO`).
        let mut cleaned = String::with_capacity(line.len());
        let mut in_string = false;
        for c in line.chars() {
            match (in_string, c) {
                (false, '\'') => in_string = true,
                (true, '\'') => in_string = false,
                (false, _) => cleaned.push(c),
                (true, _) => {}
            }
        }
        out.push(cleaned);
    }
    out
}

/// Guard 7: exactly one type in the repository clones a schema-by-schema copy.
///
/// `SeedSource::Only(SEED_REFERENCE_TABLES)` is exported from the shared module
/// precisely so the root fixture no longer needs a private clone. Before this
/// guard the root crate carried its own ~170-line clone (table `LIKE` + index
/// rename + seed copy + sequence copy + view recreation) which silently diverged
/// from the shared one — it copied no foreign keys, triggers or functions and
/// swallowed every per-index and per-view error. That is the failure mode
/// `AGENTS.md` rule 2 exists for, and nothing in the build noticed it.
///
/// Uniqueness is not enough on its own: asserting `>= 1` would leave a tree with
/// no clause at all unguarded. Asserting `== 1` also fails loudly if the shared
/// clause is ever reformatted (`seed_where_clause(seeds)`, more arguments, a
/// rename), which is why the assertion message spells out how to repair it.
#[test]
fn exactly_one_place_builds_the_schema_clone() {
    const GUARD_FILE: &str = "tests/unit/test_isolation_unification_tests.rs";
    // The interpolation marker is what makes the reader route through
    // `seed_where_clause` -> `SeedSource`; it is not a syntax coincidence.
    const MARKER: &str = "AND {seed_where}";

    let mut hits: Vec<String> = Vec::new();
    let mut visited = 0usize;
    let mut stack = vec![std::path::PathBuf::from(".")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                // `.worktrees/` 是 git worktree 的检出目录（其它分支的同一份源码，不是主分支的
                // 重复实现），跳过以免把每个分支的 test_isolation.rs 误判为重复的 schema-clone builder。
                let skip =
                    matches!(name.as_str(), "target" | ".git" | ".claude" | "vendor" | "node_modules" | ".worktrees");
                if !skip {
                    stack.push(path);
                }
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path.to_string_lossy().trim_start_matches("./").to_string();
            if rel == GUARD_FILE {
                continue;
            }
            if !rel.starts_with("src") && !rel.ends_with("src/test_utils.rs") && !rel.contains("/src/") {
                continue;
            }
            visited += 1;
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            if content.contains(MARKER) {
                hits.push(rel);
            }
        }
    }

    assert!(visited > 100, "the scan found only {visited} .rs files under src/ and workspace crates — the walk is broken, so this guard would pass vacuously");
    assert_eq!(
        hits,
        vec![format!("{COMMON}/clone_build.rs")],
        "the schema-clone SQL must be built in exactly one place ({COMMON}, via `seed_where_clause`). \
         Found it in {hits:?}. A second builder means a second clone implementation that will drift — \
         route the new caller through `synapse_common::test_isolation::clone_schema_from_template` \
         instead. If the shared clause was renamed or reseeded, update MARKER in this guard."
    );
}

/// Backticked `snake_case` identifiers in `doc` that have the shape of a Rust
/// test name pinned by the P1-D design document.
///
/// The document also backticks helpers, constants, catalog objects and table
/// names, and gives no machine-readable marker for "this one is a test", so
/// shape is the only available signal. Every test name the document pins is a
/// full descriptive sentence of five or more underscore-separated words, while
/// the non-test identifiers top out at four (`clone_schema_from_template`,
/// `pg_get_serial_sequence`, `truncate_and_reseed_schema`,
/// `test_isolation_template_<hex>`, `sqlx_ratio_gate_tests`). An identifier with
/// digits or a `pg_` prefix is a catalog/fingerprint name, never a test.
///
/// The rule is deliberately conservative: it can miss a hypothetical four-word
/// test name pinned in prose, but it never false-positives on the document's
/// helpers — a guard that goes red on a correct document gets deleted.
fn pinned_test_names(doc: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = doc;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('`') else { break };
        let candidate = &after[..close];
        rest = &after[close + 1..];
        let test_shaped = candidate.split('_').count() >= 5
            && !candidate.starts_with("pg_")
            && candidate.chars().all(|c| c.is_ascii_lowercase() || c == '_');
        if test_shaped {
            names.push(candidate.to_string());
        }
    }
    names.sort();
    names.dedup();
    names
}

/// Whether `sources` declares `fn name` at a real word boundary.
///
/// A bare `contains("fn name")` would also match a longer function whose name
/// merely starts with `name` (`fn foo_bar` for a pinned `foo`), which would let
/// a renamed test pass the guard.
fn declares_fn(sources: &str, name: &str) -> bool {
    let needle = format!("fn {name}");
    let mut from = 0;
    while let Some(found) = sources[from..].find(&needle) {
        let end = from + found + needle.len();
        let boundary = sources[end..].chars().next().is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if boundary {
            return true;
        }
        from = end;
    }
    false
}

/// Concatenated source of `tests/` and every workspace crate's `src/`, plus the
/// number of files read (the non-vacuity control for guard 8).
fn pinned_test_sources() -> (String, usize) {
    let mut roots = vec![std::path::PathBuf::from("tests")];
    if let Ok(entries) = fs::read_dir(".") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let src = entry.path().join("src");
            if name.starts_with("synapse-") && src.is_dir() {
                roots.push(src);
            }
        }
    }
    let mut sources = String::new();
    let mut visited = 0usize;
    for root in roots {
        collect_rs_sources(&root, &mut sources, &mut visited);
    }
    (sources, visited)
}

/// Append every `.rs` file under `dir` (recursively) to `out`, counting reads.
fn collect_rs_sources(dir: &std::path::Path, out: &mut String, visited: &mut usize) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_sources(&path, out, visited);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            *visited += 1;
            if let Ok(content) = fs::read_to_string(&path) {
                out.push_str(&content);
                out.push('\n');
            }
        }
    }
}

/// Guard 8: every test name the P1-D design document pins must exist in Rust.
///
/// `docs/archive/audit/P1D_seed_allowlist_design_2026-09-14.md` is the written contract
/// for the seed allowlist. It used to promise `seed_reference_tables_match_baseline`
/// (the real guard is `the_seed_allowlist_matches_what_the_baseline_seeds`) and
/// `allowlist_clone_matches_full_clone_row_for_row` (folded into
/// `allowlist_clone_copies_only_the_allowlisted_rows`). Neither promised name was
/// ever declared in Rust, so the next reader who grepped the document found
/// nothing and could not tell whether the contract had been dropped (sweep D2).
///
/// This guard extracts the backticked test-shaped names and asserts each is
/// declared somewhere under `tests/` or `synapse-*/src/`. It is read-only and
/// needs no database.
#[test]
fn every_test_name_the_design_document_pins_exists() {
    const DESIGN_DOC: &str = "docs/archive/audit/P1D_seed_allowlist_design_2026-09-14.md";

    let pinned = pinned_test_names(&read(DESIGN_DOC));

    assert!(
        pinned.len() >= 2,
        "{DESIGN_DOC} must pin at least two test names, otherwise this guard checks nothing; parsed \
         {pinned:?}"
    );
    for anchor in
        ["allowlist_clone_copies_only_the_allowlisted_rows", "the_seed_allowlist_matches_what_the_baseline_seeds"]
    {
        assert!(
            pinned.iter().any(|name| name.as_str() == anchor),
            "{DESIGN_DOC} must pin `{anchor}` — the landed guard for this responsibility. Parsed \
             {pinned:?}. If the test was renamed, update the design document with it."
        );
    }

    let (sources, visited) = pinned_test_sources();
    assert!(
        visited > 100,
        "the source scan only visited {visited} .rs files under tests/ and synapse-*/src/; the walk \
         is broken, so this guard would pass vacuously"
    );

    let missing: Vec<&String> = pinned.iter().filter(|name| !declares_fn(&sources, name)).collect();
    assert!(
        missing.is_empty(),
        "{DESIGN_DOC} pins test names that no Rust source declares: {missing:?}. A design document \
         that points at a test which does not exist is worse than no pin at all (sweep D2): the next \
         reader greps for it, finds nothing, and cannot tell whether the contract was dropped. Name \
         the test that actually exists, or record in the document why the responsibility was folded \
         into another test."
    );
}

/// Guard 9: no Rust source creates a PostgreSQL extension anywhere but `public`.
///
/// An extension is database-scoped: a database holds one `pg_trgm`, in exactly
/// one schema. Creating it inside a per-test schema therefore ties its lifecycle
/// to a disposable object. When that schema is dropped, the extension's operator
/// classes go with it, and so does every trigram index that depends on them —
/// in every other schema. Measured 2026-12-08 on the local test database: three
/// schemas could not be dropped at all because 13 of their indexes still
/// referenced operator class `692370832`, an earlier incarnation of `pg_trgm`
/// that no longer existed (`could not find tuple for opclass`), and they had to
/// be removed by editing the system catalogs.
///
/// The three fixtures that carried the defect tried `SCHEMA <their own schema>`
/// first and only fell back to the default schema when that failed, which is
/// the wrong way round: the fallback runs exactly when the extension is absent,
/// i.e. when the first statement has just installed it in the wrong place.
#[test]
fn extensions_are_only_ever_created_in_public() {
    let (sources, visited) = pinned_test_sources();
    assert!(
        visited > 100,
        "the source scan only visited {visited} .rs files under tests/ and synapse-*/src/; the walk \
         is broken, so this guard would pass vacuously"
    );
    let sources = strip_rust_comments(&sources);

    let mut statements = 0;
    let mut offenders = Vec::new();
    // The needle is assembled at run time: spelled as one literal it would be
    // found in this file's own assertion messages and counted as statements.
    let needle = ["CREATE ", "EXTENSION"].concat();
    let mut rest = sources.as_str();
    while let Some(at) = rest.find(&needle) {
        let line_end = rest[at..].find('\n').map_or(rest.len(), |offset| at + offset);
        let statement = &rest[at..line_end];
        statements += 1;
        if !statement.contains("SCHEMA public") {
            offenders.push(statement.trim().to_string());
        }
        rest = &rest[line_end..];
    }

    assert!(
        statements >= 2,
        "found {statements} extension-creation statements in Rust sources; the fixture pin \
         is missing, so this guard would pass vacuously"
    );
    assert!(
        offenders.is_empty(),
        "an extension-creation statement without `SCHEMA public` installs the extension into whatever schema \
         comes first on the session's search_path — for a test fixture, a schema that is about to \
         be dropped. Offenders: {offenders:#?}"
    );
}

/// Guard 9b: the extension pin has exactly one definition, in `synapse-common`.
///
/// `pin_public_extensions` used to live in `synapse-test-utils`, which depends on
/// `synapse-services`. The two crates that needed it most (`synapse-storage` and
/// `synapse-services`) cannot depend on that crate without a cycle, so they each
/// carried a private — and defective — copy instead. The definition belongs one
/// layer down, where every fixture can reach it.
#[test]
fn extension_pinning_has_one_definition_in_the_common_crate() {
    const MODULE: &str = "synapse-common/src/test_extensions.rs";

    let (sources, visited) = pinned_test_sources();
    assert!(
        visited > 100,
        "the source scan only visited {visited} .rs files under tests/ and synapse-*/src/; the walk \
         is broken, so this guard would pass vacuously"
    );

    // The needle is assembled at run time: spelled as one literal it would be
    // found in this file too, and the guard would count itself.
    let needle = ["fn ", "pin_public_extensions"].concat();
    let definitions = strip_rust_comments(&sources).matches(&needle).count();
    assert_eq!(definitions, 1, "expected exactly one definition of `pin_public_extensions`, found {definitions}");
    assert!(
        declares_fn(&read(MODULE), "pin_public_extensions"),
        "`pin_public_extensions` must be defined in {MODULE}, where every fixture can reach it \
         without a dependency cycle"
    );
}
