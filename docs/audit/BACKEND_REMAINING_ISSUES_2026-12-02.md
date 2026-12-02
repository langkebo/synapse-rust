# 后端遗留问题与优化方案（2026-12-02）

> 审查基线：`main@5dd97a6c`（2026-12-02 推送后）+ 当轮工作区
> 范围：synapse-rust 全部生产 crate（`synapse-web` / `synapse-services` / `synapse-storage` /
> `synapse-common` / `synapse-e2ee` / `synapse-federation` / `synapse-cache`）
> 方法：living audit 对账 + 生产代码扫描 + 门禁实跑 + 关键项逐条读码复核
> 严重度：**P0** 数据丢失 / 不可用 / 认证绕过 ｜ **P1** 破坏规范语义或系统性风险 ｜
> **P2** 明确缺陷、有清晰修法
> 本文只列「仍需动手」的项；已关闭条目以
> [`COMPREHENSIVE_AUDIT_2026-10-22.md`](COMPREHENSIVE_AUDIT_2026-10-22.md) 为准。
> 编号为本文局部编号（`BE-xx`），与 living audit 的 `C-3` / `F-2` / `CODE-10` / `ARCH-04` /
> `B1.2` / `B6.1` 为交叉引用关系。

## 0. 总览

| 类别 | P0 | P1 | P2 | 合计 |
|------|----|----|----|------|
| 正确性 / 可靠性 | 0 | 5 | 3 | 8 |
| 性能 / 数据层 | 0 | 3 | 2 | 5 |
| CI / 测试 | 0 | 0 | 2 | 2 |
| 运维 / 可观测性 | 0 | 1 | 3 | 4 |
| 依赖 | 0 | 0 | 1 | 1 |
| **合计** | **0** | **9** | **11** | **20** |

> 计数按表格行计。**P0 = 0**：本轮未发现可直接导致数据丢失或认证绕过且当前可利用的问题；
> `F-2`（restricted join 欠授权）按 P1 计，因为触发条件受房间配置约束。

## 1. 交付前置（先做，约半天）

| ID | 问题 | 证据 | 动作 |
|----|------|------|------|
| PRE-1 | 工作区存在未提交改动，且 `.sqlx` 有缓存被删；此时 `SQLX_OFFLINE` 构建可能缺缓存 | `git status --short`：多个 `M` + `D .sqlx/*.json` | 提交前跑 `cargo sqlx prepare`，再 `cargo check` 三 crate 复核 |
| PRE-2 | 文档真值门禁在当轮工作区红灯（4 处） | `python3 scripts/ci/check_doc_metrics.py` → `DERIVED_TABLE_ROWS 989≠990`、`.rs` 行数漂移 | 用 `--print` 刷新数字；`HEAD` 提交时是绿的，属未提交改动引起 |
| PRE-3 | PR 只跑快档，集成 / release 构建 / 覆盖率只在 `main` push、schedule、手动触发 | [ci.yml](../../.github/workflows/ci.yml) `Integration Tests` / `Build Check` / 覆盖率 job 的 `if:` 条件 | 至少给 PR 加一次 release 构建 + 集成冒烟 |

## 2. P1 清单（建议本迭代修复）

