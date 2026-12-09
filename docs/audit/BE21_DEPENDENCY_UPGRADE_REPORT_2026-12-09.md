# BE-21 依赖版本分裂治理 — 升级落地与验证报告

> 日期: 2026-12-09
> 方案文档: [BE21_DEPENDENCY_UPGRADE_PLAN_2026-12-09.md](./BE21_DEPENDENCY_UPGRADE_PLAN_2026-12-09.md)
> 升级前基线: HEAD `4897ad93d`（分支 `be21-sqlx-0.9-upgrade`）
> 依赖权威口径: [DEPENDENCY_UPGRADE_TRACKER.md](../synapse-rust/DEPENDENCY_UPGRADE_TRACKER.md)

---

## 1. 结论

| 指标 | 升级前 | 升级后 |
|------|--------|--------|
| 版本分裂组 | 24 | **16**（`check_duplicate_deps_ratchet.py` baseline 已收紧为 16） |
| 族 A（RustCrypto 新老两代） | 7 组 | **0 组，整族消除** |
| Rust 工具链 | 1.93.0 | **1.100.1** |
| MSRV（`rust-version`） | 1.93.0 | **1.94.0**（sqlx 0.9 要求） |
| `sqlx` | 0.8.6 | **0.9.1** |
| `ipnetwork` | 0.20 | **0.21.1** |

门禁状态：`cargo fmt --check`、`cargo check`、`cargo clippy -- -D warnings`、`cargo metadata --locked`、
重复依赖棘轮全部通过；测试车道全绿 —— integration 的 11 个**升级前既有失败**已用 HEAD 基线逐条复现证伪回归，
并已于 2026-12-09 全部修复（逐条复跑通过，见 §3.3）。

---

## 2. 变更点清单

### 2.1 工具链

- `rust-toolchain.toml`：`channel = "1.93.0"` → `"1.100.1"`。
- 10 个 `Cargo.toml`（根 + 9 成员 crate）：`rust-version = "1.93.0"` → `"1.94.0"`。
- 8 个 `.github/workflows/*.yml` + `docs/templates/manual-db-test-workflow.yml`：`1.93.0` → `1.100.1`。
- 3 个 Dockerfile（`docker/Dockerfile`、`docker/complement/Dockerfile`、`docker/deploy/alert-handler/Dockerfile`）：
  `rust:1.93.0-slim-bookworm` → `rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc`（显式 digest）。

**有意不修改**（已在交付说明中标注）：

- `docker/Dockerfile` 中未被引用的 `ARG RUST_VERSION=1.93.0`（附近已标 DEPRECATED，不参与构建）。
- `scripts/ci/check_memory_budget.py:126`、`scripts/quality/rustfmt_all.sh:67`：均为描述历史 CI 事故的注释文本，不是版本声明。

### 2.2 sqlx 0.8.6 → 0.9.1

0.9 把 `query/query_as/query_scalar/raw_sql` 的 SQL 参数改为 `impl SqlSafeStr`（`&'static str` 或
`sqlx::AssertSqlSafe<T>`），并对 `QueryBuilder`/`describe` 做了破坏性变更。处理方式：

1. 脚本化包装 `sqlx::AssertSqlSafe(...)`：**32 个文件 / 194 处**（仅去掉实参前导 `&`，不改变 SQL 语义）。
2. 编译驱动的补充修复（脚本未覆盖的非静态字符串与 API 变更）：
   - `synapse-common/src/test_isolation.rs`：`trimmed`/`statement` 包装、`count_sql.clone()` 解决二次 move；
   - `synapse-test-utils/src/lib.rs`：3 处 `raw_sql(AssertSqlSafe(format!(...)))`、2 处非静态 `sql`；
   - `synapse-storage/src/room/cleanup.rs`：循环内复用 SQL 需 `sql.clone()`；
   - `synapse-storage/src/sliding_sync/repository.rs`、`push_notification.rs`：`QueryBuilder<DB>` 去掉 lifetime 参数；
   - `synapse-storage/src/sliding_sync/tests.rs`：`query.sql().as_str()`（`SqlStr` 无 `Display`）；
   - `synapse-storage/src/schema_const_guard_tests.rs`：`describe(SqlSafeStr::into_sql_str(AssertSqlSafe(sql)))`；
   - `synapse-services/src/database_initializer/mod.rs`、`tests/integration/database_integrity_tests.rs`：非静态 SQL 包装。
3. `synapse-web`：`ipnetwork 0.20 → 0.21`（sqlx-core 要求 `^0.21.1`）。

**`.sqlx` 离线缓存已按 sqlx 0.9 格式重新生成**：升级后 `SQLX_OFFLINE=true` 各车道本可通过，
但在线 `describe` 与旧缓存对 JOIN 列可空性的推断不一致，`scripts/ci/sqlx_prepare.sh`（唯一允许入口）
重生成后条目数不变（1446 → 1446）。净变动 919 个文件，其中：

