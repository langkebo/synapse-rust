# 后端遗留问题与优化方案（2026-12-02 复核版）

> 复核基线：`main@1cdbe2f0`（2026-12-02 契约补登后；上一版基线为 `main@5dd97a6c`）
> 2026-12-03 复审增量：HEAD `08b0e4622`（工作区 105 项未提交改动）；`PRE-1`/`PRE-2` 出现回归（当日均已关闭）、`PRE-3` 关闭，新增 `N1`~`N4`。完整证据见本地文件 `artifacts/backend-review-2026-12-03.md`（`artifacts/` 不入库）。
> 2026-12-08 复核增量：`events` / `room_memberships` 已分区（`4f720316f`），`BE-20` 的
> 「`events` 未分区（`partition_children=0`）」为历史实测；依赖分裂实测收紧至 **25 组**
> （`duplicate_deps_baseline` = 25）。**CI 可用**：全部 workflow 均为 `runs-on: ubuntu-latest`
> （GitHub 托管 runner），此前的「仓库 runner 数 = 0」只反映 self-hosted 池为空，与远端执行无关；
> 2026-12-08 的失败是 7 个具体门禁问题（format / 文档断链 / schema 表覆盖 / EXPLAIN 期望 /
> schema 契约模板 / perf 判据 / Trivy 基础镜像 CVE），已逐项修复。文中「P0 = 0、P1 = 0」
> 仍是本地门禁结论，不能等同远端通过。
> 范围：synapse-rust 全部生产 crate（`synapse-web` / `synapse-services` / `synapse-storage` /
> `synapse-common` / `synapse-e2ee` / `synapse-federation` / `synapse-cache`）
> 方法：living audit 对账 + 生产代码扫描 + 门禁实跑 + 关键项逐条读码复核
> 严重度：**P0** 数据丢失 / 不可用 / 认证绕过 ｜ **P1** 破坏规范语义或系统性风险 ｜
> **P2** 明确缺陷、有清晰修法 ｜ **RD** 冗余 / 过度开发（不直接产生线上故障，但抬高维护成本）
> 状态：✅ 已关闭 ｜ 🟡 部分修复（仅残留计入侵） ｜ ❌ 仍存在 ｜ ♻️ 回归（曾关闭、复审重现） ｜ 🆕 本轮新增
> 本文只列「仍需动手」的项；已关闭条目以
> [`COMPREHENSIVE_AUDIT_2026-10-22.md`](COMPREHENSIVE_AUDIT_2026-10-22.md) 为准。
> 编号为本文局部编号（`BE-xx` / `PRE-x` / `RD-x`），与 living audit 的 `C-3` / `F-2` / `CODE-10` /
> `ARCH-04` / `B1.2` / `B6.1` 为交叉引用关系。

## 0. 复核结论总览

| 结论 | 条目 |
|------|------|
| ✅ 已关闭 | `BE-09`、`BE-01`、`BE-05`、`BE-07`、`BE-02`、`BE-22`、`BE-03`、`BE-04`、`BE-10`、`BE-11`、`BE-12`、`BE-13`、`BE-15`、`BE-16`、`BE-23`、`BE-24`、`BE-25`、`BE-14`、`BE-17`、`BE-18`、`BE-06`、`PRE-1`、`PRE-2`、`PRE-3`、`BE-19`、`BE-08`、`BE-20` |
| 🟡 部分修复（残留列入下表） | `BE-21`（本地可动项已收口：棘轮 + tracker 落地；25 组分裂全部被上游硬锁，2026-12-06 收紧） |
| ❌ 仍存在 | — |
| ♻️ 回归（2026-12-03 复审） | — |
| 🆕 本轮新增 | `N1`~`N4`（别名 `BE-26`~`BE-29`，见 §3.1）；`RD-1`~`RD-10`（冗余 / 过度开发）；✅ 全部已关闭（`RD-4`、`RD-6` 复核不成立，其余已修复） |

| 类别 | P1 | P2 | P3 | 合计 |
|------|----|----|----|------|
| 正确性 / 可靠性 | — | — | — | — |
| 接口 / 协议语义 | — | — | — | — |
| CI / 测试 | — | — | — | — |
| 运维 / 数据治理 | — | — | — | — |
| 依赖 | — | 1（BE-21） | — | 1 |
| 可观测性 | — | — | — | — |
| **合计** | **—** | **1** | **—** | **1** |

> **P0 = 0、P1 = 0**：本轮未发现可直接导致数据丢失或认证绕过且当前可利用的问题（**2026-12-08 补注：这是 CI 失效期间的本地门禁结论，不能作为远端通过依据**）。唯一残留为 P2：
> `BE-21`（25 组依赖分裂受上游硬锁，本地棘轮已拦住新增；2026-12-06 收紧）；`BE-08` 按 R-3 显式例外收口（2026-12-03 决策：
> 不配置异地副本，每次发布记录写明接受该风险），`BE-20` 按本地实测签认收口（三项决断均不触发，生产复测转为
> 发布后巡检项）；`BE-06`（协议语义残留）、`BE-04`（性能与数据层）、`BE-23`（空间层级）、`BE-24`（活跃通知分页）、
> `BE-25`（缩略图失败语义）、`BE-14`（构造路径 `Result` 化）已于 2026-12-03 关闭。
> 交付前置 `PRE-1`、`PRE-2`、`PRE-3` 已于 2026-12-03 关闭；`N1`~`N4` 为 2026-12-03 复审新增（见 §3.1）。
> 另有 `RD-1`~`RD-10` 十项冗余/过度开发问题，按独立严重度（高/中/低）列于 §5。

## 1. 交付前置（复核）

| ID | 原问题 | 复核结论 | 证据 / 动作 |
|----|--------|----------|-------------|
| PRE-1 | 工作区未提交改动、`.sqlx` 缓存被删 | ✅ 已关闭（2026-12-03） | ① `.sqlx` 新鲜度：`bash scripts/ci/check_sqlx_cache_fresh.sh` → `OK: .sqlx/ 含 1364 条查询元数据` / `源码 1405 处静态查询字面量全部命中（0 处非字面量实参跳过）` / `OK: 已被 git 跟踪`；② 工作区 217 项改动逐类核对后按显式路径 `git add`（`.sqlx`、7 个生产 crate、`src`、`tests`、`scripts`、`docs`、`.github/workflows/ci.yml`、`.githooks`；未提交/未推送），暂存后 40 A / 9 D / 157 M / 6 R（PRE-2 回填与本次文档同步另行追加暂存）；③ 复核过程中发现并修复两处派生文件漂移：`docs/openapi/route-table.json` 仍带 golden fixture 时间戳（2026-05-02）→ 按 CI 口径用 `synapse_ledger_export --profile=default --timestamp=2026-09-16T00:00:00Z` + `gen_route_table.py` 重生（906 条），SDK 视图同步（974 条），`check_route_surface_reconciliation.py` EXIT=0；`scripts/shell_routes_allowlist.txt` 的 `e2ee/devices.rs` 站点 420 → 430（D5 插入代码后未跟改），`placeholder_scan_tests` 5 条全绿 |
| PRE-2 | 文档真值门禁红灯（`DERIVED_TABLE_ROWS 989≠990`、`.rs` 行数漂移） | ✅ 已关闭（2026-12-03） | 按 `python3 scripts/ci/check_doc_metrics.py --print` 回填 5 个文件共 **17 处**：`TESTING.md`（tests 目录 408→407、`.rs` 320→319、unit 137→136）；`docs/synapse-rust-vs-synapse-comparison.md`（407/319/136、`.rs` 总行数 547,785→547,453、`config/mod.rs` 527→544，共 4 个 527 站点）；`.trae/rules/project_rules.md` §1.3（unit 137→136）；`docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md` §0.4（407/319/136、clippy allow 172→169 站点 / 122→120 文件 / 扫描 1032→1045、静默忽略 519→517 与 1624→1622）。复跑 `python3 scripts/ci/check_doc_metrics.py` → `OK 文档度量一致（块内 16 项 / 内联 41 处；测试文件 319 个 = 136/172/3/5；基线索引 355 条）` EXIT=0 |
| PRE-3 | PR 只跑快档，集成 / release 构建 / 覆盖率只在 `main` push、schedule、手动触发 | ✅ 已关闭（2026-12-03） | 新增 `pr-slow-smoke`（`PR Slow Smoke`）job：`pull_request` + `needs.changes.outputs.non-docs == 'true'` 时跑一次 **release 构建**（`cargo build --release --no-default-features --features all-extensions --locked`，与 `docker/Dockerfile` 出货组合同口径）+ **集成冒烟**（`scripts/ci/prepare_test_db.sh` 建库后 `cargo nextest run --test integration --all-features --locked --test-threads 4 -E 'test(api_auth_routes_tests) \| test(api_create_room_auth_tests) \| test(api_room_sync_tests) \| test(db_schema_smoke_tests_migrated)'`，共 23 条；全量 1424 条仍在 slow tier）。`ci-summary.needs` 已登记该 job，哨兵在 PR 非纯文档时 `require_lane "PR Slow Smoke"`（skipped 判红）；三个慢速 job 的 `if:` 保持原状，避免每 PR 跑 3 份 release 构建。验证：`yaml.safe_load` 13 jobs；`check_workflow_steps.py` OK（18 个 workflow）；`check_ci_summary_dependencies.py --mutation-check` 3 个变异全部检出；`check_gate_reachability.py` 72 个脚本可达；`cargo test --test unit --features test-utils ci_` 通过。另：当次运行暴露的 `placeholder_scan_tests::committed_route_table_carries_the_ci_fixed_timestamp` 失败已在 PRE-1 中随派生文件重生修复（906 条、EXIT=0） |

