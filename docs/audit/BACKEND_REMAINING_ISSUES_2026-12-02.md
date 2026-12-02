# 后端遗留问题与优化方案（2026-12-02 复核版）

> 复核基线：`main@1cdbe2f0`（2026-12-02 契约补登后；上一版基线为 `main@5dd97a6c`）
> 范围：synapse-rust 全部生产 crate（`synapse-web` / `synapse-services` / `synapse-storage` /
> `synapse-common` / `synapse-e2ee` / `synapse-federation` / `synapse-cache`）
> 方法：living audit 对账 + 生产代码扫描 + 门禁实跑 + 关键项逐条读码复核
> 严重度：**P0** 数据丢失 / 不可用 / 认证绕过 ｜ **P1** 破坏规范语义或系统性风险 ｜
> **P2** 明确缺陷、有清晰修法 ｜ **RD** 冗余 / 过度开发（不直接产生线上故障，但抬高维护成本）
> 状态：✅ 已关闭 ｜ 🟡 部分修复（仅残留计入侵） ｜ ❌ 仍存在 ｜ 🆕 本轮新增
> 本文只列「仍需动手」的项；已关闭条目以
> [`COMPREHENSIVE_AUDIT_2026-10-22.md`](COMPREHENSIVE_AUDIT_2026-10-22.md) 为准。
> 编号为本文局部编号（`BE-xx` / `PRE-x` / `RD-x`），与 living audit 的 `C-3` / `F-2` / `CODE-10` /
> `ARCH-04` / `B1.2` / `B6.1` 为交叉引用关系。

## 0. 复核结论总览

| 结论 | 条目 |
|------|------|
| ✅ 已关闭 | `PRE-1`、`PRE-2`、`BE-09` |
| 🟡 部分修复（残留列入下表） | `BE-01`（锁泄漏已修，半截数据仍在）、`BE-03`（已回写缓存，线性扫描仍在）、`BE-06`（v12 畸形 event ID 已不成立，`:localhost` 硬编码仍在）、`BE-14`（构造路径已收窄到启动期）、`BE-16`（客户端下载已流式，服务层/联邦仍全缓冲） |
| ❌ 仍存在 | `PRE-3`、`BE-02`、`BE-04`、`BE-05`、`BE-07`、`BE-08`、`BE-10`、`BE-11`、`BE-12`、`BE-13`、`BE-15`、`BE-17`、`BE-18`、`BE-19`、`BE-20`、`BE-21` |
| 🆕 本轮新增 | `BE-22`（P1）、`BE-23`~`BE-25`（P2）、`RD-1`~`RD-10`（冗余 / 过度开发） |

| 类别 | P1 | P2 | 合计 |
|------|----|----|------|
| 正确性 / 可靠性 | 4（BE-01、BE-05、BE-07、BE-22） | 3（BE-11、BE-14、BE-15） | 7 |
| 性能 / 数据层 | 3（BE-02、BE-03、BE-04） | 4（BE-12、BE-13、BE-16、BE-23） | 7 |
| 接口 / 协议语义 | 1（BE-06） | 2（BE-24、BE-25） | 3 |
| CI / 测试 | — | 2（BE-17、BE-18） | 2 |
| 运维 / 数据治理 | 1（BE-08） | 3（BE-10、BE-19、BE-20） | 4 |
| 依赖 | — | 1（BE-21） | 1 |
| **合计** | **9** | **15** | **24** |

> **P0 = 0**：本轮未发现可直接导致数据丢失或认证绕过且当前可利用的问题。`BE-07`（restricted join
> 欠授权）按 P1 计，因为触发条件受房间配置约束；`BE-22`（分块上传）虽可造成媒体内容残缺，但需要
> 客户端重传/乱序，按 P1 计。
> 另有 `RD-1`~`RD-10` 十项冗余/过度开发问题，按独立严重度（高/中/低）列于 §5。

## 1. 交付前置（复核）

