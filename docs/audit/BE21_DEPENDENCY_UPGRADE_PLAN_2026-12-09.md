# BE-21 依赖版本分裂治理：基线报告与升级实施方案

> 日期: 2026-12-09
> 状态: 方案待确认（本文档为「先出基线+方案，再执行」的交付物）
> 关联: `docs/synapse-rust/DEPENDENCY_UPGRADE_TRACKER.md`（唯一权威跟踪表）、`scripts/ci/check_duplicate_deps_ratchet.py`（棘轮门禁）
> 目标: 把 CI 口径的版本分裂组从 **24** 降到 **14**，并把工具链统一到 1.100.1（MSRV 抬到 sqlx 0.9 要求的 1.94）

---

## 0. 结论摘要（TL;DR）

1. **需求里有 3 项在当前 HEAD 已经完成或不可行**，不应重复施工（详见 §2）：
   - `redis` 已是 1.7.1；`socket2` 分裂**已消除**（树中已无该 crate）。
   - `rsa` 已是 0.10（dev 依赖，0.9.10 只是 `Cargo.lock` 残留、不可达）。
   - `argon2` 已是 0.6，走 `password-hash 0.6 → getrandom 0.4` 新代，**不持有 `rand 0.8`**；升级它对 `rand` 锁定零收益。
2. **真正能消除最大族冲突的唯一动作**：工具链升 ≥1.94 → `sqlx 0.8 → 0.9`。
   - `sqlx 0.9.1` 实际依赖：`digest 0.11.2 / hkdf 0.13 / hmac 0.13 / md-5 0.11 / sha2 0.11 / rand 0.10.1`（取自其 `Cargo.toml`）。
   - 预计 **一族 A 7 组全消 + `rand_chacha` 整组消 + `rand`/`rand_core` 各降一版**，即 **24 → 14 组（Δ −10）**。
   - **`base64` 与 `num-bigint` 不会消**：`sqlx 0.9.1` 仍用 `base64 0.22.1`、`num-bigint 0.4.x`（已核对上游 `Cargo.toml`）。
3. **「无残留多版本分裂」不可达**：升级后仍有 12 个多版本 crate 名 / 14 组，全部由上游锁定（见 §4.2）。验收标准应改为「**收敛到 14 组并收紧棘轮**」，而非归零。
4. 迁移成本集中在三处：工具链改点（约 25 个文件）、`sqlx::query*(&...)` 需包 `AssertSqlSafe`（**192 处**）、`.sqlx` 离线缓存全量重生成（**1447 个文件**，需 sqlx-cli 0.9 + 真实 PostgreSQL）。

---

## 1. 前置准备：基线报告

### 1.1 复现命令（权威口径）

```bash
# ① CI 门禁口径（Linux x86_64 目标解析）——本报告与棘轮的唯一权威数字
cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu --color never
python3 scripts/ci/check_duplicate_deps_ratchet.py     # 当前 PASS，exit=0

# ② 宿主口径（macOS）——仅作对照，比 Linux 多 1 组（core-foundation）
cargo tree -d --workspace --locked --color never

# ③ 反查某版本的直接依赖者
cargo tree -i <crate>@<ver> --depth 1 --workspace --target x86_64-unknown-linux-gnu

# ④ 关键版本速查
grep -A1 'name = "sqlx"' Cargo.lock
```

> ⚠️ 统计口径（与 tracker §0 一致，逐字可复现）：`cargo tree -d` 输出列 0 行按 crate 名连续聚合；
> 同名**不同版本数 ≥2** 记为一个「分裂组」；同名仅 1 版本但多来源记为「同版本多来源」。
> ⚠️ 必须带 `--target x86_64-unknown-linux-gnu`：宿主 macOS 会把 `core-foundation`（仅 macOS）多算 1 组。

### 1.2 基线数字（2026-12-09 实测）