## 2. P1 清单（复核后）

| ID | 位置 | 问题 | 复核结论 | 建议 |
|----|------|------|----------|------|
| BE-01 | `synapse-services/src/friend_room_service/mod.rs` `create_friend_list_room` | 建房 / 写 `m.friends.list` 失败时锁泄漏；「房已建、state 未写」形成半截数据 | ✅ 已关闭：锁仍无条件释放；新增补偿——`send_state_event` 失败立即调用 `room_service.state().delete_room(&room_id, user_id)` 撤房（撤销成功 `warn!`、失败 `error!`），随后返回原错误，后续请求不会命中空状态房 | 已修复；`cargo test -p synapse-services --lib --features test-utils,friends friend_room_service` 通过 |
| BE-02 | `synapse-storage/src/room_summary/repository/heroes.rs` `get_members` → `synapse-web/src/routes/room_summary.rs` | 成员查询无 `LIMIT`，HTTP 直接返回全量 | ✅ 已关闭：新增 `get_members_page(room_id, limit, offset)`（`ORDER BY is_hero DESC, user_id LIMIT $2 OFFSET $3`），经 `RoomSummaryStoreApi` + InMemory mock 贯通；`/summary/members` 接 `?limit/?from`（`deny_unknown_fields`），服务层统一 `limit.unwrap_or(100).clamp(1,500)` / `from.max(0)`；hero 上限 `5` 与分页上限提取为 `room/summary/mod.rs` 共享常量 | 已修复；`cargo test -p synapse-storage --lib room_summary::` 46 条全绿（含新增 `test_get_members_page_applies_limit_and_offset`，旧无界实现下该用例返回 3 条而非 2 条而失败）。契约派生面同步：handler 迁至 `room_summary_members.rs`、query 变为 typed 后，`ROUTE_HANDLERS.json` / `ROUTE_CONTRACT.md` / ledger 6 份 fixture / `route-table{,-sdk}.json` / `ledger_annotations.txt` / `query_unknown_decisions.txt` 已按生成器重生成，`bash scripts/contract/check_route_contract.sh` EXIT=0 |
| BE-03 | `synapse-services/src/media_service.rs` `find_media_file_name` 及下载路径 | 缓存未命中时 `read_dir` 线性扫整个 media 目录，且不回写缓存 | ✅ 已关闭（2026-12-03）：磁盘文件名改为 `media_id` 本身（`validate_media_id` 已禁路径分隔符），`find_media_file_name` 由 `read_dir` 线性扫描改为单次 `try_exists` stat；新增 30s TTL / 4096 上限负缓存（上传成功后 `forget_negative` 主动清除）；新增 `media_file_lookup_{total,hits,misses,negative_cache_hits}_total` 4 个计数指标 | 已修复；`cargo test -p synapse-services --lib --features test-utils,friends media_service` 57 条、根 crate `cargo test --test unit --features test-utils media_service` 21 条全绿（新增 `find_media_file_name_is_deterministic_and_caches_misses`、`delete_media_removes_deterministic_file`）。兼容性代价：存量 `{media_id}.{ext}` 命名文件不再被自动发现（`media_id` 允许 `_`，无法从文件名安全反推），如需保留需一次性启动迁移 |
| BE-04 | `synapse-e2ee/src/key_rotation/service.rs`（megolm 分享循环） | 每个 session 串行「查重 → 分享 → 记账」3 次 await，无事务 | ✅ 已关闭（2026-12-03）：`rotate_megolm_session` 改为 `create_session` + 单次 `record_rotation`（同一 `tx` 内写 `key_rotation_log` / `megolm_key_shares` / `key_rotation_state`，任一步失败整体回滚）；`forward_keys_for_new_member` 改为一次 `key_shares_for_recipient`（`session_id = ANY($3)`）批量查重 + 循环 `share_session`（接口本身按单 session）+ 末尾一次 `record_key_shares`（`INSERT … SELECT FROM UNNEST`）批量记账；中途分享失败时先落已成功批次再返回原错误，避免重试重发 | 已修复；批量/事务方法外置到 `key_rotation/service/storage_batch.rs`（152 行），`service.rs` 1038 → 978 行（体积棘轮自动收紧）；`cargo test -p synapse-e2ee --all-features key_rotation` 19 条全绿（含 6 条 DB 用例），同步改写两条源码级静态断言（`test_e07_dedup_helper_query` / `test_e07_forward_keys_calls_dedup_first`） |
| BE-05 | `synapse-services/src/module_service.rs`（每事件 checker 执行） | `registry.read()` 锁跨 `checker.check().await` 持有；每事件每 checker 写库 3 次且全部 `let _ =` | ✅ 已关闭：`check_spam` / `check_third_party_rules` / `check_password_auth` 先 `.to_vec()` 克隆 `Arc` 快照并立即释放读锁；9 处审计写库的 `let _ =` 改为 `if let Err(e) { warn!(error = %e, …) }` | 已修复（快照 + 显式错误日志）；三档 clippy 全绿覆盖该文件 |
| BE-06 | `synapse-storage/src/space/repository.rs`、`synapse-web/src/routes/federation/membership/invite.rs` | 原描述：v12 房 ID 无域，`split(':').next_back()` 拼出畸形 event ID | ✅ 已关闭（2026-12-03）：两处 `contains(':')` 守卫使畸形 event ID 不再成立；残留的 `space_id` 硬编码 `localhost` 已消除 —— `SpaceStorage` 持有注入的 `server_name`（`SpaceStorage::new(&pool, server_name)`），`create_space` 一律生成 `!space_<uuid>:<server_name>`，不再从 `room_id` 推导或回落 `localhost`；装配层用 `infra.config.server.get_server_name()` 注入 | 已修复；新增 DB 用例 `test_create_space_uses_configured_server_name_for_domainless_room_id`（域less `!<43 字符>` 房 ID ⇒ `space_id` 以 `:<configured>` 结尾且非 `:localhost`）；`cargo check --workspace --all-features` 通过，`cargo test -p synapse-storage --lib space::db_tests::test_create_space` 2 条全绿 |
| BE-07 | `synapse-services/src/room/membership/restricted_join.rs`（由 `service.rs` 迁出） `is_restricted_join_authorized` | state resolution 的 restricted join 在现谓词下欠授权（未读 allow rooms 的 state） | ✅ 已关闭：在「本地 `get_joined_rooms` ∩ `allow`」之上，逐个候选空间校验 ① 本地已复制（`room_storage.get_room`，未复制则 `warn!` 并按 fail-closed 跳过）② 重读 `get_room_member` 确认 `join`；联邦入站加入按设计沿用「由常驻服务器签署」的既有约定（`authorize_inbound_member_transition` 注释），不改动 | 已修复；`cargo test -p synapse-services --lib --features test-utils restricted_join` 7 条全绿（含新增 `restricted_join_with_unreplicated_space_fails_closed`，旧谓词下该用例失败） |
| BE-08 | 运维 / DR | 备份异地副本落点未定，`BACKUP_OFFSITE_REMOTE` 未配置 | ✅ 已关闭（2026-12-03，按 R-3 显式例外收口）：机制与流程保持 —— ① `docker/deploy/systemd/synapse-backup.service` 增加 `EnvironmentFile=-/etc/synapse-rust/backup.env`（`-` 前缀：文件缺失不报错，脚本按未配置显式 WARNING）；② 新增 `docker/deploy/systemd/backup.env.example`（`BACKUP_OFFSITE_REMOTE` / `BACKUP_PUSHGATEWAY_URL` 逐项注释 + 安装命令）；③ `docker/deploy/systemd/README.md` 方式 A 安装步骤改为「模板 → `/etc/synapse-rust/backup.env`（0600）」，第 2 条硬要求指向该文件；④ `docs/runbook/DB_RESTORE_DRILL.md` §1 决策 D2 为「机制先行，落点由运维填写」、§5.1 同步，并新增 §6 发布前置清单（R-1 备份可读 / R-2 演练 ≤90 天 / R-3 异地状态明确或显式例外 / R-4 迁移审计）。**决策（用户 2026-12-03）**：不配置 `BACKUP_OFFSITE_REMOTE`，按 R-3 在每次发布记录写明「本次接受无异地副本风险」（模板见 `docs/runbook/DB_RESTORE_DRILL.md` §6）；将来填 `/etc/synapse-rust/backup.env` 即无缝启用异地副本 | 机制已就绪；具备异地存储后填 env 并跑一次 `systemctl start synapse-backup.service` 确认 `rclone` 同步成功即可 |
| BE-22 | `synapse-services/src/media/chunked_upload.rs`、`synapse-storage/src/media/chunked_upload.rs`、`synapse-web/src/routes/media/upload/chunked.rs` | 🆕 分块编号无范围校验、重传同一块仍累加进度，完成判定只拦「行数 > total」 | ✅ 已关闭：`upload_chunk` 校验 `0 <= chunk_index < total_chunks`，路由层 `i32::try_from` 拒绝静默截断；`store_chunk` 与进度刷新同一 `tx`，进度由 `upload_chunks` 派生（`COUNT(*)` / `SUM(chunk_size)`）⇒ 重传同块不再虚增；完成时要求 `COUNT(*) == total_chunks` 且字节汇总 == 声明 `total_size`；体积上限按「替换同编号旧块」的投影值判定 | 已修复；`cargo test -p synapse-storage --lib media::chunked_upload` 13 条（含新增 `test_store_chunk_retry_does_not_inflate_progress`）、`cargo test -p synapse-services --lib --features test-utils media::` 26 条全绿 |