| ID | 原问题 | 复核结论 | 证据 / 动作 |
|----|--------|----------|-------------|
| PRE-1 | 工作区未提交改动、`.sqlx` 缓存被删 | ✅ 已关闭 | `git status --short` 为空；`.sqlx` 1358 条全部在册；`bash scripts/ci/check_sqlx_cache_fresh.sh` → `OK: 源码 1398 处静态查询字面量全部命中 .sqlx/ 缓存（0 处跳过）`，EXIT=0 |
| PRE-2 | 文档真值门禁红灯（`DERIVED_TABLE_ROWS 989≠990`、`.rs` 行数漂移） | ✅ 已关闭 | `python3 scripts/ci/check_doc_metrics.py` → `OK 文档度量一致（块内 16 项 / 内联 41 处；测试文件 320 个；基线索引 355 条）`，EXIT=0 |
| PRE-3 | PR 只跑快档，集成 / release 构建 / 覆盖率只在 `main` push、schedule、手动触发 | ❌ 仍存在 | [ci.yml](../../.github/workflows/ci.yml) 的 `Integration Tests`（`:1055`）、`Build Check`（`:1512`）、覆盖率（`:1580`）`if:` 仍只含 `schedule` / `run_slow_tier` / `main` push；PR 仅跑 `test`、`pr-coverage`、`pr-benchmark-gate` |

## 2. P1 清单（复核后）

| ID | 位置 | 问题 | 复核结论 | 建议 |
|----|------|------|----------|------|
| BE-01 | `synapse-services/src/friend_room_service/mod.rs` `create_friend_list_room` | 建房 / 写 `m.friends.list` 失败时锁泄漏；「房已建、state 未写」形成半截数据 | 🟡 锁泄漏已修（内层 async 块统一收口 + 无条件 `release_lock`，`:169-197`）；**半截数据仍在**：`send_state_event` 失败直接 `?` 返回，房间保留，后续请求经 `get_friend_list_room_id` 命中空状态房（`:157-161`） | 失败时补偿：写 state 失败则撤房（或写入待补偿标记 + 后台重试），并补一条「state 写失败→重试不再返回空房」的行为测试 |
| BE-02 | `synapse-storage/src/room_summary/repository/heroes.rs` `get_members` → `synapse-web/src/routes/room_summary.rs` | 成员查询无 `LIMIT`，HTTP 直接返回全量 | ❌ 仍存在：`heroes.rs:5-15` 为 `fetch_all` 无上限；`room_summary.rs:344-347` 直接 `Ok(Json(...))`（同文件 `:31` 的 `limit` 只用于 hero 查询） | 加 `?limit/?from` 分页并 clamp 上限；与 `get_heroes` 共用上限常量 |
| BE-03 | `synapse-services/src/media_service.rs` `find_media_file_name` 及下载路径 | 缓存未命中时 `read_dir` 线性扫整个 media 目录，且不回写缓存 | 🟡 已回写缓存（`remember_file_name`，`:233`）；**线性扫描仍在**（`:242-270`），且无负缓存，miss 每次都重扫；`get_media`（`:274-281`）与 `get_media_file_path`（`:291`）都复用 | 按 `media_id` 直接映射文件名（或哈希分桶子目录）；补负缓存与命中率指标 |
| BE-04 | `synapse-e2ee/src/key_rotation/service.rs`（megolm 分享循环） | 每个 session 串行「查重 → 分享 → 记账」3 次 await，无事务 | ❌ 仍存在：`rotate_megolm_session`（`:303-316`）串行 4 次 await；`forward_keys_for_new_member`（`:452-478`）同样三步串行、无 `tx` | 批量查已有分享记录 + 循环内批量写 + 事务包裹 |
| BE-05 | `synapse-services/src/module_service.rs`（每事件 checker 执行） | `registry.read()` 锁跨 `checker.check().await` 持有；每事件每 checker 写库 3 次且全部 `let _ =` | ❌ 仍存在：`check_third_party_rules`（`:600-641`）读锁在 `for` 循环内跨 await，三条写库均 `let _ =`；spam 路径 `:488/507/511` 同构 | 先克隆 checker 快照再放锁；三条写合并/批量 + 显式错误日志 |
| BE-06 | `synapse-storage/src/space/repository.rs`、`synapse-web/src/routes/federation/membership/invite.rs` | 原描述：v12 房 ID 无域，`split(':').next_back()` 拼出畸形 event ID | 🟡 **原描述失准**：两处已加 `contains(':')` 守卫（`repository.rs:30-33`、`invite.rs:481-490`），v12 分别走 `$<uuid>` 与 `!space_<uuid>:localhost`，不会产生畸形 event ID。残留：`space_id` 的 server 部分被硬编码为 `localhost`，丢失真实 `server_name` | 用配置的 `server_name` 生成 space_id；补 v12 下 space_id 形状测试 |
| BE-07 | `synapse-services/src/room/membership/service.rs` `is_restricted_join_authorized` | state resolution 的 restricted join 在现谓词下欠授权（未读 allow rooms 的 state） | ❌ 仍存在：`service.rs:741-760` 只取本地 `get_joined_rooms` 与 allow 列表做内存交集，不校验 allow 房间自身的 `join_rules` / 成员事件有效性；联邦入站路径未复用该校验 | 补 allow rooms state 读取与有效性校验 + 针对性单测（含本地未复制空间的 fail-closed 分支） |
| BE-08 | 运维 / DR | 备份异地副本落点未定，`BACKUP_OFFSITE_REMOTE` 未配置 | ❌ 仍存在（运维决策，非代码缺陷）：脚本消费方已就绪（`scripts/backup_database.sh:199-212`，未配置时显式 WARNING、同步失败非零退出）；但无真实落点，部署模板中该项仍注释（`docker/deploy/systemd/synapse-backup.service:16`），文档自述待决策 D2（`docs/runbook/DB_RESTORE_DRILL.md:21`） | 先定落点（对象存储），再把「备份校验 + 恢复演练」纳入发布前置 |
| BE-22 | `synapse-services/src/media/chunked_upload.rs`、`synapse-storage/src/media/chunked_upload.rs`、`synapse-web/src/routes/media/upload/chunked.rs` | 🆕 分块编号无范围校验、重传同一块仍累加进度，完成判定只拦「行数 > total」 | ❌ 仍存在：`upload_chunk`（`:97-170`）不校验 `0 <= chunk_index < total_chunks`，路由层还有 `query.chunk_index as i32` 截断（`routes/.../chunked.rs:95`）；`store_chunk` 对同编号 `ON CONFLICT DO UPDATE`（存储 `:175-193`），但 `increment_upload_progress` 无条件 `uploaded_chunks + 1`（存储 `:197-211`）⇒ 网络重试同一块即可提前置 `complete`；完成校验只拒绝「行数 > total」（服务 `:225-232`），不拦「行数不足 / 编号不连续」⇒ 返回 200 但文件残缺。两步写库无事务 | 校验编号区间；按 `(upload_id, chunk_index)` 是否新插入决定是否计数；完成前校验 `COUNT(*) = total_chunks` 且 size 汇总一致；`store_chunk` + 进度更新包一个 `tx` |