| 口径 | crate 名 | 多版本名 | **分裂组** | 同版本多来源 | 门禁 baseline |
|------|----------|----------|-----------|--------------|----------------|
| **CI / Linux x86_64（权威）** | 42 | 20 | **24** | 22 | `scripts/ci/duplicate_deps_baseline` = **24**（PASS） |
| 宿主 macOS（对照） | 37 | 21 | 25 | 16 | — |

> 两口径唯一差异是 `core-foundation 0.9.4 / 0.10.1`（仅 macOS 生效，Linux 树里没有）。
> `DEPENDENCY_UPGRADE_TRACKER.md` §0 记的「25 组 / 21 名」是**宿主口径**；CI 棘轮用的是 **24**。本方案全程以 **24** 为基线。

### 1.3 当前关键版本

| 依赖 | 当前 | 性质 | 备注 |
|------|------|------|------|
| `rustc` / `rust-version` | 1.93.0 | 工具链 | `rust-toolchain.toml` + 根/9 成员 `rust-version` 全部 1.93.0 |
| `sqlx` | **0.8.6** | 生产 | workspace 声明 `sqlx = { version = "0.8" }` |
| `redis` | 1.7.1 | 生产 | 已是 1.x，`socket2` 已收敛 |
| `argon2` | 0.6.0 | **dev**（synapse-common） | 已是新代，**不影响 `rand`** |
| `rsa` | 0.10.0 | **dev**（synapse-services） | 锁中 0.9.10 不可达，`cargo update` 可剪除 |

### 1.4 逐组明细（Linux 口径，20 个多版本名 / 24 组）

> 「←」后为该版本的一层直接依赖者（`cargo tree -i <name>@<ver> --depth 1`）。
> `●` 表示本项目 workspace crate 直连。