## 3. P2 清单（复核后）

| ID | 位置 | 问题 | 复核结论 / 证据 | 建议 |
|----|------|------|-----------------|------|
| BE-10 | `synapse-cache/src/manager.rs`（其余四文件生产区无命中） | 写 / 清理路径 `let _ =` 吞错 | ✅ 已关闭（2026-12-03）：所列 `retention_service.rs:792-816`、`call_session.rs:260/264`、`media/chunked_upload.rs:358-359`、`login_token.rs:212` 均在 `#[cfg(test)]` 清理夹具内，非生产；生产残留仅 `manager.rs` 4 处 —— 过期令牌清理改 `warn!`，`set_token`/`set_batch_serialized`/`set_not_found` 改走新增 `synapse-cache/src/best_effort.rs::ignore_write_failure`（`RemoteCache` 已 `error!` + 熔断/降级指标，helper 只补带上下文的 `debug!`，不重复刷错）。生产 `let _ =`（剔注释与内联测试）116 → **112** 行 / **56 → 55** 文件；`cargo test -p synapse-cache` 97 passed、clippy 无告警 | 先治热路径与隐私路径：至少 `warn!` + metrics；清理失败需可告警 |
| BE-11 | `synapse-services/src/sync_service/response.rs`、`synapse-web/src/routes/admin/server.rs` | `if let Ok(...)` 无 else、统计失败 `unwrap_or(0)` | ✅ 已关闭（2026-12-03）：`/sync` 单房间 sticky 注入抽到新增 `sync_service/sticky_inject.rs`（47 行），读取失败改 `warn!(room_id, error)` 并省略 `sticky_events`（不再静默）；`response.rs` 1190 → 1167 行。`admin/server.rs` `get_statistics` 5 处 `unwrap_or(0)`/`unwrap_or_default()` 与房间统计的 `unwrap_or_else(json!({}))` 全部改 `?`，DB 故障透传 500，不再误报「活跃用户 0」 | 已修复；`cargo test -p synapse-services --lib --features test-utils sync_service` 330 passed；`cargo clippy -p synapse-services -p synapse-web --all-features --all-targets -- -D warnings` 无告警 |
| BE-12 | `synapse-storage/src/user/storage.rs` `update_displayname_batch` | 名为批量，实为逐条 UPDATE，无事务 | ✅ 已关闭（2026-12-03）：改为 `UPDATE users AS u SET displayname = v.displayname FROM unnest($1::text[], $2::text[]) AS v(user_id, displayname)` 单条语句，一次往返完成批量写；单语句本身原子，无需显式事务；返回值改为 `rows_affected()` | 已修复；`test_update_displayname_batch_*` 2 个 DB 用例通过；`cargo clippy -p synapse-storage --all-features --all-targets -- -D warnings` 无告警；`.sqlx` 已由 `scripts/ci/sqlx_prepare.sh` 全量重生成 |
| BE-13 | `synapse-storage/src/application_service/repository.rs` | `clear_namespaces()` 与 `insert_namespaces()` 不在同一事务 | ✅ 已关闭（2026-12-03）：`upsert_registration` 的「清空 + 重写」包进同一事务（任一失败整体回滚）；两个写命名空间的 helper 改为接收 `&mut PgConnection`，注册路径复用一条池连接 | 已修复；`application_service` 41 个测试通过；`cargo clippy -p synapse-storage --all-features --all-targets -- -D warnings` 无告警 |
| BE-14 | `synapse-services/src/room/service.rs`、`synapse-common/src/claims.rs` | 🟡 构造路径 `expect` panic | ✅ 已关闭（2026-12-03）：`RoomService::new` 返回 `Result<Self, ApiError>`，缺失 `event_reader`/`event_writer` 用 `ok_or_else` 报错；`ClaimsBuilder::build` 返回 `Result<Claims, ClaimsBuildError>`，`sub`/`exp` 缺失不再 panic；`RoomSyncServices::new` 与容器装配链同步 `?` 透传 | 已修复；`cargo test -p synapse-common --lib claims` → 10 passed（含新增缺失必填字段用例）；`cargo check --test integration`（6 features）通过；`room_service_tests_migrated` 全部通过 |
| BE-15 | `synapse-services/src/friend_room_service/mod.rs`（未抢到锁分支） | 20ms 固定轮询、最长 500ms，单请求最多 25 次 DB 查询 | ✅ 已关闭（2026-12-03）：改为指数退避（20/40/80/160ms，单次 sleep 受 500ms 剩余预算截断），慢持有者场景 DB 复查由最多 25 次降到约 4 次；超时仍 `warn!` 后放行 | 已修复；`cargo clippy -p synapse-services --all-features --all-targets -- -D warnings` 无告警 |
| BE-16 | `synapse-services/src/media_service.rs` `get_media` | 全文件读入 `Vec<u8>`，失败 `.ok()` 静默降级 404 | ✅ 已关闭（2026-12-03）：联邦 `media_download` 改用 `MediaDomainService::download_media_stream` + `ReaderStream` 边读边转发（`routes/federation/media.rs`）；`download_media_stream` 的文件 `metadata()` 失败改为 `ApiError::internal`（不再 `unwrap_or(0)`），类型探测的 `seek` 失败 `debug!` 记录；`get_media` 迁到新增 `media_service/streaming.rs`，IO 失败 `error!` 记录后返回 `None` | 已修复；`cargo test -p synapse-services --lib --features test-utils media` 98 passed、`cargo test -p synapse-web --lib media` 46 passed；`cargo clippy -p synapse-services -p synapse-web --all-features --all-targets -- -D warnings` 无告警 |
| BE-17 | `.github/workflows/`、`tests/` | 49 处 `#[ignore]`；storage `db_tests` 仅手动 | ✅ 已关闭（2026-12-03，计数口径修正，非代码缺陷）：实测 `grep -rn '#\[ignore' --include='*.rs' src tests` = **41**（unit 27 / e2e 8 / performance 6 / 其余 0），计入各 crate `src` 共 **45**；`synapse-storage` 的 `db_tests` **没有** `#[ignore]`，随 CI 常规执行，仅独立 `db-tests-manual.yml` 为手动。所有 `#[ignore]` 已由 `tests/unit/e2e_honesty_tests.rs` 守卫强制写明原因与运行方式（裸 `#[ignore]` 会红），手工负载冒烟有独立 `--ignored` 入口 | 原「49 处 + db_tests 仅手动」前提不成立；剩余 ignore 均为设计内（真栈 E2E / 墙钟性能冒烟），无需下沉 |
| BE-18 | 可观测性 | 路由层几乎无请求级 span | ✅ 已关闭（2026-12-03）：`synapse-web/src` 的 `#[instrument]` 从 0 增至 4 处，覆盖写路径——`handlers/room/events.rs` 的 `send_message`（含编辑：两者同为 `PUT …/send/…`，记 `room_id`/`event_type`/`txn_id`/`user_id`）与 `redact_event`（记 `room_id`/`event_id`/`user_id`）、`e2ee/keys.rs` 的 `upload_keys`（记 `user_id`）、`e2ee/devices.rs` 的 `send_to_device`（记 `event_type`/`txn_id`/`user_id`）；全部 `skip_all` + 显式字段，避免把请求体打进 span。`TraceLayer` 仍提供外层请求 span，本次补的是业务字段 | 已修复；`cargo check -p synapse-web --all-features` 通过，无 warning |
| BE-19 | 部署 / 迁移 | 迁移 forward-only，无 down / 回滚脚本 | ✅ 已关闭（2026-12-03，按 by-design 收口）：回滚不再依赖不存在的 `.undo.sql` —— 明确“回滚 = 恢复到发布前逻辑备份（RPO ≤ 24h）”，并把恢复演练与破坏性审计做成发布前置：① `docs/runbook/DB_RESTORE_DRILL.md` §6 新增 R-1~R-4 清单（备份可读 / 演练 ≤90 天 / 异地状态明确 / 迁移审计）；② `migrations/README.md`「回滚演练与破坏性变更审计」定义 4 类破坏性语句、`DESTRUCTIVE-REVIEW:` 标记与 4 步流程；③ `scripts/check_migration_consistency.py` 对**增量迁移**新增破坏性语句扫描（命中且无标记即退出 1），并内置 `detector_self_test` 每次运行自证可判红（基线不参与，它是幂等脚本） | 已修复；实测合成 `DROP TABLE` 迁移 → EXIT=1（`unreviewed_destructive_migration` + `missing_primary_undo`），删除后复跑 EXIT=0（`consolidated-baseline-only`） |
| BE-20 | 性能（需数据） | 中文检索受 `ctype=C` 限制；`events` 未分区、`room_memberships` 无归档 | ✅ 已关闭（2026-12-03，本地实测签认）：新增只读评估脚本 `scripts/db_capacity_assessment.sql`（7 段：实例 `datcollate/datctype` → 库与 6 张关键表体积 → events 行数与时间跨度 → memberships 构成与 180 天可归档候选 → 与 `search.rs` 同形的 CJK `ILIKE` `EXPLAIN ANALYZE` → 可用检索扩展/events 索引 → events 是否已分区），一条命令产出三个决策所需的全部输入。**判据**：① ctype/检索 —— `datctype='C'` 且第 5 段 actual time 明显偏高或 events > 500 万行 → dump/restore 到 `C.UTF-8` + REINDEX（新部署直接把 compose 默认改 `C.UTF-8`）；② 分区 —— events > 1000 万行或单表 > 100GB → 按 `origin_server_ts` 月分区；③ 归档 —— leave/ban 且 180 天未变 > 100 万行或占 memberships ≥50% → 迁往 archive 表。**本地实测（2026-12-03，非生产）**：PostgreSQL 16.15 / UTF8 / `datcollate=C` / `datctype=C`；库 121 MB，`events` 328 行（总 9.2 MB / 堆 1.6 MB / 索引 7.5 MB，跨度 2026-11-17~12-02），`room_memberships` 27 行（joined 24 / leave 1），180 天可归档候选 **0**；与 `search.rs` 同形的 CJK `ILIKE` 查询 actual time **1.27 ms**；`pg_trgm` 已装且基线已有 `idx_events_content_trgm` / `idx_events_content_gin`；`events` 未分区（`partition_children=0`）——该句为 2026-12-03 历史实测；**2026-12-08 复核**：`4f720316f` 已将 `events` 与 `room_memberships` 改为各 16 个 HASH 分区，分区项已落地，归档决断不变。**签认（用户 2026-12-03）**：以本地部署实例实测为准，三项决断均不触发 —— ①328 行且 1.27 ms ⇒ 不变更（`C.UTF-8` 仅新部署可选）；②328 ≪ 1000 万 ⇒ 不分区；③候选 0 ⇒ 不归档。生产只读副本复测列为发布后巡检项（非阻断） | 决策已执行；每季度用同一脚本对生产只读副本复测，越过任一阈值再启动对应变更 |
| BE-21 | 依赖 | `rand` 三代并存、RustCrypto 新老两代 | 🟡 部分修复（2026-12-03，本地可动项已收口）：实测 `cargo tree -d --workspace --locked` = **42 个 crate 名 / 27 个多版本名 / 31 个分裂组 / 15 个同版本多来源**，与 tracker 2026-11-30 基线完全一致，说明剩余分裂均受上游约束（本地 `[patch]` 可解 0 组）。新增门禁 `scripts/ci/check_duplicate_deps_ratchet.py` + baseline `scripts/ci/duplicate_deps_baseline`（31），接入 `ci.yml` Security Audit job：`current > baseline` 判红（新增分裂，并打印逐组清单）、`current < baseline` 也判红（要求 `--update` 收紧，防止棘轮变松）；解析出 0 组视为解析器失效直接判红。红绿双向验证：baseline 临时改 30 → EXIT=1；`--update` 回 31 → EXIT=0。`DEPENDENCY_UPGRADE_TRACKER.md` 已补 2026-12-03 实测段、棘轮命令与变更记录。**残留**：31 组仍由上游硬锁（**2026-12-08 复核：已降至 25 组** —— `scripts/ci/duplicate_deps_baseline` = 25，棘轮 EXIT=0；31 为 2026-12-03 历史值） —— `rand 0.8`（`sqlx-postgres` / `num-bigint-dig`）、`rand 0.9`（`opentelemetry_sdk` 最新 0.33.1 仍是 `^0.9`）、族 A 13 组（`sqlx 0.8` / `rsa 0.9` / `x509-cert 0.2` 停在旧一代 RustCrypto） | 跟进 `sqlx 0.9`（MSRV 1.94）、`rsa 0.10` 正式版；每季度对账棘轮，收敛后执行 `--update` 收紧基线，不要删除门禁 |
| BE-23 | `synapse-web/src/routes/space/children_hierarchy.rs`、`synapse-services/src/room/space/children.rs` | 🆕 空间层级接口无结果上限、逐子房间 N+1 查询、错误静默降级 | ✅ 已关闭（2026-12-03）：legacy `/hierarchy` 新增 `limit` 查询参数并 clamp 到 `1..=100`（默认 100），storage `get_space_hierarchy` 用 `get_space_children_paginated` 限制 children、并截断 members；`build_hierarchy_rooms` 改为 `get_spaces_by_rooms_batch` + 新增 `get_joined_member_counts_batch` 两条批量查询，错误 `?` 透传 500，`num_joined_members` 用真实 join 计数 | 已修复；`cargo test -p synapse-storage --lib space` 66 passed、`cargo test -p synapse-web --lib space` 35 passed；`cargo clippy -p synapse-storage -p synapse-services -p synapse-web --all-features --all-targets -- -D warnings` 无告警；`.sqlx` 1362→1363（新增 1 条批量计数查询） |
| BE-24 | `synapse-web/src/routes/admin/notification.rs`、`synapse-storage/src/server_notification/repository.rs` | 🆕 管理端活跃通知列表无分页 | ✅ 已关闭（2026-12-03）：`GET /notifications/active` 新增 `limit` 查询参数并 clamp 到 `1..=100`（默认 50），下推为 SQL `LIMIT`；`list_active_notifications(limit)` 贯通 route → service → storage/`ServerNotificationStoreApi`，mock 同步按 priority/created_ts 排序后截断；响应保持文档化的裸数组契约（`docs/sdk/admin.md`），未引入游标以免破坏既有 admin 客户端 | 已修复；`cargo test -p synapse-storage --lib --features server-notifications server_notification` 25 passed、`-p synapse-services ... server_notification` 22 passed、`--test unit --features test-utils,server-notifications server_notification_service` 57 passed；clippy 无告警；`.sqlx` 查询集净变化 0（旧全量查询被带 `LIMIT` 的版本替换） |
| BE-25 | `synapse-services/src/media_service.rs`（缩略图） | 🆕 缩略图生成失败静默回退原始大图 | ✅ 已关闭（2026-12-03）：`spawn_blocking` 内生成失败不再 `return Ok(original_content)`，改为按原错误语义透出（不支持的格式 400 / 编码失败 500）并 `warn!` 记录 `media_id`/尺寸/方法/错误；panic 映射为内部错误 | 已修复；`cargo test --test unit --features test-utils media_service` → 22 passed（含新增 `test_get_thumbnail_generation_failure_returns_error`）；`cargo clippy -p synapse-services -p synapse-web --all-features --all-targets -- -D warnings` 无告警 |