| ID | 位置 | 问题 | 影响 | 建议 |
|----|------|------|------|------|
| BE-01 | `synapse-services/src/friend_room_service/mod.rs`（`create_friend_list_room`） | 建房 / 写 `m.friends.list` 失败时锁泄漏；且「房已建、state 未写」形成半截数据 | 锁要等 5s TTL 才过期，期间并发请求只能轮询；半截房间会被后续请求直接返回 | **锁释放已修**（提交 `b293cb46`：内层 async 块统一收口 + 无条件 `release_lock`）。剩余：建房 + 写 state 做补偿（失败撤房或重试写 state） |
| BE-02 | `synapse-storage/src/room_summary/repository/heroes.rs` `get_members` → `synapse-web/src/routes/room_summary.rs` | 成员查询无 `LIMIT`，HTTP 直接返回全量 | 万人房间内存峰值 + 序列化爆炸 | 加 `?limit/?from` 分页并 clamp 上限 |
| BE-03 | `synapse-services/src/media_service.rs` `find_media_file_name` 及下载路径 | 缓存未命中时 `read_dir` 线性扫整个 media 目录，且不回写缓存 | 文件数增长后每次上传/下载都退化为全目录扫描 | 按 `media_id` 直接映射文件名（或哈希分桶子目录），miss 后回写缓存 |
| BE-04 | `synapse-e2ee/src/key_rotation/service.rs`（megolm 分享循环） | 每个 session 串行「查重 → 分享 → 记账」3 次 await，无事务 | 长寿命加密房新成员加入被阻塞数秒；中途失败状态不一致 | 批量查已有分享记录 + 循环内批量写 + 事务包裹 |
| BE-05 | `synapse-services/src/module_service.rs`（每事件 checker 执行） | `registry.read()` 锁跨 `checker.check().await` 持有；每事件每 checker 写库 3 次且全部 `let _ =` | 消息热路径写放大、审计数据静默缺失、模块热加载被阻塞 | 先克隆 checker 快照再放锁；三条写合并/批量 + 显式错误日志 |
| BE-06 | `synapse-storage/src/space/repository.rs` `split(':').next_back()`；`synapse-web/src/routes/federation/membership/invite.rs` 同类用法 | v12 房 ID 无域（`!opaque`），该写法把整串当 server，拼出 `$uuid:!opaque` 非法 event ID（living audit `C-3` 残留） | 空间父房 / 联邦邀请在 v12 下产生畸形 ID | 新增 `room_id_server_name()` 辅助并按房间版本区分：v12 生成无 domain 的 event ID |
| BE-07 | `docs/audit/ROOM_V12_PLAN_STATUS_2026-09-27.md` §F-2 | state resolution 的 restricted join 在现谓词下欠授权（未读 allow rooms 的 state） | 鉴权语义不完整，特定房间配置下可绕过准入判断 | 补 allow rooms state 读取 + 针对性单测 |
| BE-08 | 运维 / DR | 备份异地副本落点未定，`BACKUP_OFFSITE_REMOTE` 未配置（living audit `B1.2`） | 单机故障即全部备份丢失 | 先定落点（对象存储），再把「备份校验 + 恢复演练」纳入发布前置 |
| BE-09 | `synapse-common/src/room_versions.rs` | v1–v11 全部 `stable_no_create`，只能创建 v12 房 | 与只支持旧房间版本的客户端 / 联邦对端互通受限 | 先确认是否产品决策；若需兼容，按版本开放 `create` 并补对应测试 |

## 3. P2 清单

| ID | 位置 | 问题 | 建议 |
|----|------|------|------|
| BE-10 | `synapse-services/src/retention_service.rs`、`synapse-storage/src/call_session.rs`、`synapse-storage/src/media/chunked_upload.rs`、`synapse-storage/src/login_token.rs`、`synapse-cache/src/manager.rs` | 写 / 清理路径 `let _ =` 吞错（living audit `CODE-10`，全局约 531 处） | 先治热路径与隐私路径：至少 `warn!` + metrics；清理失败需可告警 |
| BE-11 | `synapse-services/src/sync_service/response.rs`、`synapse-web/src/routes/admin/server.rs` | `if let Ok(...)` 无 else、统计失败 `unwrap_or(0)` | 透传错误或返回 `null` 并记录日志，避免监控误报 |
| BE-12 | `synapse-storage/src/user/storage.rs` `update_displayname_batch` | 名为批量，实为逐条 UPDATE，无事务 | `UPDATE ... FROM unnest($1,$2)` 单语句批量 |
| BE-13 | `synapse-storage/src/application_service/repository.rs` | `clear_namespaces()` 与 `insert_namespaces()` 不在同一事务 | 包进同一 `tx` 并批量插入，避免 AS 路由中途失效 |
| BE-14 | `synapse-services/src/room/service.rs`（构造路径）、`synapse-common/src/claims.rs` | `expect("event_reader required")` / `sub.expect` / `exp.expect` 在请求或构造路径 panic | 返回 `Result`，用 `ok_or` 转 `ApiError` |
| BE-15 | `synapse-services/src/friend_room_service/mod.rs`（未抢到锁分支） | 20ms 固定轮询、最长 500ms，单请求最多 25 次 DB 查询，并发时惊群 | 改通知机制（pub/sub）或指数退避 |
| BE-16 | `synapse-services/src/media_service.rs` `get_media` | 全文件读入 `Vec<u8>`，查找/读取失败用 `.ok()` 静默降级为 404 | 统一走 `get_media_file_path` + 流式响应，错误显式记录 |
| BE-17 | `.github/workflows/`、`tests/e2e/` | 49 处 `#[ignore]`（其中 e2e 8 条依赖真实栈）；storage `db_tests` 仅手动 `workflow_dispatch` | 可确定性部分下沉为 mock 集成测试；夜间 E2E 设阈值告警 |
| BE-18 | 可观测性 | `#[instrument]` 几乎都在 services/storage，路由层几乎无请求级 span；`room_id/event_id` 上下文零散 | 为写路径（send/edit/redact/e2ee）补 span 与结构化字段 |
| BE-19 | 部署 / 迁移 | 迁移 forward-only，无 down / 回滚脚本，回滚只能靠备份 | 把「备份 + 回滚演练」列为发布前置；破坏性变更单独审计 |
| BE-20 | 性能（需数据） | 中文检索受 `ctype=C` 限制，`%…%` 走 Seq Scan（living audit `B6.1`）；`events` 未分区、`room_memberships` 无归档（`ARCH-04`） | 等业务确认后改 ctype（dump/restore + REINDEX）；按真实数据量评估分区 |
| BE-21 | 依赖 | `rand` 三代并存、RustCrypto 新老两代（DEP 族） | 卡在上游 MSRV / RC，跟进 `sqlx 0.9`、`rsa 0.10`、`dashmap 7` 的正式版即可 |