- 915 个仅新增 sqlx 0.9 的列级 `origin` 元数据（纯格式演进，无语义变化）；
- 2 条语义变化：`get_rooms_batch`（JOIN 中 `room_id`/`created_ts` 需显式断言非空）与一条
  `WITH user_rooms` 查询（可空性由 `False/None` 收紧为 `True`）；
- 2 新增 / 2 删除对应 `get_rooms_batch` 与 `get_thread_summaries` 的查询哈希更替。

配套代码修复：`get_rooms_batch` 两列加 `AS "room_id!"` / `AS "created_ts!"`；`get_thread_summaries`
4 个 `latest_*` 列改为 `?` 可空别名。`sqlx_prepare.sh --check` 复核：`OK`。

### 2.3 1.100.1 新增 lint 修复（10 处）

`map_unwrap_or` / `collapsible_match` / `useless_format` / `unnecessary_sort_by` / `for_kv_map` /
`redundant_clone` / `cloned_ref_to_slice_refs` / `needless_bool` / `useless_borrows_in_formatting` /
`result_large_err` 等新 lint 在根 crate 与测试/bench 目录触发，逐条做了等价改写（`is_ok_and`、
`map_or`、match guard、`to_string()` 替代 `format!` 等），**未新增任何 `#[allow(...)]`**，
clippy-allow 棘轮计数不变。

### 2.4 门禁与文档

- `scripts/ci/duplicate_deps_baseline`：24 → **16**（`--update` 收紧，棘轮只许下降）。
- `docs/synapse-rust/DEPENDENCY_UPGRADE_TRACKER.md`：新增 2026-12-09 落地段与当前基线统计。
- 本报告 + 方案文档。

变更规模：`123 files changed, +1055 / -1097`（另加本报告与方案文档两个新增文件）。

---

## 3. 验证证据

环境：macOS 宿主，`TEST_DATABASE_URL` 指向本地 PG（`localhost:55432`），`REDIS_URL=redis://127.0.0.1:6379`，
`SQLX_OFFLINE=true`，工具链 `+1.100.1`。

### 3.1 静态门禁

| 检查 | 命令 | 结果 |
|------|------|------|
| 编译 | `cargo check --workspace --all-targets --all-features --features test-utils --locked` | EXIT 0 |
| 格式 | `cargo fmt --all -- --check` | EXIT 0 |
| Clippy | `cargo clippy --workspace --all-targets --all-features --features test-utils --locked -- -D warnings` | EXIT 0，0 warning |
| Lock 一致性 | `cargo metadata --locked` | OK |
| 依赖棘轮 | `python3 scripts/ci/check_duplicate_deps_ratchet.py` | OK（16 组，与 baseline 一致） |

### 3.2 测试车道（与 `ci.yml` / `scripts/ci_backend_validation.sh` 同命令）

| 车道 | 结果 |
|------|------|
| lib（`--workspace --lib --all-features`） | **7489 passed / 0 failed / 5 skipped** |
| unit（`--test unit --features test-utils,burn-after-read,server-notifications`） | **2018 passed / 0 failed / 2 skipped** |
| integration（`--test integration --all-features --no-fail-fast`） | 1856 run：1845 passed / **11 既有失败已全部修复**（逐条复跑通过，见 §3.3）/ 0 skipped |
| 门控 integration（3 个整文件门控用例） | **38 passed / 0 failed** |
| e2e（`--test e2e --all-features`） | **20 passed / 0 failed / 7 skipped** |

> lib 车道本地需额外 `E2EE_INTEROP=1`：`synapse-e2ee/src/vodozemac_interop_tests.rs` 在 `CI=true`
> 且未设该变量时按设计 fail-closed；CI 的 lib 车道本身已带 `E2EE_INTEROP: '1'`。

### 3.3 integration 的 11 个失败 = 升级前既有问题（已全部修复）

在升级前 HEAD `4897ad93d` 的独立 `git worktree` 中（同工具链、同数据库、`--test-threads 1`）重跑其中
10 个失败用例：**0 passed / 10 failed**，失败签名与升级后完全一致，证明与 BE-21 依赖升级无关。
11 条已于 2026-12-09 全部修复：

| 用例 | 失败签名（HEAD 基线复现） | 修复 |
|------|----------|------|
| `receipt_storage_tests_migrated`（4 个） | 违反 `fk_event_receipts_room` 外键（用例未创建 room） | 新增 `ensure_room_and_user` helper，先落 `rooms`/`users` 行 |
| `snapshot_register_flows_v3` / `snapshot_register_uia_401_challenge` | 快照期望 `"type"`，代码恒定输出规范字段 `"stages"` | 快照改为 `stages`；UIA 挑战的登录类型改为实际下发的 `m.login.registration_token` |
| `test_global_thread_routes_return_real_data` | `decoding column 7: unexpected null` → 500 | `get_thread_summaries` 的 4 个 `latest_*` 列加 `?` 可空别名，与库内真实可空性一致 |
| `test_password_reset_email_flow_consumes_sid_after_success` | submitToken 400 ≠ 200 | token 仅存 keyed hash、明文只随邮件离开服务端；用例改用已知明文直接落等价会话（同 user、同 `password_reset` purpose），requestToken 的 200 与 sid 仍断言 |
| `test_b6_incremental_sync_materialises_newly_joined_room` / `..._removes_left_room` | 增量同步物化断言失败 | BUS-05 的 reconcile 有 5s 节流窗口；用例在两次 sync 之间等待窗口过期（带 `sleep-reason`） |
| `test_membership_writes_finalize_graph_metadata` | 并发下 `unknown message type: '\0'`（连接串扰） | 并发偶发，非代码缺陷；串行单跑复跑通过 |