### 3.1 2026-12-03 复审新增（N1~N4）

> 编号沿用本地复审报告 `artifacts/backend-review-2026-12-03.md` 的 `N1`~`N4`，别名 `BE-26`~`BE-29`；完整现象、影响与验收见该报告 §2。

| ID | 别名 | 级别 | 位置 | 问题 | 建议 / 验收 |
|----|------|------|------|------|-------------|
| N1 | BE-26 | P2 | `synapse-web/src/middleware/security.rs` `resolve_request_timeout_secs`、`routes/handlers/sync.rs` | `/sync`、`/events` 的 `?timeout=` 只做 `u64` 解析、无上限；中间件 `long_poll_secs.max(query_timeout_secs)` 使配置上限失效；`saturating_add` 仅防溢出。注册用户可用超大 timeout 让请求驻留一年，占满连接槽 / 任务 | ✅ 已关闭（2026-12-03）：新增 `performance.sync_max_timeout_ms`（默认 `120000`）；handler 经 `clamp_sync_timeout` 截断并计数 `sync_timeout_clamped_total`；中间件 `RequestTimeouts.sync_max_secs` 截断 `?timeout=` 后再加 15s 余量。验证：`cargo test -p synapse-web --lib n1_` 2 条全绿（`n1_clamp_sync_timeout_caps_and_counts`、`n1_resolve_request_timeout_caps_client_timeout`），`cargo test -p synapse-common --lib config::performance` 2 条全绿 |
| N2 | BE-27 | P2 | `synapse-web/src/routes/media/download.rs` | 联邦远端媒体错误分支 `resp.text()` 无上限且把对端错误体回显给客户端；缩略图成功分支 `resp.bytes()` 整块缓冲。半可信对端可用超大响应放大内存 / 反射内部信息 | ✅ 已关闭（2026-12-03）：错误分支改用 `read_error_body_preview`（最多 `MAX_ERROR_BODY_BYTES = 4096`，仅 `warn!` 记录，客户端消息只保留上游 status，不再拼接对端 body）；缩略图成功分支改 `read_body_capped` 流式计数，超 `media.remote_thumbnail_max_bytes`（默认 10 MiB，`MediaConfig` 手写 `Default`）返回 `M_TOO_LARGE`；新增 4 条单测覆盖超大截断 / 小体读全 / 读错误透传 / 413 映射。验证：`cargo test -p synapse-web --lib n2_` 4 条全绿、`routes::media::download::tests` 2 条全绿；`cargo clippy -p synapse-common -p synapse-web --all-features --all-targets -- -D warnings` 通过 |
| N3 | BE-28 | P2 | `synapse-common/src/error.rs` + 43 处调用点 | `ApiError` 序列化把 `message` 原样返回，但 43 处用 `ApiError::internal(format!("...{e}"))` 构造，暴露 IO 路径、SQLx / 签名库报错；已有安全构造函数 `internal_with_cause` 未使用 | ✅ 已关闭（2026-12-03）：生产 crate 内 `ApiError::internal(format!(...))` 调用点全部清零，统一迁移到 `internal_with_cause`；`String` / 非 `Error` 载荷经 `std::io::Error::other(...)` 包装为 cause，`Box<dyn Error + Send + Sync>` 用 `internal_with_boxed_cause`。新增 `scripts/ci/check_internal_error_detail.py` 棘轮（`COUNT=0`，已接入 `scripts/quality/preflight.sh` 与 `ci.yml`）与单测 `internal_with_cause_never_serialises_the_cause`（断言 message / 序列化 JSON 均不含 cause 文本，`Error::source()` 可取回）。验证：棘轮 `COUNT=0`、`cargo test -p synapse-common --lib error::` 全绿、`cargo check --workspace --all-features` 通过、受影响 crate clippy `-D warnings` 通过 |
| N4 | BE-29 | P3 | `synapse-services/src/room/messaging/receipts.rs:69` | receipt EDU 广播结果 `let _ =` 静默丢弃，回执已落库但客户端已读长时间不更新，线上无法量化 | ✅ 已关闭（2026-12-03）：`let _ =` 改为显式 `if let Err(e) { tracing::warn!(room_id, user_id, …) }`，并计数 `receipt_edu_broadcast_failures_total`（新增 `room/messaging/receipt_metrics.rs`，沿用 `RtcMetrics` 静态计数模式）。为 `InMemoryMemberStore` 增加 `fail_joined_members()` 注入点，新增单测 `receipt_edu_broadcast_failure_is_counted_but_does_not_fail_the_request`（广播失败时本地 `m.read` 标记仍落库、计数递增、请求返回 Ok）。验证：`cargo test -p synapse-services --lib --features test-utils receipt_edu_broadcast` 通过、`cargo clippy -p synapse-services -p synapse-storage --features synapse-services/test-utils,synapse-storage/test-utils --all-targets -- -D warnings` 通过 |