## 4. 建议排期

1. **阶段 0（交付前置）**：PRE-1 ~ PRE-3；确认 `main` 与 PR 均为绿。
2. **阶段 1（本迭代，正确性）**：BE-01（补偿部分）→ BE-02 → BE-03 → BE-04 → BE-05 → BE-06 → BE-07。
3. **阶段 2（稳定性 / 性能）**：BE-10（先热路径与隐私路径）→ BE-11 → BE-12 → BE-13 → BE-14 → BE-15 → BE-16。
4. **阶段 3（工程化）**：BE-17 → BE-18 → BE-19。
5. **阶段 4（等外部条件）**：BE-08 → BE-20 → BE-21，以及 BE-09 的产品裁决。

验收建议：每个 BE 项至少补一条能复现问题根因的行为测试（不是 shape-only），并在 PR 描述里贴
「修复前失败 / 修复后通过」的命令输出。

## 5. 已复核排除（避免误报）

- **`--all-features` 构建失败**：曾观察到 `synapse-common/src/test_isolation.rs` 的 `E0282`；
  2026-12-02 复跑 `cargo check -p synapse-common --all-features` 为 **EXIT=0**。当时是并发
  `cargo sqlx prepare` 导致 `.sqlx` 瞬时缺失，不是代码问题。
- **SQL 注入面**：`format!` 拼 SQL 仅出现在 `pruning.rs`、`maintenance.rs` 等，来源是文件内
  硬编码表名 / 索引名，无用户输入。
- **异步阻塞 I/O**：`std::fs` / `std::thread::sleep` 均在 `spawn_blocking` 内。
- **clippy allow**：172 处全部带理由，无理由项为 0。
- **真实后端测试**：本地 / 手动运行是既定方案，不算缺陷；覆盖缺口见 BE-17。

## 附录 A：证据与复跑命令

```bash
# 文档真值 / 静态 SQL / sleep / clippy allow 棘轮
python3 scripts/ci/check_doc_metrics.py
bash scripts/ci/check_sqlx_dynamic_ratio.sh
python3 scripts/ci/check_sleep_ratchet.py
python3 scripts/ci/check_clippy_allow_ratchet.py

# 忽略用例统计
grep -rn "#\[ignore" --include=*.rs src tests | wc -l

# BE-01 修复的验证
cargo check -p synapse-services --features friends
cargo test -p synapse-services --all-features friend_room_service   # 90 passed / 0 failed
cargo clippy -p synapse-services --all-features
```

> 行号基于 `main@5dd97a6c` + 当轮工作区，后续改动可能导致漂移；以函数名 / 文件为准。