| # | crate | 版本 ← 直接依赖者 | 族 | 生产/构建期 |
|---|-------|-------------------|----|-------------|
| 1 | `base64` | 0.22.1 ← `sqlx-core/postgres 0.8.6`、`reqwest`、`tonic`、`jsonwebtoken`、`pem`、`hyper-util`、`wiremock`、● 多数成员 / 0.23.1 ← `lettre 0.11.24`、`email-encoding`、`vodozemac 0.11.2` | G | 生产 |
| 2 | `block-buffer` | 0.10.4 ← `digest 0.10.7` / 0.12.1 ← `cipher 0.5.2`、`digest 0.11.3` | A | 生产 |
| 3 | `cpufeatures` | 0.2.17 ← `sha2 0.10.9` / 0.3.0 ← `aes 0.9`、`argon2 0.6`、`sha1 0.11`、`sha2 0.11` 等 | A | 生产 |
| 4 | `crypto-common` | 0.1.7 ← `digest 0.10.7` / 0.2.2 ← `aead`、`cipher`、`digest 0.11`、`elliptic-curve`、`rsa 0.10` 等 | A | 生产 |
| 5 | `deadpool` | 0.12.3 ← `wiremock 0.6.5`（dev）/ 0.13.1 ← `deadpool-redis 0.23.1` | D | dev/prod 混合 |
| 6 | `deadpool-runtime` | 0.1.4 ← `deadpool 0.12.3` / 0.3.1 ← `deadpool 0.13.1` | D | 同上 |
| 7 | `digest` | 0.10.7 ← `hmac 0.12.1`、`md-5 0.10.6`、`sha2 0.10.9` / 0.11.3 ← `blake2`、`ecdsa`、`hmac 0.13`、`sha1 0.11`、`sha2 0.11`、`rsa 0.10` 等 | A | 生产 |
| 8 | `foldhash` | 0.1.5 ← `hashbrown 0.15.5` / 0.2.0 ← `hashbrown 0.17.1` | C | 生产 |
| 9 | `getrandom` | 0.2.17 ← `rand_core 0.6.4`、`ring 0.17.14` / 0.3.4 ← `rand_core 0.9.5` / 0.4.3 ← `rand 0.10.2`、`uuid`、`tempfile`、`vodozemac` 等 | B | 生产 |
| 10 | `hashbrown` | 0.14.5 ← `dashmap 6.2.1` / 0.15.5 ← `hashlink 0.10.0`、`sqlx-core 0.8.6` / 0.17.1 ← `indexmap 2.14`、`lru 0.18` | C | 生产 |
| 11 | `hkdf` | 0.12.4 ← `sqlx-postgres 0.8.6` / 0.13.0 ← `hpke 0.14`、`vodozemac`、● `synapse-common`/`synapse-e2ee` | A | 生产 |
| 12 | `hmac` | 0.12.1 ← `hkdf 0.12.4`、`sqlx-postgres 0.8.6` / 0.13.0 ← `hkdf 0.13`、`rfc6979`、`rsa 0.10`、`vodozemac`、● 多成员 | A | 生产 |
| 13 | `itertools` | 0.13.0 ← `criterion 0.8.2`、`criterion-plot`（dev）/ 0.14.0 ← `prost-derive`、`rav1e 0.8.1` | I | dev/构建期 |
| 14 | `libwebp-sys2` | 0.1.11 ← (WebP 链) / 0.2.0 ← `webp-animation 0.10`（经 dev `image 0.25`） | K | dev |
| 15 | `num-bigint` | 0.4.8 ← `bigdecimal 0.4`、`num-rational`、`simple_asn1`、`sqlx-postgres 0.8.6` / 0.5.1 ← **`redis 1.7.1`** | E | 生产 |
| 16 | `rand` | 0.8.7 ← **`sqlx-postgres 0.8.6`（唯一来源）** / 0.9.5 ← `opentelemetry_sdk 0.31`、● 多成员 / 0.10.2 ← `quickcheck`（dev）、`vodozemac`、● `synapse-services`（`rand010`） | B | 生产 |
| 17 | `rand_chacha` | 0.3.1 ← `rand 0.8.7` / 0.9.0 ← `rand 0.9.5` | B | 生产 |
| 18 | `rand_core` | 0.6.4 ← `rand 0.8.7`、`rand_chacha 0.3.1` / 0.9.5 ← `rand 0.9.5`、`rand_chacha 0.9` / 0.10.1 ← `rand 0.10.2`、`rsa 0.10`、`ed25519-dalek 3`、`elliptic-curve` 等 | B | 生产 |
| 19 | `sha2` | 0.10.9 ← `sqlx-core`/`sqlx-macros-core`/`sqlx-postgres 0.8.6` / 0.11.0 ← `ed25519-dalek 3`、`hpke`、`p256`、`rsa 0.10`、`vodozemac`、● 多成员 | A | 生产 |
| 20 | `syn` | 2.0.119 ← 25+ 过程宏（含 `sqlx-macros 0.8.6`）/ 3.0.3 ← `async-trait`、`serde_derive`、`thiserror-impl`、`tokio-macros` 等 | H | 构建期（不进二进制） |

### 1.5 影响范围判定

- **会进入发布二进制的分裂**：族 A（`digest/sha2/hmac/hkdf` 的 0.10 代，被 `sqlx-postgres` 的 SCRAM 认证实际链接）、`rand/rand_core/rand_chacha/getrandom`、`hashbrown/foldhash`、`num-bigint`、`base64`。⇒ 升级有真实体积/安全收益。
- **仅构建期（proc-macro）**：`syn 2/3`。不影响二进制。
- **仅 dev**：`libwebp-sys2`、`itertools`（criterion）、`deadpool 0.12`（wiremock）、`argon2`、`rsa`。不影响生产产物。
- **仅 macOS**：`core-foundation`（不在 Linux 计数内）。

---

## 2. 可行性纠偏（与原始需求的差异）