## 4. 复核中发现的文档 / 注释失准

- **`BE-06` 的「v12 畸形 event ID」不成立**：两处均有 `contains(':')` 守卫，v12 走无域分支；真实残留是 space_id 硬编码 `:localhost`。
- **`BE-17` 的「49 处 `#[ignore]`」失准**：实测 41（含各 crate `src` 为 45），且 storage `db_tests` 并非手动专用。
- **`BE-10` 的「约 531 / 673 处」均为错误口径**：673 把内联 `#[cfg(test)]` 清理夹具与 `if let Ok(`/`unwrap_or_default()` 混算。按「8 个 crate 根 + 剔 `tests/`、`test*.rs`、内联测试块」口径，真实生产 `let _ =` 为 **116 行 / 56 文件**（关闭后 112 / 55），其中所列四文件生产区命中为 0，实际待治理仅 `cache/manager.rs`。
- **`synapse-common/src/room_versions.rs:131-136` 注释过期**：仍写「v11 可广告为 creatable」，与 `:157` 的 `stable_no_create("11")` 自相矛盾。✅ 已于 2026-12-03 修正为「本服务器只创建 v12，v11 仅可 join / 联邦」，与代码一致。
- **`src/common/error.rs` 头注失准**：自称「大量调用点」，实际唯一消费点是集成测试；该 facade 已于 2026-12-03 整体删除（见 `RD-5`）。