## 3. P2 清单（复核后）

| ID | 位置 | 问题 | 复核结论 / 证据 | 建议 |
|----|------|------|-----------------|------|
| BE-10 | `retention_service.rs`、`call_session.rs`、`media/chunked_upload.rs`、`login_token.rs`、`cache/manager.rs` | 写 / 清理路径 `let _ =` 吞错 | ❌ 仍存在且规模上升：生产代码（排除 `tests/`、`test_mocks/`）`let _ =` 实测 **673** 处（上一版文档记 ~531）；指定点仍吞错（如 `retention_service.rs:792-816`、`cache/manager.rs:379/398/1006`） | 先治热路径与隐私路径：至少 `warn!` + metrics；清理失败需可告警 |
| BE-11 | `synapse-services/src/sync_service/response.rs`、`synapse-web/src/routes/admin/server.rs` | `if let Ok(...)` 无 else、统计失败 `unwrap_or(0)` | ❌ 仍存在：`response.rs:278`；`admin/server.rs:157-177` | 透传错误或返回 `null` 并记录日志，避免监控误报 |
| BE-12 | `synapse-storage/src/user/storage.rs` `update_displayname_batch` | 名为批量，实为逐条 UPDATE，无事务 | ❌ 仍存在：`:1250-1264` | `UPDATE ... FROM unnest($1,$2)` 单语句批量 |
| BE-13 | `synapse-storage/src/application_service/repository.rs` | `clear_namespaces()` 与 `insert_namespaces()` 不在同一事务 | ❌ 仍存在：`:120-126` 两次独立 `execute` | 包进同一 `tx` 并批量插入 |
| BE-14 | `synapse-services/src/room/service.rs`、`synapse-common/src/claims.rs` | 构造路径 `expect` panic | 🟡 已收窄：`room/service.rs:217/239/262/273/303` 的 `expect("event_reader required")` 仅由 `wiring/rooms.rs:172` 启动期调用；`claims.rs:141/147` 的 `sub/exp.expect` 调用点恒设值 | 长期仍建议返回 `Result`（`ok_or` + `ApiError`），但线上风险已降为低 |
| BE-15 | `synapse-services/src/friend_room_service/mod.rs`（未抢到锁分支） | 20ms 固定轮询、最长 500ms，单请求最多 25 次 DB 查询 | ❌ 仍存在：`:126-155`（`POLL_INTERVAL_MS=20`、`MAX_WAIT_MS=500`） | 改通知机制（pub/sub）或指数退避 |
| BE-16 | `synapse-services/src/media_service.rs` `get_media` | 全文件读入 `Vec<u8>`，失败 `.ok()` 静默降级 404 | 🟡 客户端下载已走流式（`synapse-services/src/media/download.rs` + `routes/media/download.rs`）；**服务层 `get_media`（`:274-281`）与联邦媒体（`routes/federation/media.rs:38`）仍全量读**，失败仍 `.ok()` | 服务层统一流式接口；联邦路径按需流式；错误显式记录 |
| BE-17 | `.github/workflows/`、`tests/` | 49 处 `#[ignore]`；storage `db_tests` 仅手动 | ⚠️ 计数失准：`grep -rn '#\[ignore' --include='*.rs' src tests` 实测 **41**（unit 27 / e2e 8 / performance 6；含各 crate `src` 共 45）。`synapse-storage` 的 `db_tests` 无 `#[ignore]`，随 CI 常规执行，仅独立 `db-tests-manual.yml` 为手动 | 仍按下沉/夜间阈值处理；修正文档计数口径 |
| BE-18 | 可观测性 | 路由层几乎无请求级 span | ❌ 仍存在：`synapse-web/src` 中 `#[instrument]` 实测 **0** 处，仅 `middleware/security.rs` 与 `server/router.rs` 的 `TraceLayer` 提供请求级 span | 为写路径（send/edit/redact/e2ee）补 span 与 `room_id/event_id` 结构化字段 |
| BE-19 | 部署 / 迁移 | 迁移 forward-only，无 down / 回滚脚本 | ❌ 仍存在：`migrations/` 仅 `00000000_unified_schema_v12.sql`；`migrations/README.md` 明示 forward-fix | 把「备份 + 回滚演练」列为发布前置；破坏性变更单独审计 |
| BE-20 | 性能（需数据） | 中文检索受 `ctype=C` 限制；`events` 未分区、`room_memberships` 无归档 | ❌ 仍存在：`docker/deploy/docker-compose.yml:51` 默认 `--lc-collate=C --lc-ctype=C`；`synapse-storage/src/event/search.rs:26/83` 用 `ILIKE '%…%'`（trgm 索引对 CJK 无效）；基线 SQL 无 `PARTITION BY`；retention 仅删 events/rooms | 业务确认后改 ctype（dump/restore + REINDEX）；按真实数据量评估分区与成员归档 |
| BE-21 | 依赖 | `rand` 三代并存、RustCrypto 新老两代 | ❌ 仍存在：`rand 0.8.7 / 0.9.5 / 0.10.2`、`sha2 0.10.9 / 0.11.0`、`digest 0.10.7 / 0.11.3`、`hmac 0.12.1 / 0.13.0`、`hkdf 0.12.4 / 0.13.0`、`base64 0.22.1 / 0.23.1` | 跟进 `sqlx 0.9`、`rsa 0.10`、`dashmap 7` 正式版；直连旧一代 RustCrypto 优先升级 |
| BE-23 | `synapse-web/src/routes/space/children_hierarchy.rs`、`synapse-services/src/room/space/children.rs` | 🆕 空间层级接口无结果上限、逐子房间 N+1 查询、错误静默降级 | ❌ 仍存在：路由只 clamp `max_depth`（1..10），children 数量无上限（`:69-90`）；服务层对每个 child 各发一次 `get_space_by_room`，且 `if let Ok(Some(..))` 吞错、`num_joined_members` 恒 0（`:158-199`） | 加 `limit/from` 或 children 上限；改 `WHERE room_id = ANY($1)` 批量查询；错误显式记录 |
| BE-24 | `synapse-web/src/routes/admin/notification.rs`、`synapse-storage/src/server_notification/repository.rs` | 🆕 管理端活跃通知列表无分页 | ❌ 仍存在：`:332-338` 无 `limit` 参数，直落 `repository.rs:78-98` 全量 `fetch_all`；同文件 `list_notifications:224`、`get_server_notices:371` 均已 clamp，属漏改 | 对齐兄弟端点加 `limit.clamp(1,100)` + 游标 |
| BE-25 | `synapse-services/src/media_service.rs`（缩略图） | 🆕 缩略图生成失败静默回退原始大图 | ❌ 仍存在：`:337-348` `spawn_blocking` 返回 `Err` 即 `return Ok(original_content)`，客户端请求 32×32 却拿到整份原文件，且无日志 | 区分「不支持的方法」与「生成失败」，后者返回 500/415 并 `warn!` |