| 原始需求 | 现状核实 | 处理结论 |
|----------|----------|----------|
| ② `redis` 升 1.x 解 `socket2` | 已是 **1.7.1**；`socket2 0.6.5` 单一版本，树中**不再出现** | **已完成，跳过** |
| ④ 升 `rsa` 至最新稳定 | 已是 **0.10.0**（dev）；0.9.10 仅锁残留不可达 | **已完成，跳过**（执行期 `cargo update` 剪除残留） |
| ④ 升 `argon2` 解 `rand` 锁定 | `argon2 0.6`（dev）走 `password-hash 0.6 → getrandom 0.4`；`rand_core 0.6.4` 的来源只有 `rand 0.8.7`/`rand_chacha 0.3.1`，**与 argon2 无关** | **升级 argon2 无收益；`rand 0.8` 只由 `sqlx` 持有，靠升 sqlx 解除** |
| ④ 解除 `rand` 锁定 | `rand 0.9` 由 `opentelemetry_sdk 0.31`（直到 0.33.1 仍 `rand ^0.9`）硬锁；`rand 0.10` 由 `vodozemac`/`quickcheck`/`rand010` 固定 | **0.9 分支本地无解**；只要升 sqlx，`rand 0.8` 即消失，0.9/0.10 仍需并存（见 §4.2） |

---

## 3. 升级实施方案（分阶段、可回滚）

### 阶段 0 — 工具链升级到 1.100.1（前置阻塞解除）

> 目的：满足 `sqlx 0.9.1` 的 `rust-version = 1.94.0`。工具链取最新 stable **1.100.1**；`rust-version`（MSRV 声明）建议写 **1.94.0**（真实下限），二者语义不同、不要混为一谈。

**改点清单（约 25 个文件）：**

| 类别 | 文件 | 改法 |
|------|------|------|
| 工具链 pin | `rust-toolchain.toml` | `channel = "1.100.1"` |
| MSRV 声明 | `Cargo.toml`、`synapse-common`、`synapse-cache`、`synapse-storage`、`synapse-e2ee`、`synapse-federation`、`synapse-services`、`synapse-test-utils`、`synapse-web`、`synapse-alert-handler` 的 `Cargo.toml` | `rust-version = "1.93.0"` → `"1.94.0"`（10 处） |
| CI | `.github/workflows/{ci,db-tests-manual,e2ee-interop,benchmark,route-contract,ledger-export,e2e-http,format-governance}.yml` | `1.93.0` / `toolchain:` → `1.100.1`（建议优先引用 `rust-toolchain.toml`，减少硬编码） |
| 镜像 | `docker/Dockerfile`、`docker/complement/Dockerfile`、`docker/deploy/alert-handler/Dockerfile` | 更新 `RUST_BUILDER_IMAGE=rust:1.100.1-slim-bookworm@sha256:<新 digest>`（digest 需 `docker manifest inspect` 实取，**不得臆造**；三处必须一致） |
| 脚本 | `scripts/ci/check_memory_budget.py`、`scripts/quality/rustfmt_all.sh` | 版本串同步 |
| 模板/文档 | `docs/templates/manual-db-test-workflow.yml`、`TESTING.md` 等 | 版本串同步（非阻塞，随阶段 4 一起） |

**风险**：跨 7 个 minor，`-D warnings` 下可能出现新 clippy lint / `rustfmt` 行为变化。
**验收**：`cargo +1.100.1 fmt --all -- --check`、`cargo +1.100.1 clippy --workspace --all-targets --all-features --features test-utils -- -D warnings` 全绿；此阶段**不改依赖语义**，依赖组数应保持 24。

**回滚点 R0**：还原 `rust-toolchain.toml`/CI/镜像 pin 即可，无依赖图变更。

---

### 阶段 1 — `sqlx 0.8 → 0.9`（核心，消除族 A 与 `rand 0.8`）

#### 1a. 版本与 feature