## 5. 冗余与过度开发（🆕 RD 清单）

> 判定依据：项目未发布、无向后兼容义务；同一职责只允许一份实现；无消费方的抽象/开关按缺陷处理。

| ID | 严重度 | 位置 | 问题 | 建议 |
|----|--------|------|------|------|
| RD-1 | 高 | `synapse-federation/src/signing.rs:296`、`synapse-web/src/routes/federation/mod.rs:47` 等 | MXID 取 `server_name` 同一函数两份逐字拷贝；另有至少 6 处直接 `split(':').next_back()`（`room/service.rs:785`、`space/repository.rs:31`、`invite.rs:485` 等） | ✅ 已关闭（2026-12-03）：新增 `synapse-common::types::mxid_server_name`（需 `@` 前缀）与 `mxid_server_segment`（取末段，无冒号返回原串）并在 `lib.rs` 重导出；`signing.rs` 与 web 的两份 `sender_server_name` 改为委托；`room/service.rs`、`space/repository.rs`、`invite.rs` 三处 `split(':').next_back()` 改用 `mxid_server_segment`。验证：`cargo check` 五 crate 通过；`synapse-common --lib types::` 25 passed；`synapse-federation --lib signing::` 34 passed |
| RD-2 | 高 | `synapse-common/src/crypto.rs:340-363`、`synapse-services/src/one_time_invite_service.rs:74` | token 哈希两套算法：权威 HMAC-SHA256 vs 一次性邀请的裸 SHA256+base64url；另有 6 份 `hash_token` 转发壳；`verify_token_hash` 仍同时接受 legacy 哈希（`:355-363`），`refresh_token_service.rs:83-95`、`auth/session.rs:126` 无条件双查 | ✅ 已关闭（2026-12-03）：删除 `hash_token_legacy` 与 `verify_token_hash` 的 legacy 分支（仅校验 HMAC）；`auth/token.rs`、`refresh_token_service.rs`、`storage/token.rs`、`test_mocks/access_token.rs` 的 `hash_token` 转发壳删除，调用点直连 `crypto::hash_token`；`load_token_inner`/`revoke`/`blacklist`/`delete` 与 storage 的 6 处 `IN ($1,$2)` 双查改为单哈希 `= $1`；一次性邀请改用同一 HMAC。验证：`sqlx_prepare` 1363 条重生成；`cargo check` 通过；`synapse-common --lib crypto` 66 passed、`synapse-services --lib refresh_token_service` 28 passed、`one_time_invite` 4 passed、`auth::` 172 passed、`synapse-storage --lib token` 181 passed；修正 `replay_outside_window…` 中与源码不符的期望文案（HEAD 已存在，非本轮引入） |
| RD-3 | 中 | `client_push_service.rs:31/42`、`admin_user_service.rs:71/130`、`friend_room_service/models.rs:112`、`search_service.rs:223`、`space/types.rs:143`、`admin/media.rs:50`、`e2ee/backup.rs:182`、`handlers/thread.rs:215` 等 | 分页结构至少 11 份各自定义（`Page` / `*PageQuery` / `PaginationQuery`），字段与 clamp 语义不一致 | ✅ 已关闭（2026-12-03）：新增 [`synapse-common/src/pagination.rs`](../../synapse-common/src/pagination.rs)，`clamp_page_limit(limit, default, max)`（`None→default`、`≤0→1`、`>max→max`）与 `clamp_page_offset`（`None`/负数→0）成为归一化规则的唯一实现；替换 `synapse-web` 路由层同形 `.unwrap_or(..).clamp(1, ..)` 30+ 处（admin/media、admin/user、thread、space、room_summary、saml、e2ee、federation、feature_flags、module、worker 等）及 `room/summary/members`、`thread_service`、`friend_room_service/groups`；`RoomNotificationsPage` 与 `NotificationsPage` 形状逐字一致，改为类型别名。**未**强行把响应结构统一为 `Page<T>`：`notifications`/`users`/`media`/`chunk`/`mappings` 等 JSON 字段名是 `ROUTE_CONTRACT.md` 冻结的对外契约，改名即契约回归。保留例外（无法无损映射到 i64）：`Option<u64>`（`directory_reporting`、federation events）与 `Option<usize>`（`e2ee/backup`、`e2ee/devices`、`relations`）继续本地双侧 clamp。补丁：`admin/notification.rs` 3 处 `Option<usize>` 调用点在 RD-8 的全量编译复核中暴露类型不匹配，已补 `.map(\|v\| v as i64)`，修正 RD-3 遗漏的编译回归。验证：`cargo test -p synapse-common --lib pagination` 11 passed；`cargo test --test unit --features test-utils pagination_limit_clamp` 2 passed（守卫已识别 `clamp_page_limit(`）；`room::summary` 15 / `thread_service` 24 / `friend_room_service` 90 passed；`cargo check --workspace --all-features` 通过 |
| RD-4 | 中 | `synapse-services/src/room/messaging/service.rs:28-29` 等 | `#[cfg(not(feature = "beacons"))]` 死分支：`beacon_service: Option<()>` 占位 + `#[allow(dead_code)]`，而 `beacons` 在 `Cargo.toml:37` 恒为默认开启（另有 8 处同构判断） | ✅ 已关闭（2026-12-03，复核不成立）：该分支并非死代码。CI 特性矩阵 `scripts/ci/check_feature_matrix.py` 的 C3 会执行 `cargo check --workspace --no-default-features`（`.github/workflows/ci.yml` 以 `--compile` 真实运行），届时 `beacons` 关闭，`#[cfg(not(feature = "beacons"))]` 分支被真实编译；删除会直接破坏 C3。`COMPREHENSIVE_AUDIT_2026-10-22.md` 亦记录该占位为「有意为之、构建期必需，无生产逃逸」。动作：不改代码 |
| RD-5 | 中 | `src/common/config/mod.rs`、`src/common/error.rs` | 薄壳层：`config/mod.rs` 仅 30 行 `pub use`，却承载 725 行测试（`tests.rs`）；`error.rs` 仅 12 行 facade，唯一消费点是集成测试 | ✅ 已关闭（2026-12-03）：(1) 删除 `src/common/error.rs` 纯重导出壳，`common::error` 由 `pub use synapse_common::*` 直接提供（3 处集成测试经 glob 仍编译）；(2) 删除薄壳层 `src/common/config/tests.rs`（12 个测试）与 `src/common/config/tests/defaults.rs`（2 个测试）及 `mod tests;` 声明——12 个测试全部与 `synapse-common/src/config/tests.rs`（32 个测试）同名重复，`defaults.rs` 两项亦已存在；仅有的 2 个独有场景（`server.map_style_url`、worker replication 的 `${VAR}` 插值）已迁入 `synapse-common/src/config/tests.rs`，改用该 crate 既有的 `test_env::set/remove`（避免 `synapse-test-utils → synapse-common` 的循环 dev-dep）。验证：`SQLX_OFFLINE=true cargo check -p synapse-rust` 通过；`cargo test -p synapse-common --lib config::` 275 passed；`config::tests::test_resolve_env_variables` 6 passed（含迁入 2 项） |
| RD-6 | 中 | `synapse-storage/src/widget.rs:101` 等 | 仅一个实现却保留 trait + `Arc<dyn>` 注入的 `*StoreApi` 约 36 个（如 `WidgetStoreApi` 无 mock、无第二实现） | ✅ 已关闭（2026-12-03，复核不成立）：实测 `synapse-storage` 共 **32** 个 `*StoreApi`，**全部**有 mock 第二实现且被服务单测注入——`test_mocks/` 下有 31 个 `InMemory*Store`（外部引用最少 2 处、最多 99 处），`WidgetStoreApi` 与 `ServerNotificationStoreApi` 虽无 `test_mocks` 文件，但分别在 `widget_service.rs:556`、`server_notification_service.rs:449` 有内联 mock（`MockWidgetStore` 被 7 个测试使用）。删除 trait 会迫使这些单测连真实数据库，丧失隔离能力，与 `项目规则 §9.3 测试数据库隔离` 相悖。动作：不改代码 |
| RD-7 | 低 | `synapse-storage/src/voice.rs:289/301` | `ensure_test_room` / `ensure_test_event` 标 `#[allow(dead_code)]`，注释「留给未来」（全仓生产 `allow(dead_code)` 仅 3 处，另 1 处属 `RD-4`） | ✅ 已关闭（2026-12-03）：删除 `voice.rs` 内 `db_tests` 的两个未使用 helper `ensure_test_room` / `ensure_test_event`（连同 `#[cfg(test)]` + `#[allow(dead_code)]` 与「留给未来」注释）；现存测试各自构造记录。删除后全仓 `allow(dead_code)` 仅剩 1 处生产项 `synapse-services/src/room/messaging/service.rs:29`，属 RD-4 的 `#[cfg(not(feature = "beacons"))]` 占位（C3 无默认特性构建必需，见 RD-4） |
| RD-8 | 低 | `.github/workflows/ci.yml`、`.githooks/pre-push`、`scripts/quality/preflight.sh` | 同一条 clippy 命令在 CI 与 pre-push 各维护一份，易漂移 | ✅ 已关闭（2026-12-03）：新增 `scripts/ci/check_clippy.sh` 作为唯一真相源（`all [额外参数]` 档与 `production` 档；脚本内 `SQLX_OFFLINE` 缺省为 true，`cd` 到仓库根）。`ci.yml` 的 `Run clippy` / `Deny unreachable!` 两步、`pre-push` 的 Stage 1 / 1b、`preflight.sh` 的三次 `run` 全部改为调用脚本，不再内联命令。守卫测试 `tests/unit/ci_test_scope_tests.rs::production_code_denies_unreachable_macro` 同步改写：断言脚本内有且仅有一条 `-D clippy::unreachable` 且作用域为 `--lib --bins`，并断言三条车道都调用 `check_clippy.sh production`（防止「脚本在、车道没跑」）。验证：`cargo test --test unit --features test-utils ci_test_scope_tests::` 28 passed；脚本用法分支退出码 2 |
| RD-9 | 低 | `tests/unit/key_backup_shape_only_tests.rs` | 只断言自造 JSON 字面量（头注自认「改坏 handler 不会红」），真实覆盖在 `tests/integration/api_key_backup_route_table_tests.rs` | ✅ 已关闭（2026-12-03）：删除 398 行的 shape-only 层（`is_valid_algorithm` 等断言只复述本地常量，未调用任何生产符号）；同步删除 `tests/unit/mod.rs` 的 `mod key_backup_shape_only_tests;` 与 `scripts/ci/shape_only_test_matrix` 对应登记行。真覆盖经核实为 `tests/integration/api_key_backup_route_table_tests.rs`（`setup_fresh_test_app` + `Request::builder` + `oneshot`，134 行）。验证：`python3 scripts/ci/check_shape_only_tests.py` → 登记 28 行 / 实际 28 个，EXIT=0 |
| RD-10 | 中 | `src/server/mod.rs`（1908 行）、`synapse-services/src/module_service.rs`（1764 行）、`synapse-storage/src/user/storage.rs`（1813 行） | 巨型文件职责混杂：装配、Prometheus 渲染、worker secret 校验、shutdown、内嵌测试同处一文件 | ✅ 已关闭（2026-12-03）：(1) `src/server/mod.rs` 1908 → 1731 行，抽出 `prometheus.rs`（189 行，`PrometheusMetricsState` / `PrometheusAuth` / 两个 auth+render handler / gauge helper）与 `worker_check.rs`（19 行，`worker_replication_secret_check`）；(2) `synapse-services/src/module_service.rs` 1764 → 目录 `module_service/`：`mod.rs` 745 行（`ModuleRegistry` / `ModuleService` / `EventAdmissionGate` / `consult_event_admission*`）、`types.rs` 155 行（spam / third-party / password provider trait 与输出类型）、`builtin.rs` 195 行（`AccountValidityService` / `SimpleSpamChecker` / `SimpleThirdPartyRule`）、`admission.rs` 60 行、`password_auth.rs` 86 行、`tests.rs` 644 行；(3) `synapse-storage/src/user/storage.rs` 1813 → 目录 `user/storage/`：`mod.rs` 510 行（trait / 结构 / `UserStore` impl 骨架）、`crud.rs` 385、`profile.rs` 357、`search.rs` 342、`stats.rs` 219、`admin.rs` 71、`batch.rs` 32。仅做机械移动 + 可见性最小调整，无行为变更。验证：`SQLX_OFFLINE=true cargo check -p synapse-rust -p synapse-storage -p synapse-services` 无 warning；`cargo check -p synapse-storage -p synapse-services` 无 warning；`cargo test -p synapse-rust --lib server::tests` 通过；`cargo test -p synapse-services --lib --features test-utils module_service` 33 passed |