## 4. 复核中发现的文档 / 注释失准

- **`BE-06` 的「v12 畸形 event ID」不成立**：两处均有 `contains(':')` 守卫，v12 走无域分支；真实残留是 space_id 硬编码 `:localhost`。
- **`BE-17` 的「49 处 `#[ignore]`」失准**：实测 41（含各 crate `src` 为 45），且 storage `db_tests` 并非手动专用。
- **`BE-10` 的「约 531 处 `let _ =`」偏低**：当前生产代码实测 673。
- **`synapse-common/src/room_versions.rs:131-136` 注释过期**：仍写「v11 可广告为 creatable」，与 `:157` 的 `stable_no_create("11")` 自相矛盾（`BE-09` 实现已关闭，仅注释需修）。
- **`src/common/error.rs` 头注失准**：自称「大量调用点」，实际唯一消费点是 `tests/integration/key_backup_recovery_tests.rs`（见 `RD-5`）。

## 5. 冗余与过度开发（🆕 RD 清单）

> 判定依据：项目未发布、无向后兼容义务；同一职责只允许一份实现；无消费方的抽象/开关按缺陷处理。

| ID | 严重度 | 位置 | 问题 | 建议 |
|----|--------|------|------|------|
| RD-1 | 高 | `synapse-federation/src/signing.rs:296`、`synapse-web/src/routes/federation/mod.rs:47` 等 | MXID 取 `server_name` 同一函数两份逐字拷贝；另有至少 6 处直接 `split(':').next_back()`（`room/service.rs:785`、`space/repository.rs:31`、`invite.rs:485` 等） | 收敛到 `synapse-common` 唯一 helper，所有调用点改用 |
| RD-2 | 高 | `synapse-common/src/crypto.rs:340-363`、`synapse-services/src/one_time_invite_service.rs:74` | token 哈希两套算法：权威 HMAC-SHA256 vs 一次性邀请的裸 SHA256+base64url；另有 6 份 `hash_token` 转发壳；`verify_token_hash` 仍同时接受 legacy 哈希（`:355-363`），`refresh_token_service.rs:83-95`、`auth/session.rs:126` 无条件双查 | 未发布项目无兼容义务：删除 `hash_token_legacy` 与双查分支，统一 `crypto` 一份；一次性邀请改用同一 HMAC |
| RD-3 | 中 | `client_push_service.rs:31/42`、`admin_user_service.rs:71/130`、`friend_room_service/models.rs:112`、`search_service.rs:223`、`space/types.rs:143`、`admin/media.rs:50`、`e2ee/backup.rs:182`、`handlers/thread.rs:215` 等 | 分页结构至少 11 份各自定义（`Page` / `*PageQuery` / `PaginationQuery`），字段与 clamp 语义不一致 | 统一 `Page<T>` + 各域类型别名；clamp 逻辑收口一处 |
| RD-4 | 中 | `synapse-services/src/room/messaging/service.rs:28-29` 等 | `#[cfg(not(feature = "beacons"))]` 死分支：`beacon_service: Option<()>` 占位 + `#[allow(dead_code)]`，而 `beacons` 在 `Cargo.toml:37` 恒为默认开启（另有 8 处同构判断） | 删除非 beacons 分支与占位字段 |
| RD-5 | 中 | `src/common/config/mod.rs`、`src/common/error.rs` | 薄壳层：`config/mod.rs` 仅 30 行 `pub use`，却承载 725 行测试（`tests.rs`）；`error.rs` 仅 12 行 facade，唯一消费点是集成测试 | 测试移入 `synapse-common`；error facade 合并或删除 |
| RD-6 | 中 | `synapse-storage/src/widget.rs:101` 等 | 仅一个实现却保留 trait + `Arc<dyn>` 注入的 `*StoreApi` 约 36 个（如 `WidgetStoreApi` 无 mock、无第二实现） | 无第二实现且无 mock 需求的 trait 直接改用具体类型 |
| RD-7 | 低 | `synapse-storage/src/voice.rs:289/301` | `ensure_test_room` / `ensure_test_event` 标 `#[allow(dead_code)]`，注释「留给未来」（全仓生产 `allow(dead_code)` 仅 3 处，另 1 处属 `RD-4`） | 删除未使用 helper；需要时再加 |
| RD-8 | 低 | `.github/workflows/ci.yml:634/650`、`.githooks/pre-push:58/72` | 同一条 clippy 命令在 CI 与 pre-push 各维护一份，易漂移 | 抽到 `scripts/ci/` 单脚本，两处调用 |
| RD-9 | 低 | `tests/unit/key_backup_shape_only_tests.rs` | 只断言自造 JSON 字面量（头注自认「改坏 handler 不会红」），真实覆盖在 `tests/integration/api_key_backup_route_table_tests.rs` | 删除该 shape-only 层，避免虚假覆盖感 |
| RD-10 | 中 | `src/server/mod.rs`（1908 行）、`synapse-services/src/module_service.rs`（1764 行）、`synapse-storage/src/user/storage.rs`（1813 行） | 巨型文件职责混杂：装配、Prometheus 渲染、worker secret 校验、shutdown、内嵌测试同处一文件 | 拆出 `prometheus` / `worker_check` 子模块；按域拆分存储与模块服务 |