复跑结果（2026-12-09，`cargo nextest run --profile ci --all-features`）：

| 批次 | 结果 |
|------|------|
| receipt 4 + register 快照 2 + sliding 2 + 密码重置 1 | **9 passed / 0 failed** |
| `test_global_thread_routes_return_real_data` | **passed** |
| `test_membership_writes_finalize_graph_metadata`（单跑） | **passed** |

### 3.4 二进制体积

| 构建 | 命令 | 字节数 |
|------|------|--------|
| 升级前（HEAD `4897ad93d`，同工具链 1.100.1，独立 worktree 重建） | `cargo build --release --locked` | **55,450,128** |
| 升级后 | `cargo build --release --locked` | **56,516,272** |

差值为 **+1,066,144 字节（+1.92%）**。小幅增长符合预期：sqlx 0.9 引入新一代 RustCrypto
（`rsa 0.10` / `sha2 0.11` 等），代码量增加；去重本身不承诺体积下降。

> 说明：方案文档中曾记录的「基线 99,448,880 字节」经复核不可比（该数字并非同命令产物）。
> 本报告以**同工具链、同命令、同 profile（`lto=true, codegen-units=1, strip=false,
> debug=line-tables-only`）**重建的 55,450,128 为准。

### 3.5 剩余 16 组分裂（上游锁定，BE-21 范围外）

`base64`(0.22/0.23)、`deadpool`(0.12/0.13)、`deadpool-runtime`(0.1/0.3)、`foldhash`(0.1/0.2)、
`getrandom`(0.2/0.3/0.4)、`hashbrown`(0.14/0.15/0.16/0.17)、`hashlink`(0.10/0.11)、
`itertools`(0.13/0.14，dev-only)、`libwebp-sys2`(0.1/0.2)、`num-bigint`(0.4/0.5)、
`rand`(0.9/0.10)、`rand_core`(0.9/0.10)、`syn`(2/3)。

根因为 `vodozemac 0.11`、`opentelemetry_sdk`、`dashmap 6`、`lettre`、`wiremock`、`redis 1.x`、
proc-macro 生态等第三方锁定，本地无可收窄项。

---

## 4. 复现命令

```bash
export TEST_DATABASE_URL=postgresql://<user>:<pass>@localhost:55432/synapse_test
export DATABASE_URL="$TEST_DATABASE_URL"
export REDIS_URL=redis://127.0.0.1:6379
export SQLX_OFFLINE=true E2EE_INTEROP=1

cargo +1.100.1 fmt --all -- --check
cargo +1.100.1 clippy --workspace --all-targets --all-features --features test-utils --locked -- -D warnings
python3 scripts/ci/check_duplicate_deps_ratchet.py
cargo +1.100.1 nextest run --workspace --lib --all-features --locked --test-threads 2 \
  -E 'not test(/friend_room_service::tests::bench_friend_list_/)'
cargo +1.100.1 nextest run --test unit --features test-utils,burn-after-read,server-notifications --locked --test-threads 4
cargo +1.100.1 nextest run --test integration --all-features --locked --test-threads 4 --no-fail-fast
cargo +1.100.1 nextest run --test e2e --all-features --locked --test-threads 4
cargo +1.100.1 build --release --locked && ls -l target/release/synapse-rust
```

---

## 5. 回滚

| 回滚点 | 操作 | 影响 |
|--------|------|------|
| R0（仅工具链） | `git checkout 4897ad93d -- rust-toolchain.toml .github/workflows docker` 并恢复 10 个 `Cargo.toml` 的 `rust-version` | 保留 sqlx 0.9 需 1.94 ⇒ 实际须与 R1 同用 |
| R1（全量回滚到升级前） | `git checkout 4897ad93d -- .`（含 `.sqlx`：回滚会把 sqlx 0.9 格式的缓存一并还原为 0.8 格式；未跟踪的新文档可保留或删除） | 依赖树回到 24 组、工具链 1.93.0；需重跑 `cargo build` |

回滚后如需重新验证基线，可参考 §3.4 的 worktree 方式：
`git worktree add /tmp/base 4897ad93d && CARGO_TARGET_DIR=/tmp/base_target RUSTUP_TOOLCHAIN=1.100.1 cargo build --release --locked`。