- `Cargo.toml`（workspace）：`sqlx = { version = "0.8" }` → **`"0.9"`**。
- 根包与各成员已用的 features（`postgres, runtime-tokio, chrono, json, uuid, ipnetwork, migrate, macros, bigdecimal`）在 0.9 仍存在；需逐项核对 0.9 的 `sqlx.toml`/feature 重排。
- **`ipnetwork` 上限抬到 0.21.1**：若本项目有直连 `ipnetwork` 声明，需同步到 `0.21`，避免类型不匹配。

#### 1b. API 不兼容（已定位到行级的量化）

| 变更 | 影响面 | 处理 |
|------|--------|------|
| `query*/query_as*/query_scalar*` 现要求 `impl SqlSafeStr`（仅 `&'static str` 与 `AssertSqlSafe` 实现） | **192 处** `sqlx::query*(&…)`（动态 SQL） | 用 `sqlx::AssertSqlSafe(<inner>)` 包裹；`&'static str` 字面量无需改 |
| Postgres 默认 `generic plan`，`query!` 宏的**可空性推断可能变化** | 1493 处编译期宏的产物类型 | 重生成 `.sqlx` 后编译，按报错把字段改成 `Option<T>` 或反之 |
| `Migrate` trait 重大调整、`Migrator::set_*` 返回 `&mut Self` | 2 处 `Migrate`/`Migrator`/`migrate!` | 逐处按 0.9 API 调整（本项目基本用 `sqlx::migrate!` 内嵌） |
| `RawSql` 增加 DB 类型参数；`PgAdvisoryLockGuard` 去掉生命周期参数 | 若用到 | 按编译错误修 |

#### 1c. `.sqlx` 离线缓存重生成（关键，易漏）

- 现状：`.cargo/config.toml` 设 `SQLX_OFFLINE=true`；`.sqlx` 有 **1447 个缓存文件**，`sqlx-cli` 为 **0.8.6**。
- 必须：
  1. 安装 **sqlx-cli 0.9.x**（注意 0.9 起 `cargo install --locked sqlx-cli` 方式已变，用官方推荐方式）；
  2. 起一个已应用迁移的 PostgreSQL（`TEST_DATABASE_URL` 指向的测试库，**不得在命令里写明文密码**）；
  3. `cargo sqlx prepare --workspace -- --all-features`（或与 CI 一致的 feature 集）全量重写 `.sqlx`；
  4. 复核缓存文件数量无异常骤减（避免部分查询未被采集）。
- 该步骤要求真实数据库；**这是本方案唯一无法纯离线复现的环节**，须在验证环境执行。

**回滚点 R1**：还原 workspace `sqlx = "0.8"` + `git checkout -- .sqlx` + `git checkout Cargo.lock`，即回到阶段 0 后的 24 组状态。

---

### 阶段 2 — 依赖树复核与棘轮收紧

```bash
cargo update                                   # 剪除 rsa 0.9.10 等锁残留
cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu --color never   # 期望 14 组
python3 scripts/ci/check_duplicate_deps_ratchet.py --update   # baseline 24 → 14（只许收紧）
python3 scripts/ci/check_duplicate_deps_ratchet.py            # 复核 PASS
```

同时更新 `docs/synapse-rust/DEPENDENCY_UPGRADE_TRACKER.md`：§0 基线、§2 族表（族 A 归零、族 B 7→4）、§3 明细删除已消组、§7 记录本次变更。

---

## 4. 预期收益（逐组可验证）

### 4.1 升级后应消除的 10 组（24 → 14）

| 消除的 crate | 版本 | 依据（`sqlx 0.9.1` 上游 manifest 实测） |
|--------------|------|------------------------------------------|
| `block-buffer` | 0.10.4 | `digest 0.10` 消失（0.9 用 `digest 0.11.2`） |
| `cpufeatures` | 0.2.17 | `sha2 0.10` 消失（0.9 用 `sha2 0.11`） |
| `crypto-common` | 0.1.7 | 随 `digest 0.10` 消失 |
| `digest` | 0.10.7 | 0.9 用 `digest 0.11.2` |
| `hkdf` | 0.12.4 | 0.9 用 `hkdf 0.13` |
| `hmac` | 0.12.1 | 0.9 用 `hmac 0.13` |
| `sha2` | 0.10.9 | 0.9 用 `sha2 0.11` |
| `rand_chacha` | 0.3.1 | 仅 `rand 0.8` 使用，随其消失 |
| `rand`（-1 版） | 0.8.7 | `sqlx-postgres` 0.9 改用 `rand 0.10.1`；3 版→2 版 |
| `rand_core`（-1 版） | 0.6.4 | 随 `rand 0.8`/`rand_chacha 0.3` 消失；3 版→2 版 |