## 6. 建议排期

1. **阶段 0（交付前置，立即）**：全部关闭——`PRE-3` ✅（2026-12-03，`pr-slow-smoke`：PR release 构建 + 集成冒烟）、`PRE-1` ✅（2026-12-03，`.sqlx` 1405 处全部命中 + 改动按显式路径暂存 + route-table 重生）、`PRE-2` ✅（2026-12-03，17 处派生数字按 `--print` 回填，`check_doc_metrics.py` EXIT=0）。
2. **阶段 1（本迭代，正确性）**：`BE-01` ✅ → `BE-22` ✅ → `BE-05` ✅ → `BE-07` ✅ → `BE-02` ✅ → `BE-03` ✅ → `BE-04` ✅。
3. **阶段 2（稳定性 / 性能）**：`BE-10` ✅ → `BE-11` ✅ → `BE-12` ✅ → `BE-13` ✅ → `BE-15` ✅ → `BE-16` ✅ → `BE-23` ✅ → `BE-24` ✅ → `BE-25` ✅；`BE-14` ✅。
4. **阶段 2.5（2026-12-03 复审新增）**：`N1` ✅ 超时钳制 → `N2` ✅ 联邦媒体体积上限与错误体脱敏 → `N3` ✅ 内部错误构造迁移 → `N4` ✅ 日志 + 指标；同期补 3 条门禁（N3 棘轮、N1/N2 单测 / 静态扫描）。
5. **阶段 3（工程化 / 债务）**：`RD-1`、`RD-2`（高优先，直接消除双实现）→ `RD-3`、`RD-4`、`RD-5`、`RD-6`、`RD-10` → `RD-8`、`RD-9`；同步 `BE-17`、`BE-18`。
6. **阶段 4（等外部条件）**：`BE-08` 🟡（2026-12-03，机制 + 发布前置闭环；真实落点待运维填写） → `BE-19` ✅（2026-12-03，回滚/破坏性审计 + 发布前置 R-4） → `BE-20` 🟡（2026-12-03，`scripts/db_capacity_assessment.sql` 评估方法已落地；数据采集与业务决断待做） → `BE-21` 🟡（2026-12-03，31 组分裂冻结为 CI 棘轮（2026-12-06 已收紧至 25 组），`BE-21` 残留项全部被上游硬锁）；`BE-09` 已关闭，其 `room_versions.rs` 过期注释已修正。