## 6. 建议排期

1. **阶段 0（交付前置）**：先关闭 `PRE-3`（PR 至少跑一次 release 构建 + 集成冒烟）；`PRE-1`/`PRE-2` 已绿，保持。
2. **阶段 1（本迭代，正确性）**：`BE-01`（半截数据补偿）→ `BE-22`（分块上传）→ `BE-05` → `BE-07` → `BE-02` → `BE-03` → `BE-04`。
3. **阶段 2（稳定性 / 性能）**：`BE-10`（先热路径与隐私路径）→ `BE-11` → `BE-12` → `BE-13` → `BE-15` → `BE-16` → `BE-23` → `BE-24` → `BE-25`；`BE-14` 顺手 `Result` 化。
4. **阶段 3（工程化 / 债务）**：`RD-1`、`RD-2`（高优先，直接消除双实现）→ `RD-3`、`RD-4`、`RD-5`、`RD-6`、`RD-10` → `RD-7`、`RD-8`、`RD-9`；同步 `BE-17`、`BE-18`。
5. **阶段 4（等外部条件）**：`BE-08` → `BE-19` → `BE-20` → `BE-21`；`BE-09` 已关闭，仅修 `room_versions.rs` 过期注释。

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
grep -rn "let _ =" --include='*.rs' synapse-* src | grep -v '/tests/' | grep -v 'test_mocks' | wc -l   # 673
grep -rn '#\[ignore' --include='*.rs' src tests | wc -l                                             # 41
grep -rn '#\[instrument' --include='*.rs' synapse-web/src | wc -l                                   # 0
grep -rn '#\[allow(dead_code)\]' --include='*.rs' synapse-* src | wc -l                             # 8（生产 3）
cargo tree -d --workspace

# BE-01 修复的验证
cargo check -p synapse-services --features friends
cargo test -p synapse-services --all-features friend_room_service
cargo clippy -p synapse-services --all-features

# 契约门禁（本轮已绿）
bash scripts/contract/check_route_contract.sh
```

> 行号基于 `main@1cdbe2f0`，后续改动可能导致漂移；以函数名 / 文件为准。