族 A：7 → **0**；族 B：7 → **4**（`getrandom` 因 `ring` 仍用 0.2 维持 2 组）。

### 4.2 升级后仍残留的 12 个多版本名 / 14 组（上游锁定，**无法在本仓库消除**）

| crate | 版本 | 谁是上游锁 |
|-------|------|-----------|
| `base64` | 0.22.1 / 0.23.1 | `sqlx 0.9.1` 仍用 0.22；`lettre`/`vodozemac` 用 0.23 |
| `num-bigint` | 0.4.8 / 0.5.1 | `sqlx-postgres 0.9.1` 仍写 `num-bigint 0.4.3`；`redis 1.x` 用 0.5 |
| `hashbrown` | 0.14 / 0.15 / 0.17 | `dashmap 6`、`hashlink 0.10`（config/yaml）、`indexmap 2`/`lru` |
| `foldhash` | 0.1 / 0.2 | 随 `hashbrown 0.15/0.17` |
| `getrandom` | 0.2 / 0.3 / 0.4 | `ring 0.17` 用 0.2；`rand_core 0.9` 用 0.3；新代用 0.4 |
| `rand` | 0.9 / 0.10 | `opentelemetry_sdk` 锁 0.9；`vodozemac`/`rand010` 锁 0.10 |
| `rand_core` | 0.9 / 0.10 | 同上 |
| `deadpool` | 0.12.3 / 0.13.1 | `wiremock`(dev) vs `deadpool-redis` |
| `deadpool-runtime` | 0.1.4 / 0.3.1 | 随 `deadpool` |
| `itertools` | 0.13 / 0.14 | `criterion 0.8` vs `prost/rav1e` |
| `libwebp-sys2` | 0.1 / 0.2 | dev `image 0.25` 的 WebP 链 |
| `syn` | 2 / 3 | proc-macro 生态分代（`serde_derive`/`thiserror` 用 3，大量宏用 2） |

> ⇒ 验收口径必须写成「**收敛到 14 组并收紧棘轮**」，不能写「归零」。

---

## 5. 验证与验收

### 5.1 门禁命令（按顺序）

```bash
cargo +1.100.1 fmt --all -- --check
SQLX_OFFLINE=true cargo +1.100.1 clippy --workspace --all-targets --features test-utils --all-features --locked -- -D warnings
SQLX_OFFLINE=true cargo nextest run --workspace --features test-utils        # 单元/集成
# E2E / DB 测试按仓库既有 workflow（db-tests-manual / e2e-http）用真实 PostgreSQL 跑
python3 scripts/ci/check_duplicate_deps_ratchet.py                          # baseline=14
cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu       # 人工确认无新增组
cargo metadata --locked >/dev/null && echo "Cargo.lock OK"
```

### 5.2 验收标准（对原始需求的校准版）

| 需求 | 校准后的可验收标准 |
|------|--------------------|
| 全量测试通过 | 单元 + 集成 + E2E 全绿（需真实 PostgreSQL + 重生成的 `.sqlx`） |
| 二进制体积减小 | 发布前用 `cargo build --release`（或 release-perf）**先测「升级前」基线**，升级后再测；用 `ls -l target/release/synapse-rust` + `du -h` 对比。**如实报告差值**：去重主要移除 `sqlx` 旧一代 SCRAM 加密代码，预期为**小幅下降**，不承诺显著缩小（`syn`/dev 链不进二进制） |
| `Cargo.lock` 无残留分裂 | 分裂组 **24 → 14**、族 A 归零；**不要求归零**（§4.2 的 11 个名由上游锁定） |