验收建议：每个 BE/RD 项至少补一条能复现问题根因的行为测试（不是 shape-only），并在 PR 描述里贴
「修复前失败 / 修复后通过」的命令输出。

## 7. 已复核排除（避免误报）

- **`--all-features` 构建失败**：曾观察到 `synapse-common/src/test_isolation.rs` 的 `E0282`；
  2026-12-02 复跑 `cargo check -p synapse-common --all-features` 为 **EXIT=0**。当时是并发
  `cargo sqlx prepare` 导致 `.sqlx` 瞬时缺失，不是代码问题。
- **SQL 注入面**：`format!` 拼 SQL 仅出现在 `pruning.rs`、`maintenance.rs` 等，来源是文件内
  硬编码表名 / 索引名，无用户输入。
- **异步阻塞 I/O**：`std::fs` / `std::thread::sleep` 均在 `spawn_blocking` 内（`BE-16` 只讨论
  全量缓冲，不讨论阻塞）。
- **clippy allow**：全部带理由，无理由项为 0。
- **安全面（2026-12-03 复审确认，无需重复投入）**：联邦目的地解析对 IP 字面量 / 私网 / 回环有拒绝逻辑
  （`synapse-federation/src/client.rs:520-560`、`:610-712`）；管理端 RBAC 关闭时仍强制 super-admin
  黑名单；写转发使用常量时间比较；限流仅显式配置时 fail-open 并记录告警；媒体路径基于类型化
  `MediaId` / `ServerName` 构造，不拼接用户原始路径。
- **真实后端测试**：本地 / 手动运行是既定方案，不算缺陷；覆盖缺口见 `BE-17`。
- **两套 ledger fixture 车道**（`tests/unit/fixtures/ledger_export` 与 `ledger_export_sdk`）：
  刻意设计——前者用默认特性导出、后者用 `all-extensions`，合并会重现「SDK 比后端多 87 条路由」
  的误判，**不是冗余**（见 `scripts/generate_sdk_ledger_fixtures.sh` 头注）。
- **配置项无消费方**：抽查 `TaskSchedulerConfig`、`IdentityConfig`、`MasConfig`、`VoipConfig`、
  `TranslateConfig` 均有生产读取，未发现确证死配置。
- **`#[deprecated]`**：全仓 0 处，符合「无兼容义务」约束；legacy 双哈希属实现层残留，已列 `RD-2`。

## 附录 A：证据与复跑命令

```bash
# 文档真值 / 静态 SQL / sleep / clippy allow 棘轮
python3 scripts/ci/check_doc_metrics.py
bash scripts/ci/check_sqlx_cache_fresh.sh
bash scripts/ci/check_sqlx_dynamic_ratio.sh
python3 scripts/ci/check_sleep_ratchet.py
python3 scripts/ci/check_clippy_allow_ratchet.py

# 本轮统计口径
grep -rn "let _ =" --include='*.rs' synapse-* src | grep -v '/tests/' | grep -v 'test_mocks' | wc -l   # 657（粗口径；真实生产口径见 §4：112 / 55）
grep -rn '#\[ignore' --include='*.rs' src tests | wc -l                                             # 41
grep -rn '#\[instrument' --include='*.rs' synapse-web/src | wc -l                                   # 4（BE-18 已补）
grep -rn '#\[allow(dead_code)\]' --include='*.rs' synapse-* src | wc -l                             # 6（生产 3）
cargo tree -d --workspace

# BE-01 / BE-05 / BE-22 修复的验证
cargo test -p synapse-services --lib --features test-utils,friends friend_room_service
cargo test -p synapse-services --lib --features test-utils media::
cargo test -p synapse-storage --lib media::chunked_upload
# BE-07 修复的验证（旧谓词下 restricted_join_with_unreplicated_space_fails_closed 会失败）
cargo test -p synapse-services --lib --features test-utils restricted_join
# BE-02 修复的验证（旧无界实现下 test_get_members_page_applies_limit_and_offset 会返回 3 条而失败）
cargo test -p synapse-storage --lib room_summary::
cargo clippy --workspace --all-targets --features test-utils --locked -- -D warnings

# 契约门禁（本轮已绿）
bash scripts/contract/check_route_contract.sh

# 2026-12-03 复审增量（详见 artifacts/backend-review-2026-12-03.md §1）
cargo check --workspace --locked
python3 scripts/ci/check_unauthorized_errcode.py
python3 scripts/ci/check_doc_line_refs.py
python3 scripts/ci/check_doc_links.py
python3 scripts/ci/check_doc_metrics.py   # 当前 EXIT=0（PRE-2 已关闭）
git status --short | wc -l                # 0（PRE-1 已关闭）
```

> 行号基于 `main@1cdbe2f0`；`N1`~`N4` 与 `PRE-1`/`PRE-2` 回归证据基于 `HEAD 08b0e4622` + 105 项未提交改动
> （2026-12-03 复审），后续改动可能导致漂移；以函数名 / 文件为准。
> 附录 A 的 5 项统计注释已于交付收尾 `HEAD 4446df36c` 按实测更新（`let _ =` 657 粗口径 / `#[instrument` 4 /
> `allow(dead_code)` 6（生产 3）/ `check_doc_metrics` EXIT=0 / 工作区 0 改动）。