### 5.3 体积测量协议（可复现）

```bash
# 升级前（在阶段 0 之前的干净 HEAD 上先做一次并记录）
cargo build --release --locked
ls -l target/release/synapse-rust; du -h target/release/synapse-rust
# 升级后
cargo build --release --locked
ls -l target/release/synapse-rust; du -h target/release/synapse-rust
```

---

## 6. 回滚方案

| 层级 | 操作 | 效果 |
|------|------|------|
| R0（阶段 0 后） | `git checkout -- rust-toolchain.toml .github docker` | 回退工具链，依赖图不变（24 组） |
| R1（阶段 1 后） | `git checkout -- Cargo.toml Cargo.lock .sqlx` + 还原 `sqlx` 版本 | 回到阶段 0 状态 |
| 整体 | 在独立分支施工；失败 `git reset --hard <base>` | 一键回到升级前 |

**施工前必做**：`git switch -c be21-sqlx-0.9-upgrade`；`cp Cargo.lock /tmp/Cargo.lock.be21.bak`；记录升级前 release 体积。

---

## 7. 风险与缓解

| 风险 | 影响 | 缓解 |
|------|------|------|
| 工具链 1.93→1.100.1 新 clippy lint 在 `-D warnings` 下炸红 | 阶段 0 卡住 | 优先 `toolchain.toml` 统一版本、少硬编码；先跑 clippy 收集再批量修 |
| `query!` 宏可空性因 generic plan 变化 | 编译错误集中在 `Option<T>` | 以 `.sqlx` 重生成的报错为准逐个改 |
| `.sqlx` 重生成不完整 | 运行期 SQL 类型错 | 校验缓存数量；CI 跑 `--all-features` 全量测试兜底 |
| 192 处 `AssertSqlSafe` 漏改/误包 | 编译失败或语义变化 | 只包动态 SQL；`&'static str` 不动；用编译器驱动 |
| Docker builder digest 未实取 | 镜像构建失败 | 必须 `docker manifest inspect rust:1.100.1-slim-bookworm` 取真实 digest，三处一致 |
| 二进制体积未降反升 | 不满足「减小」预期 | 如实报告；去重与体积非强相关，主要以安全/可维护性为目标 |

---

## 8. 复现环境说明

- 唯一无法纯离线复现的环节：`.sqlx` 重生成，需已迁移的 PostgreSQL（用 `TEST_DATABASE_URL`，密码走环境变量）。
- 其余步骤均可用上文命令在干净 checkout 上复现。
- `Cargo.lock` 由 `cargo update` + `cargo build` 生成，提交前须 `cargo metadata --locked` 通过。

---

## 9. 附：本次实测关键证据

- `cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu` → 42 名 / 20 多版本名 / **24 组**；棘轮 `exit=0`。
- `sqlx 0.9.1` 的 `[workspace.dependencies]`：`digest 0.11.2`、`hkdf 0.13`、`hmac 0.13`、`md-5 0.11`、`rand 0.10.1`、`sha2 0.11`、`base64 0.22.1`、`ipnetwork 0.21.1`；`sqlx-postgres` 的 `num-bigint = "0.4.3"`。
- `sqlx 0.9.0` 破坏性变更（摘自官方 CHANGELOG）：MSRV 1.94.0；`SqlSafeStr`/`AssertSqlSafe`；Postgres 默认 generic plan；`Migrate` trait 调整；`RawSql` 泛型化；`PgAdvisoryLockGuard` 去生命周期。
- `rand 0.8.7 / rand_chacha 0.3.1 / rand_core 0.6.4` 的唯一来源均为 `sqlx-postgres 0.8.6`；`ring 0.17.14` 仍拉 `getrandom 0.2.17`。
