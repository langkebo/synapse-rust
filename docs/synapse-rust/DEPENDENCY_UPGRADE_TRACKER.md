# DEPENDENCY_UPGRADE_TRACKER.md

> 深层重复依赖跟踪表，记录无法通过本地 `[patch]` 解决的 SemVer 不兼容重复依赖。
> 最后更新: 2026-12-16
> 基线: `cargo tree -d --workspace`（在 `cargo update` 后、无本地 `[patch]` 覆盖）
> 权威口径: 本文件是「SemVer 不兼容深层重复依赖」的**唯一权威来源**；`project_rules.md §17.5` 仅作摘要与指引。

---

## 0. 复现命令

```bash
# 列出全部重复依赖组（版本分裂 + 同版本多来源）
cargo tree -d --workspace

# 查看某个重复 crate 的反向依赖（谁引入了它），--depth 1 只看直接依赖者
cargo tree -i <crate>@<version> --depth 1 --workspace

# CI 门禁：把「版本分裂组数」冻结成棘轮（只许减少；BE-21）
python3 scripts/ci/check_duplicate_deps_ratchet.py
```

**统计口径（逐字可复现，2026-10-24 定稿）**：

1. `cargo tree -d --workspace --locked` 的输出里，**列 0 的行**（形如 `name vX.Y.Z`）是每个重复根；
2. 相邻的列 0 行**按 crate 名连续聚合**：同一名字的连续若干行算**一个** crate 名（`base64 v0.22.1` 出现两次 =
   同版本多来源，不是两个组）；
3. 该名字下**不同版本数 ≥ 2** ⇒ `版本分裂组`；**= 1** ⇒ `同版本多来源`；
4. 直接依赖者 = 该根下面缩进一层（`├──` / `└──`）的 crate；树里没展开的（已在别处 `(*)` 标记）用
   `cargo tree -i <crate>@<version> --depth 1 --workspace --locked` 补。

2026-10-24 实测：**101 个列 0 行 → 47 个 crate 名 → 32 个分裂组 + 15 个同版本多来源**。
2026-11-30 实测（`ed25519-dalek 2 → 3` 升级后）：**95 个列 0 行 → 44 个 crate 名 → 33 个分裂组 +
15 个同版本多来源**。同口径的升级前基线（HEAD `904d1512`）为 **36 组 / 47 名 / 15 同版本** ——
也就是说 10-24 记的 32 组在本次升级前已漂移到 36 组；本次升级净消除 3 组
（`curve25519-dalek`、`ed25519`、`ed25519-dalek`），其余组数与 10-24 清单一致。
2026-11-30 实测（族 C 治理，`config 0.14 → =0.15.22` 后）：**42 个 crate 名 → 27 个多版本名 → 31 个分裂组 +
15 个同版本多来源**。净消除 2 组（`hashlink`、`nom`），`ahash 0.8.12` 整包消失。
2026-12-03 实测（BE-21 复核）：**91 个列 0 行 → 42 个 crate 名 → 27 个多版本名 → 31 个分裂组 +
15 个同版本多来源**，与 2026-11-30 完全一致；同日新增门禁
`scripts/ci/check_duplicate_deps_ratchet.py`（baseline `scripts/ci/duplicate_deps_baseline` = 31），
把该数字冻结为棘轮 —— **只许减少，新增即红**。
2026-12-06 实测（`rsa 0.9 → 0.10` + `x509-cert 0.2 → 0.3` + `criterion 0.5 → 0.8` 后）：
**→ 21 个多版本名 → 25 个分裂组 + 16 个同版本多来源**。`rsa 0.10` / `x509-cert 0.3` 让旧一代
RustCrypto（`const-oid 0.9` / `der 0.7` / `pem-rfc7468 0.7` / `pkcs1 0.7` / `pkcs8 0.10` / `signature 2` /
`spki 0.7`）整批退出，净消除 7 组（族 A 13 → 7）；`typenum` 因 `crypto-bigint 0.7`（`rsa 0.10`）重新以
同版本多来源出现（15 → 16）；baseline 已收紧为 **25**。
2026-12-09 实测（**BE-21 落地**：Rust 工具链 `1.93.0 → 1.100.1`、`sqlx 0.8.6 → 0.9.1`、`ipnetwork 0.20 → 0.21`）：
**40 个列 0 行 → 13 个多版本名 → 16 个分裂组**（= Σ(versions−1)）。`sqlx 0.9` 已切到新一代 RustCrypto
（`sha2 0.11` / `rsa 0.10` / `rand 0.10`），旧一代 `digest 0.10` / `sha2 0.10` / `hmac 0.12` / `hkdf 0.12` 整批退出，
**族 A（RustCrypto 新老两代）已整族消除**；`rand 0.8`（唯一来源为旧 `sqlx-postgres`）随之消失。
棘轮 baseline 由 **24 → 16**（`--update` 收紧）。
2026-12-11 实测（**族 C 收敛**：`synapse-common` 的 `config` 从 `=0.15.22` 松到 `0.15`，落 0.15.27、`yaml-rust2 0.11.1`）：
**37 个 crate 名 → 11 个多版本名 → 13 个分裂组**。`hashlink` 收敛到 0.11.1，`hashbrown 0.15.5` 与
`foldhash 0.1.5` 整包退出，族 C 5 → **2 组**；baseline 由 **16 → 13**（`--update` 收紧）。
2026-12-12 实测（**DEP-01/03 收窄取证**：对 13 组逐组跑 `cargo tree -i <crate>@<ver> --depth 1`，
逐组证据见 §3.7）：**37 个 crate 名 → 11 个多版本名 → 13 个分裂组**，与 2026-12-11 **逐项一致**；
`python3 scripts/ci/check_duplicate_deps_ratchet.py` = `OK: … 13 组`（与 baseline 相同，无需 `--update`）。
结论：**13 组全部受上游锁定，本地 0 组可消除**；本轮新增两条硬证据 —— `dashmap` 只有 `7.0.0-rc2`
预发布才切 `hashbrown ^0.15.2`，`opentelemetry_sdk` 直到 0.33.1 的 manifest 仍是 `rand ^0.9`。
2026-12-16 实测（**DEP-01 / DEP-03 系统性复盘**）：全仓同口径复核仍为 **84 个列 0 根行 → 37 个 crate 名 →
11 个多版本名 → 13 个分裂组**（棘轮 `OK`，baseline 13 未动）；逐组重新核验上游 manifest、默认特性开关与
降级边界，并在隔离的三方工作树里实测验证 **3 组可本地下压 → 10 组**（零 Rust 源码改动，
`cargo check --workspace --all-targets --all-features --locked` 通过）。方案与证据见 §8；本轮只输出复盘与
方案，**未改主工作区 `Cargo.toml` / `Cargo.lock` / baseline**。
2026-12-16 落地（**按推荐顺序 1 → 3 → 2 实施**）：`redis` 关默认特性、`webp-animation = "=0.9.0"`、
`lru` 关默认特性 + `indexmap --precise 2.13.1`；同口径实测 **77 个列 0 根行 → 35 个 crate 名 →
9 个多版本名 → 10 个分裂组**，`baseline` 已 `--update` 收紧 13 → 10，
`cargo check --workspace --all-targets --all-features --locked` 通过。

**当前基线统计（2026-12-16 落地后复核）：**

> 复核方式：`cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu` 按 crate 名聚合。
> 产出 **77 个列 0 根行 → 35 个 crate 名 → 9 个多版本名 → 10 个分裂组**（24 个版本实例中的 3 个已退出）。
> CI 门禁 `check_duplicate_deps_ratchet.py` 与本节同口径；2026-12-16 落地 §8.4 三条方案后
> baseline 文件值 = **10**（由 13 单向收紧；更早为 16 / 25 / 31）。
> ⚠️ **`--workspace` 与 `--target x86_64-unknown-linux-gnu` 不可省**（CI 以 Linux 为准；宿主 macOS 可能多出
> 平台专属组）。也不要用 `Cargo.lock` 直接数「同名包 major.minor 不同」来复算 —— 那是错误口径。

| 指标 | 值 |
|------|-----|
| 版本分裂组（同名 ≥2 个不同版本） | **10 组**（2026-12-16 落地 §8.4 后实测；落地前 13 组，再前 16 / 25 / 31 组） |
| 可本地下压至 | **已落地**（2026-12-16 按 §8.4 实施 3 条改动，13 → 10，baseline 已收紧为 10） |
| 不可突破下限 | **10 组**（剩余 10 组逐条受上游硬锁，见 §8.5） |
| 同版本多来源出现（非 SemVer 分裂） | **26 个 crate 名**（2026-12-16 落地后复核，见 §5） |
| 可本地 `[patch]` 解决 | 0 组（全部跨主版本，`[patch]` 只能锁定同主版本） |
| 最大根因 | `vodozemac 0.11` / `opentelemetry_sdk`（`rand 0.9`）/ `dashmap 6`（`hashbrown 0.14`）/ `lettre`+`vodozemac`（`base64 0.23`）/ `wiremock`（`deadpool 0.12`）/ `syn` 2/3 生态 |

**剩余 9 个多版本名（10 组）**：`base64`(0.22/0.23)、`deadpool`(0.12/0.13)、
`deadpool-runtime`(0.1/0.3)、`getrandom`(0.2/0.3/0.4)、`hashbrown`(0.14/0.16)、
`itertools`(0.13/0.14，dev-only)、`rand`(0.9/0.10)、`rand_core`(0.9/0.10)、`syn`(2/3)。
2026-12-16 落地：`num-bigint`、`libwebp-sys2` 整名退出，`hashbrown` 从 0.14/0.16/0.17 收敛到 0.14/0.16
（方案见 §8.4，实测 13 → 10）；剩余 10 组受上游锁定（§8.5）；旧口径「13 组全部零可消除」已过期，原
「13 组 21 个版本实例」的记账也有误（落地前为 **24 个版本实例** = 13 组 + 11 个多版本名，落地后为
**21 个版本实例** = 10 组 + 9 个多版本名）。

> §2/§3 的逐族表已于 **2026-12-11** 按同一口径整体重算（A 0 / B 4 / C 2 / D 2 / E 1 / G 1 / H 1 / I 1 / K 1）；
> 2026-12-16 复盘补记 3 组可下压路径与逐项订正，并按 1 → 3 → 2 落地（见 §8）。

---

## 1. 已消除的重复依赖

| 依赖 | 旧分裂 | 解决方式 | 日期 | 现状 |
|------|--------|----------|------|------|
| `base64` | v0.21.7（via `ron` → `config`） | 禁用 `config` 的 `ron` feature，连带消除 `toml_datetime` / `toml_edit` / `winnow` | 2026-06-13 | ⚠️ 已**回归**：新出现 v0.22.1 / v0.23.1 分裂（详见 §3.6） |
| `socket2` | 0.5.10（via `redis 0.29.5`）/ 0.6.5 | `redis` 升到 1.x 后两侧都落在 `socket2 0.6` | 2026-10-24 复核确认 | ✅ **已消除**（`cargo tree -d` 里不再出现该 crate） |
| `aead` / `aes` / `chacha20` / `chacha20poly1305` / `cipher` / `inout` / `poly1305` / `universal-hash` | RustCrypto 旧一代（`aes 0.8` / `chacha20poly1305 0.10` / `cipher 0.4` …） | 本项目直连侧已升到新一代（`aes 0.9` / `chacha20poly1305 0.11` / `cipher 0.5`），不再双向并存 | 2026-10-24 复核确认 | ✅ **8 组已消除**（族 A 因此从 24 组降到 16 组，见 §3.1） |
| `typenum` | 同版本多来源（旧 §5 记为 16 个之一） | 依赖图收敛为单一来源 | 2026-10-24 复核确认 | ✅ **已消除**（§5 因此从 16 个降到 15 个） |
| `curve25519-dalek` / `ed25519` / `ed25519-dalek` | `curve25519-dalek 4.1.3` / `ed25519 2.2.3` / `ed25519-dalek 2.2.0`（本项目 5 个 crate 直连旧一代；新一代 5.0.0 / 3.0.0 仅经 `vodozemac 0.11`） | 直连 `ed25519-dalek` 升到 `3.0`，并用 `cargo update -p curve25519-dalek@5.0.0 --precise 5.1.0` 把传递侧提到修补版（消除 `RUSTSEC-2026-0620`） | 2026-11-30 | ✅ **3 组已消除**（族 A 从 16 组降到 13 组；API 面零源码改动） |
| `hashlink` / `nom`（连带 `ahash`） | `hashlink 0.8.4`（via `yaml-rust2 0.8.1` ← `config 0.14.1`）/ `nom 7.1.3`（仅 `config 0.14.1`） | `synapse-common` 的 `config` 从 `0.14` 精确锁到 `=0.15.22`：`yaml-rust2` 升到 0.10.4（`hashlink ^0.10`，与 `sqlx-core` 收敛），`nom` 换为 `winnow`；`ahash 0.8.12`（`hashbrown 0.14` 的默认哈希实现，由 `hashlink 0.8.4` 打开）随之整包消失 | 2026-11-30 | ✅ **2 组已消除**（族 F 整族消失、`ahash 0.8.12` 退场）；`hashlink` 于 2026-12-09（`sqlx 0.9.1`）回归、又于 2026-12-11（`config` 松锁）再次消除，**现无分裂**（见 §3.3） |

---

## 2. 根因族总览

**10 组版本分裂落在 6 个仍有分裂的族**（2026-12-16 落地 §8.4 后实测；落地前为 13 组 / 7 族，逐组见 §3；族 A / E / F / J / K 已归零，表中保留行以记录状态）。**主体是族 B（`rand` 系，4 组）与族 C（`hashbrown` 系，1 组）**：`sqlx 0.8.6 → 0.9.1`（2026-12-09）把 RustCrypto 整族收敛为 0 组（§3.1），同时把 `hashlink 0.11` / `hashbrown 0.16` 拉进图；随后 `config` 从 `=0.15.22` 松到 `0.15`（2026-12-11，落 0.15.27 / `yaml-rust2 0.11`）让 config 侧也落到 `hashlink 0.11` / `hashbrown 0.16`，`hashbrown` 因此只剩 `0.14`（`dashmap 6.2`）/ `0.16` / `0.17`（`indexmap`、`lru`）三个版本（§3.3）；2026-12-16 落地后 `hashbrown 0.17` 退出，只剩 `0.14` / `0.16` 两个版本。

> ⚠️ 与 2026-10-04 的 10 族 / 38 组相比，本表是**重算结果**，不是平移：`aead` / `aes` / `chacha20` / `chacha20poly1305` / `cipher` / `inout` / `poly1305` / `universal-hash` 8 组**已消失**（本项目直连的 RustCrypto 依赖已升到新一代，见 §1），`socket2` 也已收敛；新增 `num-bigint`（`redis` 1.x 侧）与 `deadpool` / `deadpool-runtime`（`wiremock` 0.12 ↔ `deadpool-redis` 0.13）两个族。

| 族 | 主题 | 组数（落地前） | 落地后（§8.4） | 优先级 |
|----|------|------|----------------|--------|
| A | RustCrypto 新老两代（`digest` 0.10↔0.11 / `sha2` 0.10↔0.11 / `hkdf` 0.12↔0.13 …） | **0**（已整族收敛，§3.1） | 0 | — |
| B | `rand` 0.9 / 0.10 两代 + `getrandom` 三代 | 4 | 4 | P0 |
| C | `hashbrown`（落地前 0.14 / 0.16 / 0.17；落地后 0.14 / 0.16） | 2 | 1 | P2 |
| D | `deadpool` / `deadpool-runtime`（`wiremock` ↔ `deadpool-redis`） | 2 | 2 | P3 |
| E | ~~`num-bigint`~~（2026-12-16 已整族消除） | 1 | 0 | P2 |
| F | ~~`nom`~~（`config 0.15` 已改用 `winnow`，树中只剩 `nom 8`） | 0 | 0 | — |
| G | `base64`（`lettre`/`vodozemac` 用 0.23） | 1 | 1 | P2 |
| H | `syn` 2↔3（proc-macro 生态换代） | 1 | 1 | P2 |
| I | `itertools`（`criterion` dev-only） | 1 | 1 | P3 |
| J | `core-foundation`（仅 macOS 宿主树；棘轮固定 Linux target，口径内 0 组） | 0 | 0 | — |
| K | ~~`libwebp-sys2`~~（2026-12-16 已整族消除） | 1 | 0 | P3 |
| 合计 | — | **13** | **10** | — |

**族数为什么从 10 变 11**：老的 D 族（`socket2`）整族消失，新的 D/E 两族（`deadpool`、`num-bigint`）各自独立成族 —— 不是把老族拆开，而是分裂集合本身变了（`git log --oneline -- Cargo.lock` 可见 10-24 的 46 处版本变更）。

**2026-11-30 族数 11 → 10**：族 F（`nom`）随 `config 0.14 → 0.15.22` 整族消失（`config 0.15` 用 `winnow` 解析，树中只剩 `nom 8`）；族 C 由 4 组降到 3 组（`hashlink` 收敛，见 §3.3）。

**2026-12-11 组数 25 → 16**：主因是 `sqlx 0.8.6 → 0.9.1`（`d50eb5a97`，2026-12-09，`rust-version` 同步 1.93 → 1.94）—— 它把 RustCrypto 旧一代整链带走（族 A 7 → **0**，§3.1），同时把 `hashlink 0.11` / `hashbrown 0.16` 拉进图，族 C 由 3 升到 **5**（`hashbrown` 四版本 = 3 组，加 `foldhash` 1、`hashlink` 1，见 §3.3）；`rand 0.8` / `rand_core 0.6` / `rand_chacha 0.3` 随 `rsa 0.10` + `sqlx 0.9.1` 退出（族 B 7 → **4**，§3.2）；族 J 只在 macOS 宿主树出现，棘轮口径固定 `x86_64-unknown-linux-gnu` 后计 0（§0；§3.6 保留原记录）。

**2026-12-11 组数 16 → 13（族 C 5 → 2）**：`synapse-common` 的 `config` 从 `=0.15.22` 松到 `0.15`（落 0.15.27），`yaml-rust2` 随之 0.10.4 → 0.11.1（`hashlink ^0.11`），与 `sqlx-core 0.9.1` 收敛到 `hashlink 0.11.1` / `hashbrown 0.16.1` ⇒ `hashlink` 组、`hashbrown 0.15` 组与 `foldhash 0.1` 组同时消失（§3.3）。**精确锁的初衷（躲开 `hashlink 0.11`）在 sqlx 0.9.1 落地后已反向失效**，这是本轮唯一的本地收敛点。

**2026-12-16 复盘并落地（13 → 10 组）**：逐组重验上游 manifest、默认特性开关与降级边界后，找到 **3 条本地路径**（§8.4）并按推荐顺序落地：族 E `num-bigint` 1 → **0**（根 `Cargo.toml:286` 的 `redis` 关默认特性，保住 `streams` / `script`）、族 K `libwebp-sys2` 1 → **0**（`webp-animation = "=0.9.0"`）、族 C `hashbrown` 2 → **1**（`lru` 关默认特性 + `indexmap` 精确锁 2.13.1）。其余族无变化；落地后实测 77 根行 / 35 名 / 9 多版本名 / **10 组**，baseline 收紧为 10。

---

## 3. 版本分裂明细

> 「引入者」为 `cargo tree -i <crate>@<ver> --depth 1` 的直接依赖者；`●` 标记**本项目直连**的依赖（本地可主动升级的一侧）。

### 3.1 族 A — RustCrypto 新老两代（7 组 → **0 组**，已整族收敛）

**2026-12-11 实测**：棘轮口径下族 A **没有任何版本分裂**，旧一代已整链退出锁文件 —— 树中不再有 `digest 0.10` / `sha2 0.10` / `hmac 0.12` / `hkdf 0.12` / `block-buffer 0.10` / `crypto-common 0.1` / `cpufeatures 0.2` / `const-oid 0.9` / `der 0.7` / `pkcs1 0.7` / `pkcs8 0.10` / `pem-rfc7468 0.7` / `spki 0.7` / `signature 2`。

| crate | 版本 | 直接依赖者（`cargo tree -i <crate>@<ver> --depth 1`） |
|-------|------|-----------|
| `digest` | 0.11.3 | `blake2 0.11.0`、`curve25519-dalek 5.1.0`、`hmac 0.13.0`、`md-5 0.11.0`、`rsa 0.10.0`、`sha1 0.11.0`、`sha2 0.11.0`、`signature 3.0.0` |
| `sha2` | 0.11.0 | `ed25519-dalek 3.0.0`、`hpke 0.14.1`、`rsa 0.10.0`、`sqlx-core` / `sqlx-macros-core` / `sqlx-postgres 0.9.1`、`vodozemac 0.11.2`、● 多数 workspace crate（含 `synapse-test-utils`） |
| `hmac` | 0.13.0 | `hkdf 0.13.0`、`rsa 0.10.0`、`sqlx-postgres 0.9.1`、`vodozemac 0.11.2`、● `synapse-common` / `synapse-services` / `synapse-web` / `synapse-rust` |
| `hkdf` | 0.13.0 | `hpke 0.14.1`、`sqlx-postgres 0.9.1`、`vodozemac 0.11.2`、● `synapse-common` / `synapse-e2ee` |
| `block-buffer` | 0.12.1 | `cipher 0.5.2`、`digest 0.11.3` |
| `crypto-common` | 0.2.2 | `aead 0.6.1`、`cipher 0.5.2`、`digest 0.11.3`、`rsa 0.10.0`、`universal-hash 0.6.1` |
| `signature` | 3.0.0 | `ed25519 3.0.0`、`ed25519-dalek 3.0.0`、`rsa 0.10.0` |

其余同族 crate 均单版本：`cpufeatures 0.3.0`、`der 0.8.3`、`spki 0.8.1`、`const-oid 0.10.2`、`pkcs1 0.8.0`、`pkcs8 0.11.0`、`pem-rfc7468 1.0.0`、`elliptic-curve 0.14.3`、`primeorder 0.14.0`、`universal-hash 0.6.1`、`aead 0.6.1`、`cipher 0.5.2`、`aes 0.9.3`、`chacha20 0.10.2`、`chacha20poly1305 0.11.0`、`poly1305 0.9.1`、`hybrid-array 0.4.14`、`crypto-bigint 0.7.11`、`curve25519-dalek 5.1.0`、`ed25519-dalek 3.0.0`。

**收敛过程（历史）**：**24 组**（2026-10-04 基线）→ **16**（2026-10-24，本项目直连的 8 组旧一代升级）→ **13**（2026-11-30，`curve25519-dalek` / `ed25519` / `ed25519-dalek` 三组）→ **7**（2026-12-06，`rsa 0.9 → 0.10` + `x509-cert 0.2 → 0.3`）→ **0**（2026-12-11）：`sqlx 0.8.6 → 0.9.1`（`d50eb5a97`，2026-12-09，`rust-version` 1.93 → 1.94）把最后一个旧一代持有者切到 `digest 0.11` / `sha2 0.11` / `hmac 0.13` / `hkdf 0.13`，连同 `block-buffer 0.10` / `crypto-common 0.1` / `cpufeatures 0.2` 一并退出。

**防复发**：本族归零后，任何旧一代 crate 重新进图都会让 `check_duplicate_deps_ratchet.py` 的组数超过当前 baseline（13）而判红；`cargo update -p <crate> --precise` 时不要把这些 crate 降回 0.10 / 0.12 代。

**检查频率**：每月

### 3.2 族 B — `rand` 0.9 / 0.10 两代 + `getrandom` 三代（4 组）

> **2026-12-11 按实测重算**（口径同 §0 与棘轮：`cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu`）：本族 **7 → 4 组**。`rand 0.8` / `rand_core 0.6` / `rand_chacha 0.3` 这一代已随 `rsa 0.10`（2026-12-06）与 `sqlx 0.9.1` 整代退出；全仓同期实测 16 组 / 13 个多版本名（§2 已同步）。

| crate | 版本 | 直接依赖者（`cargo tree -i <crate>@<ver> --depth 1`） |
|-------|------|-----------|
| `rand` | 0.9.5 | `opentelemetry_sdk 0.31.0`、● `synapse-common` / `-e2ee` / `-federation` / `-services` / `-storage` / `-web` / `synapse-rust`（`[workspace.dependencies]` 的 `rand = "0.9"`） |
| | 0.10.2 | `vodozemac 0.11.2`、`sqlx-postgres 0.9.1`、`quickcheck 1.1.0`（dev）、● `synapse-services`（`builtin-oidc` RSA keygen 经 `rand010` 别名） |
| `rand_core` | 0.9.5 | `rand 0.9.5`、`rand_chacha 0.9.0` |
| | 0.10.1 | `rand 0.10.2`、`chacha20 0.10.2`、`crypto-bigint 0.7.11`、`crypto-common 0.2.2`、`crypto-primes 0.7.2`、`curve25519-dalek 5.1.0`、`ed25519-dalek 3.0.0`、`getrandom 0.4.3`、`hpke 0.14.1`、`rsa 0.10.0`、`signature 3.0.0`、`x25519-dalek 3.0.0` |
| `rand_chacha` | 0.9.0 | `rand 0.9.5`（唯一版本，**已不构成分裂**） |
| `getrandom` | 0.2.17 | `ring 0.17.14` |
| | 0.3.4 | `rand_core 0.9.5`（唯一父节点） |
| | 0.4.3 | `rand 0.10.2`、`crypto-bigint 0.7.11`、`crypto-common 0.2.2`、`hpke 0.14.1`、`password-hash 0.6.1`、`phc 0.6.1`、`tempfile 3.27.0`（dev）、`uuid 1.24.0`、`vodozemac 0.11.2` |

**消除路径（2026-12-16 复盘复核，结论：4 组均不可本地消除）**：

- **0.9 分支**：`rand 0.9.5` 的父族只有两支 —— ● 本项目直连（`rand = "0.9"`）与 `opentelemetry_sdk 0.31.0`。直连侧**不能**单独升 0.10：本地 crate 索引实测 `opentelemetry_sdk` 直到最新 0.33.1 的 manifest 仍是 `rand ^0.9`，直连走了它仍会把 0.9 拉回，组数不变，只会引入无收益的跨大版本迁移（2026-11-30 已据此撤回该建议）。
- **关 `opentelemetry_sdk` 默认特性也不可行（新证据）**：`synapse-common/src/logging.rs:14` 与 `src/server/telemetry.rs:2` 用 `SdkTracerProvider`，`synapse-services/src/telemetry_service.rs:148` 用 `opentelemetry_otlp::SpanExporter`；`opentelemetry-otlp 0.31.1` 的 `trace` 特性强制 `opentelemetry_sdk/trace`，而 `opentelemetry_sdk 0.31.0` 的 `default = ["trace", "metrics", "logs", "internal-logs"]`、`trace = ["opentelemetry/trace", "rand", "percent-encoding"]` 打开 optional `rand ^0.9` —— 没有「保留 trace 但关掉 `rand`」的 feature 组合。
- **0.10 分支**：由 `vodozemac 0.11.2`（E2EE 核心）、`sqlx-postgres 0.9.1`、`quickcheck`（dev）与 ● `synapse-services`（`rand010` 别名，复用 vodozemac 已带入的 0.10，不新增版本）固定，不可移除。
- **连带项**：`rand_core 0.9.5` / `rand_chacha 0.9.0` / `getrandom 0.3.4` 只挂在 `rand 0.9` 之下（`getrandom 0.3.4` 唯一父节点是 `rand_core 0.9.5`；`tempfile 3.27.0` 已迁到 `getrandom 0.4.3`），随 0.9 分支一起等 `opentelemetry_sdk`。
- **`getrandom 0.2.17`**：与 `rand` 已无关系，只剩 `ring 0.17.14`（rustls TLS 栈）一个父节点；`ring 0.17.14` 已是当前最新且无 0.18，消除需等 `ring` 侧迁到 `getrandom 0.3+`，属上游事项。

**0.8 分支如何退出的（历史，2026-12-06 ~ 2026-12-11）**：

- `fake 2.10.0` 曾把 `rand 0.8` 拉进图，但全仓零引用（`fake::` / `use fake` / `Dummy` derive 全部无命中，只有本项目自有的 `FakeUserStore` 同名前缀），已作为未使用 dev-dependency 删除，连带 `deunicode` 消失（包总数 623 → 621）。
- `rsa 0.9 → 0.10` 让 `num-bigint-dig`（`rand 0.8` 的主要父节点）整包退出；`sqlx 0.8 → 0.9.1`（`rust-version` 同时抬到 1.94.0）把最后一个父节点 `sqlx-postgres 0.8.6` 切到 `rand 0.10.2`。
- 因此 `rand 0.8.7` / `rand_core 0.6.4` / `rand_chacha 0.3.1` 全部退出锁文件，`deny.toml` 中对应的两条 `skip` 也于 2026-12-11 删除（`unmatched-skip` 归零，见 §7）。

**检查频率**：每月

### 3.3 族 C — `hashbrown`（2 个版本，1 组；`hashlink` / `foldhash` 已收敛）

> **2026-12-11 最终态**：本族 **5 → 2 组**。当日把 `synapse-common` 的 `config` 从 `=0.15.22` 松到 `0.15`（落 0.15.27），`yaml-rust2 0.10.4 → 0.11.1`（`hashlink ^0.11`），与 `sqlx-core 0.9.1` 的 `hashlink 0.11` 收敛 ⇒ `hashlink 0.10.0`、`hashbrown 0.15.5`、`foldhash 0.1.5` 三个包整包退出。

| crate | 版本 | 直接依赖者（`cargo tree -i <crate>@<ver> --depth 1`） | 根本原因 |
|-------|------|-----------|----------|
| `hashbrown` | 0.14.5 | `dashmap 6.2.1` | `dashmap` 稳定版锁 `hashbrown ^0.14.5`；`7.0.0-rc2` 才是 `^0.15.2`，无正式版 |
| | 0.16.1 | `hashlink 0.11.1`（← `sqlx-core 0.9.1`、`yaml-rust2 0.11.1`）、`sqlx-core 0.9.1` | sqlx 与 config 两侧都收敛到 `hashlink 0.11` / `hashbrown 0.16` |
| | ~~0.17.1~~ | ~~`indexmap 2.14.0`、`lru 0.18.4`~~ | **已于 2026-12-16 消除**（§8.4 方案 2：`lru` 关默认特性 + `indexmap --precise 2.13.1`）；`--all-features` 下 `structured-asn1 0.30` 仍引 0.17.1（非默认特性口径） |

其余同族 crate 已单版本：`hashlink 0.11.1`（`sqlx-core 0.9.1`、`yaml-rust2 0.11.1`）、`foldhash 0.2.0`（`hashbrown 0.16 / 0.17`）。

**消除路径（2026-12-16 复盘并落地：剩余 2 组中 0.17.1 已消除，剩 0.14.5 硬锁 1 组）**：

- `hashbrown 0.14.5`：**硬锁**。只能等 `dashmap 7` 正式版；注册表实测 `7.0.0-rc0/rc1/rc2` 用 `hashbrown ^0.15.2`（且仍非 `0.16`，与 `sqlx` 侧无法汇合），无正式版，rc 不升。
- `hashbrown 0.17.1`：**已下压消除（2026-12-16 落地 §8.4 方案 2；0.17.1 退出默认树）**。`lru 0.18.4` 的 `hashbrown ^0.17.0` 是 optional 依赖、由 `default = ["hashbrown"]` 打开；`synapse-services` 已关掉 `lru` 默认特性（`synapse-services/Cargo.toml:48`），回落 `std::collections::HashMap`（`RandomState`），`LruCache` API 不变，且 `lru` 唯一消费者是 `synapse-services`（`src/sync_service/mod.rs:28`、`src/sync_service/mod.rs:97`）。`indexmap 2.13.1` 依赖 `hashbrown ^0.16.1`（与 `hashlink 0.11.1` / `sqlx-core 0.9.1` 对齐），`2.14.0` 才切 `^0.17`；全部直接依赖者均接受 2.13.1（`sqlx-core 0.9.1`、`toml_edit 0.25.13+spec-1.1.0`（`^2.13.0`）、`h2 0.4.16`、`tower 0.5.3`（dev）、`serde_norway 0.9.42`（dev））⇒ 已执行 `cargo update -p indexmap --precise 2.13.1`，实测落地。**耐久性风险**：`indexmap` 精确锁钉的是传递依赖，后续 `cargo update` 会再选 `2.14+` / `2.15` 并把 `hashbrown 0.17` 拉回（棘轮随之判红，需重钉或复核）；`--all-features` 下 `structured-asn1 0.30` 仍引 `hashbrown 0.17.1`（默认特性口径不计，见 §0 口径）。

**收敛过程（含一次回归）**：2026-11-30 把 `config` 精确锁到 `=0.15.22`，让当时的 `hashlink 0.8.4` 退出、与 `sqlx-core 0.8.6`（`hashlink 0.10`）收敛，族 C 4 → 3；2026-12-09 `sqlx 0.9.1` 把 sqlx 侧抬到 `hashlink 0.11`，而精确锁把 config 侧钉在 0.10 ⇒ **族 C 回归到 5 组**；2026-12-11 松开精确锁，两侧同落 0.11 ⇒ 5 → 2。教训：**跨包的"精确锁"只能对齐一次快照，上游一升级就可能反向成为分裂源** —— 锁的理由必须写明"对齐的是谁"，并随对方升级复核。

**验证（2026-12-11）**：① `docker/config/homeserver.yaml` 与 `rate_limit.yaml` 经 `config 0.15.22` 与 `0.15.27` 解析出的 JSON **逐字节一致**（A/B 双跑 `diff` 为空）；② `synapse-common` **1049 + 2** 项测试全绿；③ `cargo clippy -p synapse-common --all-targets --features test-utils --locked -- -D warnings` 通过；④ 棘轮 16 → **13**（baseline 已 `--update` 收紧）。

**检查频率**：每月

### 3.4 族 D / E — `deadpool`（`wiremock` ↔ `deadpool-redis`）与 `num-bigint`（16 → 新增）

> 这一节在 2026-10-24 重算时是**新的**：旧版的族 D 是 `socket2`，它已经收敛（见 §1）。当前树里 2+1 个组的根因与 `socket2` 无关，故按实际引入者重新归类。

| crate | 版本 | 直接依赖者 |
|-------|------|-----------|
| `deadpool` | 0.12.3 | `wiremock 0.6.5`（dev-dependency，mock HTTP 服务器） |
| | 0.13.1 | `deadpool-redis 0.23.1`（本项目 `redis` 连接池，dev） |
| `deadpool-runtime` | 0.1.4 | `deadpool 0.12.3` |
| | 0.3.1 | `deadpool 0.13.1` |
| `num-bigint` | 0.4.8 | `bigdecimal 0.4.10`、`num-rational 0.4.2`、`simple_asn1 0.6.4`、`sqlx-postgres 0.9.1` |
| | 0.5.1 | `redis 1.7.1` |

**消除路径（2026-12-16 复盘并落地）**：

- **`deadpool` / `deadpool-runtime`（2 组，硬锁）**：`wiremock 0.6.5`（dev，已是当前最新）非 optional 地依赖 `deadpool ^0.12.2`；`deadpool-redis 0.23.1` 用 `deadpool 0.13`。**降级否证**：退回 `deadpool-redis 0.22.1` 依赖 `redis ^0.32`，与 `redis 1.7` 冲突且会新引入 redis 主版本分裂，净收益为负，不可行。只影响 dev（`wiremock` 生产不消费），优先级 P3。
- **`num-bigint 0.5.1`（已于 2026-12-16 按 §8.4 方案 1 消除）**：根 `Cargo.toml:286` 的 `redis` 已改为 `redis = { version = "1.7", default-features = false, features = ["streams", "script"] }`。`redis 1.7.1` 的 `default = ["acl", "streams", "geospatial", "script", "num-bigint"]`，`num-bigint = ["dep:num-bigint"]` 是 optional `^0.5.1`；全仓只用到 `streams`（`synapse-common/src/task_queue.rs:250`）与 `script`（`synapse-cache/src/remote.rs:510`），无 `acl` / `geospatial` / `num_bigint` 用法；成员侧 `features = ["tokio-rustls-comp"]`（`Cargo.toml:77`、`synapse-services/Cargo.toml:43`）自带 `tokio-comp` / `tls-rustls`；`deadpool-redis 0.23.1` 本就 `default-features = false, features = ["aio"]`。效果：`num-bigint 0.5.1` 退出，只剩 0.4.8（−1 组；落地实测族 E 1 → **0**）。**检查频率**：每季度

### 3.5 族 G / H — `base64` / `syn`（族 F `nom` 已消除）

> 2026-11-30：`config 0.14 → =0.15.22` 后树中只剩 `nom 8.0.0`（`av1-grain`、`lettre`），
> `nom 7.1.3`（仅 `config 0.14` 使用）退出 ⇒ 族 F 整族消除，本表不再列出 `nom`。

| crate | 版本 | 主要引入者 |
|-------|------|-----------|
| `base64` | 0.22.1 | `sqlx-core`/`sqlx-postgres 0.9.1`、`reqwest 0.12.28`、`jsonwebtoken 9.3.1`、`tonic 0.14.6`、`pem 3.0.6`、`hyper-util 0.1.20`、`wiremock 0.6.5`、● 多数 workspace crate（`base64 = "0.22"`） |
| | 0.23.1 | `lettre 0.11.26`、`email-encoding 0.4.4`、`vodozemac 0.11.2` |
| `syn` | 2.0.119 | **26 个** proc-macro：`arg_enum_proc_macro`、`axum-macros`、`curve25519-dalek-derive`、`darling_core`、`darling_macro`、`equator-macro`、`futures-macro`、`matrix-pickle-derive 0.2.3`、`num-derive`、`openssl-macros`、`pest_generator`、`pin-project-internal`、`profiling-procmacros`、`prost-derive`、`quickcheck_macros`（dev）、`serial_test_derive`、`sqlx-macros`、`sqlx-macros-core`、`synstructure`、`tracing-attributes`、`validator_derive`、`yoke-derive`、`zerocopy-derive`、`zerofrom-derive`、`zeroize_derive`、`zerovec-derive` |
| | 3.0.3 | **8 个** proc-macro：`async-trait`（dev）、`displaydoc`、`educe`、`enum-ordinalize-derive`、`proc-macro-error3`、`serde_derive`、`thiserror-impl`、`tokio-macros` |

**`base64` 消除路径（2026-12-16 复核：硬锁）**：两侧当前最新版本的主版本仍然不同 —— 0.22 侧 `sqlx-postgres 0.9.1` / `reqwest 0.12.28` / `tonic 0.14.6` / `wiremock 0.6.5` 锁 `0.22`；0.23 侧 `lettre 0.11.26` / `email-encoding 0.4.4` / `vodozemac 0.11.2` 锁 `0.23`（`vodozemac` 最新 0.12.0 仍 `base64 ^0.23.1`）。降级 `lettre` 会丢失 2026-12-11 刚修的安全公告（`RUSTSEC-2026-0665` 等 5 条），不可行；本项目直连 `base64 0.22` 只是跟随 0.22 侧，升 0.23 不减少组数。**检查频率**：每季度
**`syn` 消除路径（2026-12-16 复核：硬锁）**：两侧均为当前最新且跨主版本（`syn` 2 → 3 无兼容层），属纯 proc-macro 生态换代，随各宏 crate 自然收敛，无本地动作。旧表把 `derive_arbitrary`、`mockall_derive`、`thiserror`（旧）列为 2 侧依赖者已过时，2026-12-16 实测 2 侧 26 个 / 3 侧 8 个。**检查频率**：每季度

### 3.6 族 I / J / K — `itertools` / `core-foundation` / `libwebp-sys2`

| crate | 版本 | 主要引入者 | 备注 |
|-------|------|-----------|------|
| `itertools` | 0.13.0 | `criterion 0.8.2`（dev）、`criterion-plot 0.8.2`（← `criterion`） | 仅 dev-dependency，不进生产二进制 |
| | 0.14.0 | `prost-derive 0.14.4`（约束 `>=0.10.1, <=0.14`）、`rav1e 0.8.1`（`^0.14`） | 两侧均为当前最新 |
| `core-foundation` | 0.9.4 | `system-configuration` | **仅 macOS** |
| | 0.10.1 | `security-framework` | |
| ~~`libwebp-sys2`~~ | ~~0.2.0~~ | ~~`webp-animation 0.10.0`（← ● `synapse-services`）~~ | **已于 2026-12-16 消除**（§8.4 方案 3：`webp-animation = "=0.9.0"`）；0.2.0 只是 `libwebp-sys2-01 0.1.10` 的转发壳（`src/lib.rs` re-export） |
| | 0.1.11 | （落地后唯一版本） | 落地后 `webp-animation 0.9.0` 直接依赖 `libwebp-sys2 ^0.1.9`（落 0.1.11），无分裂 |

**消除路径（2026-12-16 复盘并落地）**：

- **`itertools`（硬锁）**：`criterion 0.8.2` 与 `criterion-plot 0.8.2`（dev，均为当前最新）要求 `itertools ^0.13`；`prost-derive 0.14.4` 约束 `itertools = ">=0.10.1, <=0.14"`（解到 0.14）、`rav1e 0.8.1` 要求 `^0.14`。两侧的依赖版本都已是当前最新且边界不重叠（`^0.13` ↔ `^0.14`），把 `prost-derive` 升到 0.14.6 也不消除；只能等 `criterion 0.9` 切 `itertools ^0.14`，或 `rav1e` 降回 0.13（不可取）。
- **`core-foundation`（仅 macOS，口径为 0 组）**：待 `security-framework` 与 `system-configuration` 统一，棘轮固定 Linux target 后不计。
- **`libwebp-sys2`（已于 2026-12-16 按 §8.4 方案 3 消除）**：`synapse-services/Cargo.toml:103` 的 `webp-animation` 已改为 `"=0.9.0"` 并执行 `cargo update -p webp-animation --precise 0.9.0`。`webp-animation 0.9.0` 依赖 `libwebp-sys2 ^0.1.9`（落 0.1.11），0.10.0 才切 `^0.2`；项目只在 `synapse-services/src/media_service/thumbnail.rs` 的 `generate_animated_thumbnail` 使用，`encoder.rs` 在 0.9.0 与 0.10.0 之间 diff 为空，`Encoder::new((w, h))` / `add_frame(&[u8], ts)` / `finalize(ts)` 完全一致。差异只在 `encoder_config.rs` 的 `WebPConfigInit` 返回值检查、`webp_data.rs` 的 null 保护与 decoder 测试的 `image 0.24 → 0.25`（未启用 `image` feature，不引入 `image 0.24`）。效果：`libwebp-sys2 0.2.0` 退出，只剩 0.1.11（−1 组；落地实测族 K 1 → **0**）。**残留风险**：放弃上述两处健壮性修补（非安全公告）。**检查频率**：每季度

### 3.7 全量取证（2026-12-12 首版；2026-12-16 复盘订正并落地）

> 复现命令（逐组跑，输出已按 `--depth 1` 取直接依赖者）：
> `cargo tree -i <crate>@<version> --depth 1 --workspace --locked --target x86_64-unknown-linux-gnu`
> 全仓口径：`cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu`
> → 落地前 **84 个列 0 根行 → 37 个 crate 名 / 11 个多版本名 / 13 个分裂组**（**24 个版本实例** = 13 组 + 11 个
> 多版本名；旧表写「21 条 / 21 个版本实例」少算了 3 条，2026-12-16 逐组补跑订正）；
> 棘轮落地前 `check_duplicate_deps_ratchet.py` = `OK`（13）。
> **2026-12-16 落地 §8.4 后**：**77 个列 0 根行 → 35 个 crate 名 / 9 个多版本名 / 10 个分裂组**
> （**21 个版本实例**），棘轮 `OK`（baseline **10**）。

| crate@version | 直接依赖者（实测，● = 本项目直连） | 是否可由本地收窄 |
|---------------|-------------------------------------|------------------|
| `base64@0.22.1` | `sqlx-core`/`sqlx-postgres 0.9.1`、`reqwest 0.12.28`、`jsonwebtoken 9.3.1`、`tonic 0.14.6`、`pem 3.0.6`、`hyper-util 0.1.20`、`wiremock 0.6.5`、● `synapse-*` | ❌ 本地升 0.23 后 0.22 仍由 sqlx/reqwest/tonic 固定 |
| `base64@0.23.1` | `lettre 0.11.26`、`email-encoding 0.4.4`、`vodozemac 0.11.2` | ❌ 三者均为上游最新（`vodozemac` 0.12.0 仍 `base64 ^0.23.1`）；降 `lettre` 丢安全修复 |
| `deadpool@0.12.3` | `wiremock 0.6.5`（dev） | ❌ `wiremock` 最新稳定版仍是 0.6.5 |
| `deadpool@0.13.1` | `deadpool-redis 0.23.1`（dev） | ❌ 上游；降 `deadpool-redis` 到 0.22.1 需 `redis ^0.32`，冲突且净收益负 |
| `deadpool-runtime@0.1.4` / `@0.3.1` | 分别由 `deadpool 0.12.3` / `0.13.1` 固定 | ❌ 随 `deadpool` |
| `getrandom@0.2.17` | `ring 0.17.14`（rustls TLS 栈） | ❌ `ring 0.17.14` 为当前最新、无 0.18；需 `ring` 迁到 0.3+ |
| `getrandom@0.3.4` | `rand_core 0.9.5`（唯一父节点） | ❌ 随 `rand 0.9`（`tempfile` 已迁 0.4.3，旧表误挂） |
| `getrandom@0.4.3` | `rand 0.10.2`、`crypto-bigint 0.7.11`、`crypto-common 0.2.2`、`hpke 0.14.1`、`password-hash 0.6.1`、`phc 0.6.1`、`tempfile 3.27.0`（dev）、`uuid 1.24.0`、`vodozemac 0.11.2` | ❌ 新一代侧，无旧版本可退 |
| `hashbrown@0.14.5` | `dashmap 6.2.1`（● `synapse-e2ee` / `synapse-services` 直连 `dashmap = "6.2"`） | ❌ 注册表实测 `dashmap` 仅 `7.0.0-rc0/rc1/rc2` 才用 `hashbrown ^0.15.2`，无正式版 |
| `hashbrown@0.16.1` | `hashlink 0.11.1`（← `sqlx-core 0.9.1`、`yaml-rust2 0.11.1`）、`sqlx-core 0.9.1` | ❌ 上游 |
| `hashbrown@0.17.1` | `indexmap 2.14.0`、`lru 0.18.4`（● 直连 `lru = "0.18.2"`，已是最新 0.18.4） | ✅ **已于 2026-12-16 消除（§8.4 方案 2）**：`lru` 关默认特性 + `indexmap --precise 2.13.1` |
| `itertools@0.13.0` | `criterion 0.8.2`（dev，最新稳定版）、`criterion-plot 0.8.2`（← `criterion`，旧表漏记） | ❌ dev-only；两侧均最新且与 0.14 不重叠 |
| `itertools@0.14.0` | `prost-derive 0.14.4`（约束 `>=0.10.1, <=0.14`）、`rav1e 0.8.1`（`^0.14`） | ❌ 上游；`prost-derive` 升 0.14.6 也不消除 |
| `libwebp-sys2@0.1.11` | `libwebp-sys2 0.2.0`（上游自引用边） | ✅ **已于 2026-12-16 消除（§8.4 方案 3）**：`webp-animation = "=0.9.0"` 后只剩 0.1.11 |
| `libwebp-sys2@0.2.0` | `webp-animation 0.10.0`（● `synapse-services`，当前 0.10.0） | ✅ **已于 2026-12-16 消除（§8.4 方案 3）**：0.2.0 只是 `libwebp-sys2-01 0.1.10` 转发壳 |
| `num-bigint@0.4.8` | `bigdecimal 0.4.10`、`num-rational 0.4.2`、`simple_asn1 0.6.4`、`sqlx-postgres 0.9.1` | ❌ 上游 |
| `num-bigint@0.5.1` | `redis 1.7.1`（● 直连 `redis = "1.7"`） | ✅ **已于 2026-12-16 消除（§8.4 方案 1）**：`redis` 关默认特性，保留 `streams` / `script` |
| `rand@0.9.5` | `opentelemetry_sdk 0.31.0`、● `synapse-*`（`[workspace.dependencies] rand = "0.9"`） | ❌ 本地升 0.10 不消除：`opentelemetry_sdk` 直到 **0.33.1** 仍是 `rand ^0.9`（索引实测），且 `trace` 特性强制打开它 |
| `rand@0.10.2` | `vodozemac 0.11.2`、`sqlx-postgres 0.9.1`、`quickcheck 1.1.0`（dev）、● `synapse-services`（`rand010` 别名） | ❌ 上游 |
| `rand_core@0.9.5` | `rand 0.9.5`、`rand_chacha 0.9.0` | ❌ 随 `rand 0.9` |
| `rand_core@0.10.1` | `rand 0.10.2`、`chacha20 0.10.2`、`crypto-bigint 0.7.11`、`crypto-common 0.2.2`、`crypto-primes 0.7.2`、`curve25519-dalek 5.1.0`、`ed25519-dalek 3.0.0`、`getrandom 0.4.3`、`hpke 0.14.1`、`rsa 0.10.0`、`signature 3.0.0`、`x25519-dalek 3.0.0` | ❌ 新一代侧 |
| `syn@2.0.119` | **26 个** proc-macro（`axum-macros`、`sqlx-macros`、`sqlx-macros-core`、`tracing-attributes`、`zerocopy-derive`、`matrix-pickle-derive 0.2.3` 等；完整清单见 §3.5） | ❌ proc-macro 生态换代 |
| `syn@3.0.3` | **8 个** proc-macro（`async-trait`（dev）、`displaydoc`、`educe`、`enum-ordinalize-derive`、`proc-macro-error3`、`serde_derive`、`thiserror-impl`、`tokio-macros`） | ❌ 同上 |

**结论（2026-12-16 复盘订正并落地）**：13 组的 24 个版本实例中，**3 组已按 §8.4 在本地下压**
（`num-bigint 0.5.1`、`hashbrown 0.17.1` 组、`libwebp-sys2 0.2.0`，13 → **10 组**，21 个版本实例）；
其余 **10 组**受上游/生态硬锁。旧结论「13 组 21 个版本实例无一存在可收窄形态」已被本轮实测推翻：真正被否定的只有
「统一直连 `rand` 到 0.10」「`dashmap` 升 7」两条，漏掉的三条本地路径恰好藏在**默认特性带入的可选依赖**
（`redis` 默认开 `num-bigint`、`lru` 默认开 `hashbrown 0.17`）与**可回退的次版本 API 兼容边界**
（`webp-animation 0.10 → 0.9`）里。因此本项验收口径仍为棘轮：`check_duplicate_deps_ratchet.py` 的
baseline=**10**（已 `--update` 收紧），只在组数上涨时要求定位新增来源。
**检查频率**：每季度（随 `cargo update` 批次顺带复跑）

---

## 4. 整体影响评估

| 指标 | 值 |
|------|-----|
| 版本分裂组数 | **10 组**（2026-12-16 按 §8.4 落地后实测；落地前 13 组，更早 16 / 25 / 31；§2 逐族：B 4 / C 1 / D 2 / G 1 / H 1 / I 1，A·E·F·J·K 为 0） |
| 可本地 `[patch]` 解决 | 0 组（全部跨主版本） |
| 需上游升级 | **10 组**（当前剩余；族 A 已整族收敛、族 C 已从 5 收到 1、族 E/K 已整族消除，见 §3.1 / §3.3 / §3.4 / §3.6 / §8.5） |
| 最高杠杆本地动作 | **3 条已落地**（§8.4，2026-12-16 按 1 → 3 → 2 实施）：① 关 `redis` 默认特性（消 `num-bigint 0.5.1`）；② `webp-animation = "=0.9.0"`（消 `libwebp-sys2 0.2.0`）；③ 关 `lru` 默认特性 + 钉 `indexmap 2.13.1`（消 `hashbrown 0.17.1`） |
| 不可突破下限 | **10 组**（§8.5：`rand` 族 4、`base64` 1、`deadpool` 2、`itertools` 1、`syn` 1、`hashbrown` 残组 1） |
| 主要阻塞上游 | `vodozemac 0.11`（`rand 0.10` / `base64 0.23`）、`opentelemetry_sdk`（`rand ^0.9`，直到 0.33.1）、`ring 0.17`（`getrandom 0.2`）、`dashmap 6`（`hashbrown 0.14`）、`wiremock`（`deadpool 0.12`）、`syn` 2/3 生态、`criterion` / `prost-derive` / `rav1e`（`itertools` 0.13↔0.14）、macOS `core-foundation` |
| 编译体积影响 | 较小（Cargo 已做去重/LTO，重复主要体现为编译时间与 target 目录体积） |
| 运行时影响 | 无（链接期已去重，各版本独立符号） |

## 5. 同版本多来源出现（非 SemVer 分裂，不跟踪）

以下 26 个 crate 被 `cargo tree -d` 以**同一版本**多次列出（同版本、不同依赖路径/特性集来源），不属于版本分裂，不构成本跟踪表的治理对象：

`block-buffer`、`byteorder`、`chacha20`、`chrono`、`crossbeam-utils`、`crypto-common`、`digest`、`fastrand`、`form_urlencoded`、`futures-channel`、`futures-sink`、`futures-util`、`hmac`、`hybrid-array`、`idna`、`log`、`num-traits`、`serde_core`、`sha2`、`slab`、`smallvec`、`sqlx-postgres`、`thiserror`、`tokio`、`tracing-core`、`uuid`

> 2026-10-24 复核：旧表的 16 个里 `typenum` 曾收敛为单一来源（见 §1）。
> **2026-12-06 复核**：`rsa 0.9 → 0.10` 引入 `crypto-bigint 0.7`（其传递依赖 `typenum 0.2` 与其它 RustCrypto crate 同版本），`typenum` 重新以同版本多来源出现，列表回到 16 个。
> **2026-12-16 复核**：按 §0 口径从当前树实测，同版本多来源为 **26 个 crate 名**（落地后 77 个列 0 根行 = 35 个 crate 名 = 9 个多版本名 + 26 个单版本名；落地前为 84 / 37 / 11 + 26）；较 16 个清单移除已不再重复的 `bitflags` / `subtle` / `typenum`，新增 `block-buffer` / `chacha20` / `crossbeam-utils` / `crypto-common` / `digest` / `form_urlencoded` / `hmac` / `hybrid-array` / `idna` / `serde_core` / `sha2` / `thiserror` / `tracing-core`（`sqlx 0.9` 与 RustCrypto 新一代、feature 分叉所致）。

## 6. 定期检查命令

```bash
# 每周：检查可升级依赖
cargo update --dry-run

# 每月：检查重复依赖变化（权威口径见本文件 §0）
cargo tree -d --workspace
# CI 已把组数冻结为棘轮；本地可用同一条命令核对是否与 baseline 一致
python3 scripts/ci/check_duplicate_deps_ratchet.py

# 每季度：检查过时依赖 / 安全审计
cargo install cargo-outdated && cargo outdated -R
cargo audit
```

## 7. 变更记录

| 日期 | 变更 |
|------|------|
| 2026-06-13 | 初始创建。消除 `base64` 0.21.7 重复（禁用 `config/ron`）。记录 9 组深层重复。 |
| 2026-10-04 | **全量重写为实测口径**：以 `cargo tree -d --workspace` 重新基线，收敛为 **38 组版本分裂**（按 10 个根因族归类，附直接依赖者）；订正旧版严重过时的版本号（`vodozemac` 0.9→0.11、`redis` 0.27→0.29 等）；标记族 A/B 为最高杠杆本地动作；记录 `base64` 分裂回归；新增 §5 同版本多来源说明；确立本文件为唯一权威口径。 |
| 2026-10-14 | **安全升级 `rustls` 0.23.45 → 0.23.46**（`cargo update -p rustls --precise`），消除**当日发布**的 4 条漏洞：`RUSTSEC-2026-0346`（`Debug` 实现泄漏 TLS 会话秘密）、`RUSTSEC-2026-0347`（ECH 被拒后仍向外部服务器发送已缓冲应用数据）、`RUSTSEC-2026-0348`（Brotli 证书解压可在认证前分配至 1 GiB）、`RUSTSEC-2026-0349`（未认证 ServerHello 可把后续连接降级到经典密钥交换）。四条修复区间同为 `>= 0.23.46`。rustls 是**传递依赖**（`lettre`（SMTP）、`redis` TLS），清单里没有可钉的位置，防降级由 CI 的 supply-chain gate 每次重跑覆盖。 |
| 2026-10-14 | **消除 `RUSTSEC-2024-0449`**（`unsafe-libyaml` 未维护，经 `serde_yaml 0.9` 传入）：把 `serde_yaml 0.9` 迁到维护中的同源代码 fork **`serde_norway 0.9.42`**（底层 `unsafe-libyaml-norway 0.2.15`）。调用面 49 处 / 14 个 `.rs`（`from_str` 32、`to_string` 13、`Value` 2、`Error` 1），全仓无 `use serde_yaml` 别名 ⇒ 纯文本替换。`Cargo.lock` 恰 20 增 / 20 删（只换那两个 package 块）。**未在 `deny.toml` / `.cargo/audit.toml` 新增任何 ignore** —— 是消除而非遮蔽。结果：`cargo deny check advisories` = `advisories ok`、`cargo audit` EXIT=0（1314 条 advisory，零命中）⇒ **供应链门禁首次转绿**。 |
| 2026-10-14 | **安全升级 `ammonia` 4.1.4 → 4.2.3**，消除 `RUSTSEC-2021-0157`（CSS `url("")` 转义注入）与 `RUSTSEC-2021-0158`（SVG `animateMotion`/`animateTransform`/`animateColor` XSS）。`"4.1"` 是 caret 语义 ⇒ 连带升级 `cssparser` 0.37→0.38、`html5ever` 0.39→0.40.1、`markup5ever` 0.39→0.40、`phf`×4 0.13.1→0.14、`string_cache` 0.9→0.11、`string_cache_codegen`、`web_atoms`，**共 11 个包**；依赖图核查确认它们**只属 ammonia → html5ever → markup5ever → web_atoms 这一条链**，workspace 内无其他消费者 ⇒ 影响面收敛在净化器。清单下限显式抬到 `"4.2.3"`，防止 `-Z minimal-versions` 或一次 lock 重建把依赖降回脆弱版本。行为由新增 golden（`tests/unit/sanitizer_golden_tests.rs`，45 例，含两条 advisory 的 PoC 形状）锁定为**升级前后逐字节一致**。**遗留 1 条**：`cargo deny` 当时仍报 `RUSTSEC-2024-0449`（`unsafe-libyaml` 未维护，经 `serde_yaml 0.9` 传入；无已知漏洞，消除需迁出 serde_yaml）—— **2026-10-14 已消除**，见本表同日的 `RUSTSEC-2024-0449` 行。 |
| 2026-10-24 | **重算版本分裂组数：38 → 32 组**（crate 名 54 → 47、同版本多来源 16 → 15；口径 `cargo tree -d --workspace --locked` 按 crate 名聚合）。组数下降 6 的来源未逐族归因 —— §2 的逐族表仍是旧快照，见 §0 的说明。同时把「必须带 `--workspace`」写进复现命令：不加时实测 80 名 / 31 组，是不可比的口径（审计 NEW-03）。 |
| 2026-10-24（W8 / NEW-03） | **§2 逐族表按 32 组重算，并把「哪 6 组消失了」回答掉**：`aead` / `aes` / `chacha20` / `chacha20poly1305` / `cipher` / `inout` / `poly1305` / `universal-hash` 8 组已收敛（本项目直连侧升到新一代），`socket2` / `typenum` 也收敛 ⇒ §1 逐条登记；新增 `deadpool` / `deadpool-runtime` / `num-bigint` 三组归入新的族 D/E（§3.4）。族数 10 → 11、族 A 24 → **16**、`需上游升级` 32 → **31**（`ed25519-dalek 2→3` 是唯一还能本地收窄的链）。§3.1 的 14 行逐组引入者全部按 `cargo tree -i <crate>@<ver> --depth 1 --workspace --locked` 重跑，订正了旧表里「本项目直连旧一代 RustCrypto」的整体判断（`sha2` / `hkdf` / `hmac` 直连侧现在都在**新**一代）。**统计口径**：树形输出的列 0 行按 crate 名连续聚合（`101` 个列 0 行 → `47` 名 → `32` 分裂组 + `15` 同版本多来源），脚本与命令写在 §0。 |
| 2026-11-30 | **消除 `RUSTSEC-2026-0620`（`curve25519-dalek` AVX-512 后端越界，仅 x86_64 + AVX-512）**：把 5 个 workspace crate 直连的 `ed25519-dalek` 从 `2.0` 升到 `3.0`，并用 `cargo update -p curve25519-dalek@5.0.0 --precise 5.1.0` 把传递侧提到修补版。升级后 `curve25519-dalek` 仅剩 5.1.0、`ed25519-dalek` / `ed25519` 各剩 3.0.0 ⇒ 连带消除 **3 组**版本分裂（族 A 16 → **13**，见 §1）。API 零源码改动（`ed25519-dalek` 2.2 / 3.0 的 `pub fn` 清单 diff 为空）。验证：`cargo check --workspace --all-targets --all-features` 通过；`E2EE_INTEROP=1 cargo nextest run -p synapse-common -p synapse-e2ee -p synapse-federation --all-features` = **1723 passed**；`cargo deny --offline check advisories` = `advisories ok`。版本分裂组数 36 → **33**（同口径，升级前 `HEAD 904d1512` 已漂移到 36 组）。 |
| 2026-11-30 | **族 B（`rand` 三代）复核：7 组全部上游锁定，本地 0 组可消除**。实测本地 crate 索引：`opentelemetry_sdk` 直到最新 **0.33.1** 的 manifest 仍是 `rand ^0.9`，因此旧版「把直连 `rand` 统一到 0.10」**不能消除 0.9**（直连侧走了，opentelemetry_sdk 仍把它拉回），组数不变，属无收益迁移 ⇒ 撤回该建议。0.8 分支仍卡 `sqlx 0.9`（MSRV 1.94）与 `rsa 0.10`（rc）；0.10 分支由 `vodozemac 0.11` 固定。连带 `rand_core 0.9.5` / `rand_chacha 0.9.0` / `getrandom 0.3.4` 均随 0.9 分支一起等 opentelemetry_sdk。§3.2 与 §4「最高杠杆本地动作」已同步改写。 |
| 2026-12-03 | **BE-21 收口：把「版本分裂组数」冻结成 CI 棘轮，防新增而不是强行迁移**。实测 `cargo tree -d --workspace --locked` = 42 个 crate 名 / 27 个多版本名 / **31 个分裂组** / 15 个同版本多来源，与 2026-11-30 完全一致（剩余 31 组全部被上游硬锁：`sqlx 0.8`、`rsa 0.9`、`vodozemac 0.11`、`opentelemetry_sdk`）。新增 `scripts/ci/check_duplicate_deps_ratchet.py` + baseline `scripts/ci/duplicate_deps_baseline`（31），接入 `ci.yml` 的 Security Audit job：`current > baseline` 判红（新增分裂），`current < baseline` 也判红（要求 `--update` 收紧）。红绿双向验证：baseline 临时改 30 → EXIT=1 并打印逐组清单；`--update` 回 31 → EXIT=0。 |
| 2026-11-30 | **族 C 治理：`config 0.14 → =0.15.22`，消除 `hashlink`、`nom` 共 2 组分裂，`ahash 0.8.12` 整包退出**。`synapse-common` 直连的 `config` 精确锁到 `=0.15.22`（`0.15.23+` 会把 `yaml-rust2` 升到 0.11 → `hashlink 0.11` → 新增 `hashbrown 0.16`，反而多一组）。`yaml-rust2 0.8.1 → 0.10.4` 使 `hashlink ^0.10` 与 `sqlx-core` 收敛；`config 0.15` 改用 `winnow`，`nom 7.1.3` 退出（树中只剩 `nom 8`）；`ahash` 随 `hashlink 0.8.4` 打开的 `hashbrown 0.14` 默认哈希实现一并消失。`Cargo.lock` **4 个包删除、0 个新增**。验证：`cargo check --workspace --all-targets --all-features` 通过；`synapse-common` **1027** 项测试全绿；`docker/config/homeserver.yaml` 经 `config` 0.14.1 与 0.15.22 解析的 JSON **逐字节一致**；`cargo deny --offline check advisories` = `advisories ok`。版本分裂组数 33 → **31**（族 C 4 → 3、族数 11 → 10）。 |
| 2026-12-05（INF-07） | **`sha2` 0.10↔0.11 分裂复核，结论：本地不可安全消除，不改 `Cargo.lock`**。`cargo tree -i sha2@0.10.9`：**全部**来自 `sqlx-core` / `sqlx-postgres` / `sqlx-macros-core 0.8.6`（另经 `rsa 0.9.10`），均为传递依赖、本项目无法钉版本；`sha2 0.11.0` 侧是本项目直连（`Cargo.toml` `sha2 = "0.11"`）+ `ed25519-dalek 3` / `vodozemac 0.11` / `hpke 0.14` / `p256 0.14`。**直接依赖已在 0.11，无"本项目踩旧代"可收窄项**；消除 0.10 只能等 `sqlx`/`rsa` 上游切到 digest 0.11（`sqlx 0.9` 受 MSRV 1.94 > 1.93 阻塞，`rsa 0.10` 仍为 rc）。建议：随 `sqlx` 大版本升级一并处理，勿单独强行 `[patch]`（`sha2` 0.10→0.11 API 有 `digest` 代际差异，且会波及 `rsa`/`sqlx` 的 `Oid`/`Digest` 实现）。 |
| 2026-12-05（WEB-09） | **新增 `xml-sec 0.7`（SAML XML-DSig 验签，纯 Rust）并未改变棘轮组数（仍 31）**。`xml-sec` 经 `RustCryptoProvider` 引入 `rsa 0.10.0` / `pkcs1 0.8.0`，与已有的 `rsa 0.9.10` / `pkcs1 0.7.5` 在 `Cargo.lock` 中并存；但后两者只由 `synapse-services` 的 **dev-dependency** 边引入，而棘轮口径 `cargo tree -d --workspace --locked`（默认不含 dev 边）看不到它们 ⇒ 不计组。`check_duplicate_deps_ratchet.py` 实测 **91 个列 0 行 / 42 个 crate 名 / 31 组**，与 baseline 一致，**无需 `--update`**。若未来把 `rsa 0.9` 提为普通依赖或改用 `--all-targets` 口径，才会多出这两组，届时再按棘轮流程登记。 |
| 2026-12-06（BE-21 落地） | **`rsa 0.9 → 0.10` + `x509-cert 0.2 → 0.3` + `criterion 0.5 → 0.8`，版本分裂组数 31 → 25（净消除 7 组）**。① `rsa 0.10`（MSRV 1.87）切到 `digest 0.11` / `sha2 0.11` / `hmac 0.13` / `signature 3` / `const-oid 0.10` / `crypto-bigint 0.7`，`x509-cert 0.3` 对齐 `der 0.8` / `spki 0.8` / `const-oid 0.10`，两者合起来让旧一代 `const-oid 0.9` / `der 0.7` / `pem-rfc7468 0.7` / `pkcs1 0.7` / `pkcs8 0.10` / `signature 2` / `spki 0.7` **整批退出**（族 A 13 → 7）；② `builtin-oidc` 的 RSA keygen 改用 `rand010`（`package = "rand"`、`version = "0.10"`，复用 `vodozemac 0.11` 已带入的 `rand 0.10`，不新增版本分裂）；③ 源码迁移 `RsaPrivateKey/RsaPublicKey → PrivateKey/PublicKey`、JWK 的 n/e 改用 `to_be_bytes_trimmed_vartime()`（避免前导零导致 OIDC 验签 `InvalidSignature`）；④ `x509-cert 0.3` 把 `CertificateInner::tbs_certificate` 与 `TbsCertificate::subject_public_key_info` 由公有字段改为方法，`saml_signature.rs` 两处改为 `certificate.tbs_certificate().subject_public_key_info()`；⑤ `criterion 0.8` 弃用 `criterion::black_box`（`-D warnings` 下直接报错），4 个 bench 改用 `std::hint::black_box`。验证：`cargo check -p synapse-services --features builtin-oidc --locked` 绿；`cargo test -p synapse-services --features builtin-oidc oidc` **36 passed**；`cargo test -p synapse-services --all-features saml` **51 passed**；`cargo clippy --workspace --all-targets --features test-utils --all-features --locked -- -D warnings` 绿。`check_duplicate_deps_ratchet.py` 实测 **25 组**，baseline 已收紧为 25。`criterion 0.5 → 0.8` 同步把 dev 侧 `itertools 0.10` 升到 0.13（仍与 `prost-derive`/`rav1e` 的 0.14 分裂，组数不变）。 |
| 2026-12-11 | **依赖安全批次：4 项同 minor 补丁升级，消除 6 条 RUSTSEC + 2 个 yank，版本分裂组数不变（16 组，与 baseline 一致）**。① `serde_json → 1.0.157`（`de13a253b`，同步删除 `deny.toml` 中已失效的 ignore）；② `libsqlite3-sys 0.30.1 → 0.40.0`（`bc46978db`）：RUSTSEC-2026-0459（bundled SQLite CVE-2026-119375，修复起点 0.39.0，`sqlx-sqlite` 约束为 `>=0.30.1,<0.41.0`），`.cargo/audit.toml` 只留历史说明不留 ignore；③ `lettre 0.11.24 → 0.11.26` + `p521 0.14.0 → 0.14.1`（`03a484a2c`，连带 `email-encoding 0.4.4`）：RUSTSEC-2026-0665/0666/0667/0668/0669（lettre）与 RUSTSEC-2026-0662（p521，0.14.0 同时被 yank）；④ `ecdsa 0.17.0 → 0.17.1`（`905cd2a12`）消除 yank 告警（0.17.0 已 yank）。均为锁文件级升级，`Cargo.toml` 清单未改动、无新增版本分裂。验证：`scripts/ci/supply_chain_gate.sh` = OK（`cargo deny` `advisories ok` 0 errors；`cargo audit` 604 deps / 1641 advisories / **0 vulnerabilities / 0 warnings**）；`check_duplicate_deps_ratchet.py` 实测 16 组与 baseline 一致。**同日清理 `deny.toml` 两条死 skip**（`rand 0.8` / `rand_core 0.6`，随 `rsa 0.10` + `sqlx 0.9.1` 已整代退出锁文件）⇒ `unmatched-skip` 告警归零；§3.1 的 `ecdsa` 版本行同步订正为 0.17.1。 |
| 2026-12-11（BE-21 族 C 收敛） | **`config =0.15.22` 松锁到 `0.15`（落 0.15.27），版本分裂 16 → 13 组（族 C 5 → 2）**。`synapse-common/Cargo.toml` 的 `config` 由精确锁改为 `0.15`，`yaml-rust2 0.10.4 → 0.11.1`（`hashlink ^0.11`），与 `sqlx-core 0.9.1` 的 `hashlink 0.11` 收敛 ⇒ `hashlink 0.10.0` / `hashbrown 0.15.5` / `foldhash 0.1.5` 三包整包退出；`hashbrown` 只剩 0.14（`dashmap 6.2`）/ 0.16（sqlx + config）/ 0.17（`indexmap`、`lru`）。该精确锁在 `sqlx 0.9.1` 落地后已反向成为分裂源（完整回归-收敛过程见 §3.3）。同步删除 `deny.toml` 中 `hashbrown 0.15` 的死 skip。验证：① `docker/config/homeserver.yaml` + `rate_limit.yaml` 经 `config 0.15.22` 与 `0.15.27` 解析的 JSON **逐字节一致**；② `synapse-common` 1049 + 2 项测试全绿；③ `cargo clippy -p synapse-common --all-targets --features test-utils --locked -- -D warnings` 通过；④ 棘轮 `--update` 收紧为 **13**。 |
| 2026-12-12（DEP-01 / DEP-03 收窄） | **13 组逐组取证：全部受上游锁定，本地 0 组可消除 ⇒ 本项从"待优化"降级为棘轮守护**。按审计 `2026-12-04-synapse-rust-full-audit.md` 的 DEP-01/DEP-03 要求，对 13 组 21 个版本实例各跑 `cargo tree -i <crate>@<ver> --depth 1 --workspace --locked --target x86_64-unknown-linux-gnu`，明细表新增为 **§3.7**；同口径全仓 `cargo tree -d` = 37 个 crate 名 / 11 个多版本名 / **13 个分裂组**，`check_duplicate_deps_ratchet.py` = `OK`（与 baseline 13 一致，无需 `--update`）。两条否证式硬证据：① `dashmap` 注册表实测只有 `7.0.0-rc0/rc1/rc2` 才切 `hashbrown ^0.15.2`，无正式版 ⇒ `hashbrown 0.14.5` 保留；② `opentelemetry_sdk` 0.29–**0.33.1** 的 manifest 恒为 `rand ^0.9` ⇒ 把直连 `rand` 升到 0.10 不会减少组数。同轮订正 §3.4 / §3.5 / §3.6 里残留的旧版本号（`sqlx-postgres 0.8.6` → `0.9.1`、`vodozemac 0.11.0` → `0.11.2`、`redis 1.x` → `1.7.1`、`libwebp-sys2` 改为实测的上游自引用链 `webp-animation 0.10.0 → libwebp-sys2 0.2.0 → 0.1.11`）。**同轮复核审计 §10.3 的三条门禁缺口，均已落地**：① 联邦入站失败契约测试 = `synapse-web/src/routes/federation/transaction_tests.rs`（`pdu_persist_failure_returns_whole_transaction_error` / `persist_failure_is_returned_before_dedup_write` / `dedup_write_follows_the_pdu_loop`）；② restricted join 授权字段断言 = `synapse-services/src/room/membership/actions_restricted_tests.rs`；③ 查询计划回归门禁 = `scripts/quality/explain_check.sh`（六条关键查询的索引断言）+ `scripts/ci/pagination_perf_gate.sh` + `tests/unit/pagination_db_gate_tests.rs`。**未改动 `Cargo.lock` / `Cargo.toml`**（无本地可收窄项，改版本只会引入无收益迁移）。 |
| 2026-12-16（DEP-01 / DEP-03 系统性复盘） | **推翻「13 组全部上游硬锁」旧结论：确认 3 条本地下压路径，13 → 10 组（零 Rust 源码改动，已在隔离 `worktree` 实测）**。同口径复核仍为 84 个列 0 根行 / 37 名 / 11 个多版本名 / 13 组（**24 个版本实例**，旧文「21 个」为记账误差已订正），`check_duplicate_deps_ratchet.py` = `OK`（baseline 13 未动）。逐族重验上游 `manifest`、默认特性开关与降级边界，并**否证** 3 条无效路径（直连 `rand` 升 0.10、`deadpool-redis` 退回 0.22.1、`lettre` 降级丢 5 条 `RUSTSEC`）。**3 条可下压方案见 §8.4**：① 根 `Cargo.toml` 的 `redis` 关默认特性（消 `num-bigint 0.5.1`）；② `lru` 关默认特性 + `indexmap --precise 2.13.1`（消 `hashbrown 0.17.1`）；③ `webp-animation = "=0.9.0"`（消 `libwebp-sys2 0.2.0`）。隔离 `worktree` 实测 `cargo tree -d` = 77 根行 / 35 名 / 9 个多版本名 / **10 组**，`cargo check --workspace --all-targets --all-features --locked` 通过（2m17s，仅 1 条既有 `dead_code` 告警），`Cargo.lock` 51 行差异（11 增 / 40 删）。**本轮只复盘与订正文档，未改主工作区 `Cargo.toml` / `Cargo.lock` / baseline**；订正 §3.2（`getrandom` 来源）、§3.5（`syn` 26 + 8 完整名单）、§3.6（`criterion-plot`）、§3.7（24 实例逐行重写）、§5（同版本多来源 26 个）。 |
| 2026-12-16（方案 1 → 3 → 2 落地） | **按推荐顺序落地三条下压方案：版本分裂 13 → 10 组，baseline `--update` 收紧至 10（零 Rust 源码改动）**。① 根 `Cargo.toml:286` 的 `redis` 关默认特性（保留 `streams` / `script`），消 `num-bigint 0.5.1`（族 E 1 → 0）；② `synapse-services/Cargo.toml:103` 的 `webp-animation = "=0.9.0"`，消 `libwebp-sys2 0.2.0`（族 K 1 → 0）；③ `synapse-services/Cargo.toml:48` 的 `lru` 关默认特性 + `cargo update -p indexmap --precise 2.13.1`，消 `hashbrown 0.17.1`（族 C 2 → 1）。实测 `cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu` = **77 个列 0 根行 → 35 个 crate 名 / 9 个多版本名 / 10 个分裂组**（21 个版本实例），`cargo check --workspace --all-targets --all-features --locked` 通过（仅 1 条既有 `dead_code` 告警），`check_duplicate_deps_ratchet.py` 通过（baseline 10）。同步 §0 / §2 / §3 / §4 / §5 / §8 与本文件下方 §8.4 落地状态，以及 `docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md` §0.1「依赖分裂」守卫数字 13 → **10 组**（含 `check_doc_metrics.py` 内联锚点）。**耐久性提示**：`indexmap` 为传递依赖精确锁，后续 `cargo update` 会再拉 2.14+ 使 `hashbrown 0.17.1` 回归，需按批复核重钉。 |

---

## 8. 系统性复盘（2026-12-16）

> 本节针对 `DEPENDENCY_UPGRADE_TRACKER.md` 记录的全部依赖升级项与版本变更记录做一次系统性复盘：
> 版本分裂是怎么产生的、过去的下压策略效果如何、兼容边界重新校验后还有哪些可下压空间、降级是否可行、
> 哪些限制不可突破。所有结论基于当前 `HEAD 3f0b7f5f3` 的依赖图与本地 registry 证据，3 条下压方案已在
> 隔离 `worktree`（`/tmp/dep-review`）实测，随后已按 1 → 3 → 2 在主工作区落地（2026-12-16），baseline 收紧为 10。

### 8.1 版本分裂的产生根源

| 根源 | 机制 | 当前实例 |
|------|------|----------|
| 上游跨主版本硬锁 | 两个上游 crate 各自写死不同主版本，本项目无法用 `[patch]` 跨主版本统一 | `opentelemetry_sdk`（`rand ^0.9`）↔ `vodozemac`/`sqlx-postgres`（`rand 0.10`）；`lettre`/`vodozemac`（`base64 ^0.23`）↔ `sqlx-postgres`/`tonic`/`wiremock`（0.22）；`wiremock`（`deadpool ^0.12`）↔ `deadpool-redis`（0.13） |
| **默认特性带入的可选依赖** | 分裂根不是直接写进代码的，而是上游把可选依赖挂在 `default` 特性上，默认打开即入图 | `redis 1.7.1` 默认 `num-bigint`（`^0.5.1`）；`lru 0.18.4` 默认 `hashbrown ^0.17.0` —— 这两条**上一轮只查「直接依赖者」未查「特性开关」而漏掉** |
| 传递依赖不可钉 | 版本由上游 `Cargo.toml` 的约束决定，本项目无直连位可改 | `getrandom 0.2.17` 由 `ring 0.17.14` 锁定；`getrandom 0.3.4` 仅来自 `rand_core 0.9.5`；`getrandom 0.4.3` 由 `rand 0.10.2`/`uuid`/`tempfile` 等锁定 |
| 生态换代不同步 | proc-macro / 工具链生态一半在旧代一半在新代，换代窗口内只能并存 | `syn` 2.0.119（26 个派生宏）↔ 3.0.3（8 个）；`itertools` 0.13（`criterion`）↔ 0.14（`prost-derive`/`rav1e`） |
| 精确锁反噬 | 为躲开某个传递版本而钉的精确锁，在上游落地后方向反转成为分裂源 | `config =0.15.22` 曾用来躲 `hashlink 0.11`；`sqlx 0.9.1` 落地后该锁反而把 `hashbrown 0.15` 留在图里，松锁到 `0.15` 后一次消除 3 组（§3.3） |
| 次版本 API 兼容边界未复核 | 只按「最新版」判断，未验证回退到上一个次版本是否仍满足同一兼容面 | `webp-animation 0.10.0` 强制 `libwebp-sys2 ^0.2`，但其 `0.9.0` 依赖 `^0.1.9` 且 `encoder.rs` 逐行同构，可本地回退消组（§8.4 方案 3） |
| dev-only 仍计入棘轮口径 | 棘轮口径 `cargo tree -d --workspace --locked` 包含 dev 边 | `itertools 0.13`（`criterion`/`criterion-plot`）、`deadpool 0.12`（`wiremock`）、`syn 3`（`async-trait`） |
| 棘轮只守不降 | 棘轮在 `current < baseline` 时只提示 `--update`，不会自动推动收敛 | 2026-12-11 收紧到 13 后，13 组保持至 2026-12-16；本轮重新找到 3 组并落地至 10 |

### 8.2 已采取的下压策略与实际效果

| 日期 | 动作 | 组数变化 | 策略归类 |
|------|------|----------|----------|
| 2026-10-04 | 全量重写为实测口径 | 基线 **38** | 建立权威口径 |
| 2026-10-24 | 直连 RustCrypto 升新一代 + 禁用 `config/ron` | 38 → **32**（净 −6） | 直连升新一代 + feature 裁剪 |
| 2026-11-30 | `ed25519-dalek 2 → 3`（含传递侧 `curve25519-dalek 5.1.0`） | 33 → 31（升级前实际漂移至 36，净 −3） | 直连升新一代 |
| 2026-11-30 | `config 0.14 → =0.15.22` | 33 → 31（2 组） | 精确锁 + 换代收敛 |
| 2026-12-03 | 建立棘轮 baseline = 31 | 冻结 | 防新增 |
| 2026-12-06 | `rsa 0.10` + `x509-cert 0.3` + `criterion 0.8` | 31 → **25**（净 −7） | 直连升新一代 + dev 依赖升级 |
| 2026-12-09 | `sqlx 0.8.6 → 0.9.1` + 工具链升级 | 25 → **16**（净 −9） | 上游大版本换代 |
| 2026-12-11 | `config =0.15.22 → 0.15` 松锁 | 16 → **13**（净 −3） | 松失效精确锁 |
| 2026-12-11 | 4 项同 minor 安全补丁（`serde_json` / `libsqlite3-sys` / `lettre`+`p521` / `ecdsa`） | 13（不变） | 安全修复，不引入分裂 |
| 2026-12-12 | 逐组取证、结论「0 组可消除」 | 13（不变） | 取证（结论被本轮推翻） |
| 2026-12-16 | 本轮复盘并落地：默认特性与兼容边界复核（按 1 → 3 → 2 实施） | 13 → **10（已落地）** | feature 裁剪 + 次版本回退 |

**实际效果评估**：从 2026-10-04 的 38 组到 2026-12-16 的 10 组，**净消除 28 组（−74%）**，且全部生效动作都不是
`[patch]`（跨主版本不可 patch），集中在四类：① 直连依赖升到与传递侧同一代（贡献 −18 组，杠杆最高但依赖上游
同代发布）；② feature 裁剪（禁用 `config/ron`、关默认特性，贡献直接 −1 组但可避免连带 3 包；本轮方案 1/2
延续该策略）；③ 松开失效的精确锁（`config`，−3 组，**反直觉但收益最高的一次单点动作**）；④ 上游大版本换代
（`sqlx 0.9.1`，−9 组）。**策略缺口**：过去只沿「直接依赖者」逐个向上向下追版本，从未系统检查「哪些分裂根
是被默认特性拉进来的」以及「压缩到次版本后兼容面是否仍等价」，因此 2026-12-12 才会错误得出「13 组全部上游
硬锁」。本轮补齐这两个视角后立刻找回 3 组可下压空间。

### 8.3 兼容边界重新校验

| 族 / 依赖 | 两侧版本 | 上游最新（本地 registry 实测） | 兼容边界证据 | 本轮结论 |
|-----------|----------|------------------------------|--------------|----------|
| B `rand` 系 | `rand` 0.9.5 ↔ 0.10.2 | `opentelemetry_sdk` 0.33.1 | 0.29–0.33.1 恒为 `rand ^0.9`，且 `trace` 特性强制打开；本项目 `synapse-common/src/logging.rs:14`、`src/server/telemetry.rs:2` 用 `SdkTracerProvider`，`synapse-services/src/telemetry_service.rs:148` 用 `opentelemetry_otlp::SpanExporter` | ❌ 关特性/升直连均无解 |
| B `ring` | `getrandom` 0.2.17 | `ring 0.17.14`（无 0.18） | `ring` 自身锁 `getrandom 0.2` | ❌ 上游 |
| B `vodozemac`/`sqlx` | `rand` 0.10.2 / `getrandom` 0.4.3 | — | 由 `vodozemac 0.11.2`、`sqlx-postgres 0.9.1` 锁定 | ❌ 新一代侧 |
| C `hashbrown` | 0.14.5 / 0.16.1 / 0.17.1 | `lru 0.18.4`、`indexmap 2.15`、`dashmap 7.0.0-rc2` | `lru` 的 `hashbrown ^0.17` 是 optional 默认开；`indexmap 2.13.1` 用 `^0.16.1`、2.14.0 才切 `^0.17`；`dashmap` 仍 `^0.14.5`（7 只有 rc 且 `^0.15.2`） | ⚠️ **0.17.1 已本地消**（方案 2）；0.14.5 硬锁 |
| D `deadpool` | `deadpool` 0.12.3 ↔ 0.13.1、`deadpool-runtime` 0.1.4 ↔ 0.3.1 | `wiremock 0.6.5`、`deadpool-redis 0.23.1` | `wiremock` 非 optional `deadpool ^0.12.2`；`deadpool-redis 0.23.1` 用 0.13；退回 0.22.1 需 `redis ^0.32` | ❌ 降级净收益为负 |
| E `num-bigint` | 0.4.8 ↔ 0.5.1 | `redis 1.7.1` | `redis` 默认特性开 `num-bigint`（optional `^0.5.1`）；仓库只用 `streams`/`script`，无 `acl`/`geospatial`/`num_bigint` 用法 | ✅ **已本地消**（方案 1） |
| G `base64` | 0.22.1 ↔ 0.23.1 | `vodozemac 0.12.0`、`lettre 0.11.26` | `vodozemac 0.12.0` 仍 `base64 ^0.23.1`；降级 `lettre` 丢 5 条 `RUSTSEC`（2026-12-11 修复） | ❌ 上游 |
| H `syn` | 2.0.119 ↔ 3.0.3 | — | 2 侧 26 个、3 侧 8 个 proc-macro，均为上游宏 crate 约束 | ❌ 生态换代 |
| I `itertools` | 0.13.0 ↔ 0.14.0 | `criterion 0.8.2`、`prost-derive 0.14.4`、`rav1e 0.8.1` | `criterion`/`criterion-plot` 要 `^0.13`；`prost-derive` 约束 `>=0.10.1, <=0.14`、`rav1e` 要 `^0.14` | ❌ 上游 |
| K `libwebp-sys2` | 0.1.11 ↔ 0.2.0 | `webp-animation 0.10.0` | `0.2.0` 是 `libwebp-sys2-01 0.1.10` 转发壳；`encoder.rs` 0.9.0↔0.10.0 差异为空；唯一使用点 `synapse-services/src/media_service/thumbnail.rs` | ✅ **已本地消**（方案 3） |

### 8.4 可继续下压的具体方案与预期效果

> **落地状态（2026-12-16）**：已按推荐顺序 1 → 3 → 2 全部实施并验证（baseline 已收紧为 10）。

#### 方案 1（族 E，`redis` 关默认特性，−1 组）

- **改动**：根 `Cargo.toml:286` 由 `redis = { version = "1.7" }` 改为
  `redis = { version = "1.7", default-features = false, features = ["streams", "script"] }`。
- **依据**：`redis 1.7.1` 的 `default = ["acl", "streams", "geospatial", "script", "num-bigint"]`，
  `num-bigint = ["dep:num-bigint"]`（optional，`^0.5.1`）；仓库只用到 `streams`
  （`synapse-common/src/task_queue.rs:193/250/299`）与 `script`（`synapse-cache/src/remote.rs:510/564`），
  全仓无 `acl` / `geospatial` / `num_bigint` 用法；成员的
  `redis = { workspace = true, features = ["tokio-rustls-comp"] }`（根 `Cargo.toml:77`、
  `synapse-services/Cargo.toml:43`）自带 `tokio-comp` 与 `tls-rustls`；`deadpool-redis 0.23.1`
  本就已 `default-features = false, features = ["aio"]`。
- **预期效果**：`num-bigint 0.5.1` 退出依赖图，只剩 `sqlx-postgres` / `bigdecimal` / `simple_asn1`
  侧的 0.4.8；族 E 1 → **0**，总组数 13 → 12。
- **风险**：低。若后续代码用到 ACL 或地理命令，在成员处显式开启对应特性即可。

#### 方案 2（族 C，`lru` 关默认特性 + `indexmap` 精确锁 2.13.1，−1 组）

- **改动**：`synapse-services/Cargo.toml:48` 的
  `lru = "0.18.2"  # ≥0.18.2 修复 RUSTSEC-2026-0253 (pop() UAF) + RUSTSEC-2026-0002 (IterMut Stacked Borrows)`
  改为 `lru = { version = "0.18.2", default-features = false }`（`RUSTSEC` 注释已移到上方两行保留）；
  并执行 `cargo update -p indexmap --precise 2.13.1`。
- **依据**：`lru 0.18.4` 的 `hashbrown ^0.17.0` 是 optional，由 `default = ["hashbrown"]` 打开，
  关闭后回落到 `std::collections::HashMap`（`RandomState`），`LruCache` API 不变；`lru` 在
  workspace 内唯一消费者是 `synapse-services`（`src/sync_service/mod.rs:28` 的 `use lru::LruCache`、
  `:53` 字段、`:97` 的 `LruCache::new`）；`indexmap 2.13.1` 依赖 `hashbrown ^0.16.1`（与
  `hashlink 0.11.1` / `sqlx-core 0.9.1` 对齐），2.14.0 才切 `^0.17`；`indexmap` 全部直接依赖者
  （`sqlx-core 0.9.1`、`toml_edit 0.25.13+spec-1.1.0`（`^2.13.0`）、`h2 0.4.16`、`tower 0.5.3`（dev）、
  `serde_norway 0.9.42`（dev））均接受 2.13.1。
- **预期效果**：`hashbrown 0.17.1` 退出默认树，只剩 0.14.5（`dashmap`）与 0.16.1（`sqlx`/`hashlink`）；
  族 C 2 → **1**，总组数 13 → 12。
- **风险**：中。`indexmap` 的精确版本是**传递依赖的锁文件级钉住**，后续 `cargo update` 会重新拉到
  2.14/2.15，使 `hashbrown 0.17.1` 回归、棘轮判红 —— 需在 `synapse-services/Cargo.toml` 该行旁加中文
  注释说明并在 `cargo update` 批次复核重钉；另 `--all-features` 下 `structured-asn1 0.30` 仍会引入
  `hashbrown 0.17.1`（不在默认特性口径与棘轮口径内，需知悉）。

#### 方案 3（族 K，`webp-animation` 回 `=0.9.0`，−1 组）

- **改动**：`synapse-services/Cargo.toml:103` 的 `webp-animation = "0.10.0"` 改为
  `webp-animation = "=0.9.0"`，并执行 `cargo update -p webp-animation --precise 0.9.0`。
- **依据**：`webp-animation 0.9.0` 依赖 `libwebp-sys2 ^0.1.9`（落 0.1.11），0.10.0 才切到 `^0.2`；
  `libwebp-sys2 0.2.0` 只是 `libwebp-sys2-01 0.1.10` 的转发壳（`src/lib.rs` 做 re-export）；
  `encoder.rs` 在 0.9.0 与 0.10.0 之间逐行等价，`Encoder::new((w, h))` / `add_frame(&[u8], ts)` /
  `finalize(ts)` 调用面完全一致；项目唯一使用点是
  `synapse-services/src/media_service/thumbnail.rs` 的 `generate_animated_thumbnail`；两版本差异仅在
  `encoder_config.rs` 的 `WebPConfigInit` 返回值检查、`webp_data.rs` 的空指针保护、以及 decoder 测试的
  `image 0.24 → 0.25`（未启用 `image` 特性，不会把 `image 0.24` 拉进图）。
- **预期效果**：`libwebp-sys2 0.2.0` 退出，只剩 0.1.11；族 K 1 → **0**，总组数 13 → 12。
- **风险**：中低。放弃两处健壮性修补（均非安全公告），待 `webp-animation 0.11+` 切到 `libwebp-sys2 0.2`
  且与项目其他链收敛时再升回。

#### 隔离 `worktree` 实测结果（三项合并；2026-12-16 主工作区落地复核同值）

基于 `HEAD 3f0b7f5f3` 在 `/tmp/dep-review` 应用以上 3 项改动后（随后主工作区按 1 → 3 → 2 落地并复跑同口径，结果逐项一致）：

- `cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu`：**77 个列 0 根行 → 35 个 crate 名 →
  9 个多版本名 → 10 个分裂组**（剩 `base64` 1、`deadpool` 1、`deadpool-runtime` 1、`getrandom` 2、
  `hashbrown` 1、`itertools` 1、`rand` 1、`rand_core` 1、`syn` 1；版本实例 24 → 21）。
- `cargo check --workspace --all-targets --all-features --locked`：`RC=0`（2m17s，仅 1 条既有
  `dead_code` 告警：`synapse-services/src/event_archive_service/s3_sink/test_support.rs:81`，与本改动无关）。
- `Cargo.lock` 差异 51 行（11 行增 / 40 行删）；`indexmap 2.14`、`libwebp-sys2 0.2.0`、`num-bigint 0.5.1`、
  `webp-animation 0.10.0`、`lru` 的 `hashbrown` 依赖均已退出锁文件（`structured-asn1` 的
  `hashbrown 0.17.1` 仅存在于全特性路径）。

**落地同步项（2026-12-16 已执行）**：

1. 方案 1/2/3 已修改两处 `Cargo.toml` 并执行对应 `cargo update -p ... --precise`（`webp-animation` 0.9.0、`indexmap` 2.13.1）。
2. `python3 scripts/ci/check_duplicate_deps_ratchet.py --update` 已把 baseline **13 → 10**（单向收紧，不得用于追认增长）。
3. 已同步本文件 §0 / §2 / §3 / §4 / §5 / §7 / §8 的「已落地」状态，以及
   `docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md` §0.1 的「依赖分裂」守卫数字（13 → 10，含 `check_doc_metrics.py` 内联锚点）。
4. 已跑 `bash scripts/quality/preflight.sh` 与文档门禁（spell / metrics / line-refs）。

**推荐实施顺序**：方案 1（`redis`，零 API 风险）→ 方案 3（`webp-animation`，功能面单点）→
方案 2（`lru` + `indexmap`，需配套说明锁文件耐久性）。

**总效果（已达成）**：版本分裂 **13 → 10 组（−3）**，多版本名 **11 → 9**，版本实例 **24 → 21**，
零 Rust 源码改动。

### 8.5 不可突破的核心限制条件

落地 §8.4 三项后剩余 **10 组**（即当前树），逐条受上游/生态硬锁，**降级与关特性均已否证**：

| # | 剩余分裂组 | 锁定证据 | 否证的本地路径 |
|---|------------|----------|----------------|
| 1 | `rand` 0.9.5 ↔ 0.10.2 | `opentelemetry_sdk 0.31.0` 的 `rand ^0.9` 由 `trace` 特性强制打开（`default = ["trace", "metrics", "logs", "internal-logs"]`），最新 0.33.1 仍 `rand ^0.9` | 关 `trace` 不可能：`opentelemetry-otlp 0.31.1` 的 trace 特性强制 `opentelemetry_sdk/trace`，项目使用 `SdkTracerProvider` 与 `SpanExporter`；升直连 `rand` 到 0.10 不减少组数 |
| 2 | `rand_core` 0.9.5 ↔ 0.10.1 | 分别由 `rand 0.9.5` / `rand 0.10.2` 拉入 | 随 `rand` 分支 |
| 3 | `getrandom` 0.2.17 ↔ 0.3.4 ↔ 0.4.3（2 组） | 0.2.17 由 `ring 0.17.14` 锁（最新，无 0.18）；0.3.4 仅来自 `rand_core 0.9.5`；0.4.3 由 `vodozemac 0.11.2` / `sqlx-postgres 0.9.1` 等锁 | 三者均由上游间接约束，无直连位 |
| 4 | `base64` 0.22.1 ↔ 0.23.1（1 组） | 0.22.1 侧 `sqlx-postgres 0.9.1` / `wiremock 0.6.5` / `tonic 0.14.6` / `reqwest 0.12.28`；0.23.1 侧 `lettre 0.11.26` / `email-encoding 0.4.4` / `vodozemac 0.11.2`（最新 0.12.0 仍 `^0.23.1`） | 降级 `lettre` 会丢 2026-12-11 修复的 5 条 `RUSTSEC`（`2026-0665`…`0669`），不允许 |
| 5 | `deadpool` 0.12.3 ↔ 0.13.1、`deadpool-runtime` 0.1.4 ↔ 0.3.1（2 组） | `wiremock 0.6.5`（dev，最新）非 optional `deadpool ^0.12.2`；`deadpool-redis 0.23.1` 用 `deadpool 0.13` | 退回 `deadpool-redis 0.22.1` 需 `redis ^0.32`，与 `redis 1.7` 冲突并新增 `redis` 分裂，净收益为负 |
| 6 | `itertools` 0.13.0 ↔ 0.14.0（1 组） | 0.13.0 = `criterion 0.8.2` + `criterion-plot 0.8.2`（dev，最新）；0.14.0 = `prost-derive 0.14.4`（`>=0.10.1, <=0.14`）+ `rav1e 0.8.1`（`^0.14`） | 升 `prost-derive` 到 0.14.6 仍在区间内不消除；两侧均无更低代价路径 |
| 7 | `syn` 2.0.119 ↔ 3.0.3（1 组） | 2 侧 26 个 proc-macro（`axum-macros` / `sqlx-macros` / `tracing-attributes` / `zerocopy-derive` / `matrix-pickle-derive` 等）；3 侧 8 个（`async-trait`（dev）/ `displaydoc` / `educe` / `enum-ordinalize-derive` / `proc-macro-error3` / `serde_derive` / `thiserror-impl` / `tokio-macros`） | 派生宏 crate 各自硬约束，无法本地统一 |
| 8 | `hashbrown` 0.14.5 ↔ 0.16.1（1 组） | `dashmap 6.2.1` 锁 `hashbrown ^0.14.5`；`sqlx-core 0.9.1` / `hashlink 0.11.1` 锁 0.16.1 | `dashmap` 只有 `7.0.0-rc0/rc1/rc2` 切 `^0.15.2`，无正式版且即便升级也只能到 0.15，仍与 0.16 分裂 |

**不可突破的核心限制归纳**：① `opentelemetry_sdk` 未跟进 `rand 0.10`（且其 `trace` 特性被项目必需）；
② `ring 0.17` 仍锁 `getrandom 0.2`；③ `lettre`/`vodozemac` 与 `sqlx`/`tonic` 两个生态在 `base64` 上跨主版本
分道（且 `lettre` 降级违反安全基线）；④ `wiremock`（测试替身）与 `deadpool-redis` 在 `deadpool` 上跨主版本；
⑤ `criterion`/`prost-derive`/`rav1e` 对 `itertools` 的上下界互斥；⑥ `syn` 2/3 处于宏生态换代窗口；⑦ `dashmap`
无正式版切到 `hashbrown 0.16` 汇合点。这些条件全部位于**本项目控制面之外**，只能等上游发布或放弃安全/功能。

### 8.6 明确结论

- **版本分裂已继续下压**：从 **13 组 → 10 组**（−3 组，多版本名 11 → 9，版本实例 24 → 21），
  2026-12-16 按推荐顺序 1 → 3 → 2 落地，3 条方案均**零 Rust 源码改动**，全特性编译验证通过（`RC=0`）：
  ① `redis` 关默认特性（族 E，−1）；② `webp-animation = "=0.9.0"`（族 K，−1）；
  ③ `lru` 关默认特性 + `indexmap --precise 2.13.1`（族 C，−1）。
- **10 组是当前本地可达下限**：剩余 10 组逐条受上游跨主版本硬锁或生态换代窗口约束（§8.5），
  已否证的路径包括关 `opentelemetry_sdk` 的 `trace`、升直连 `rand`、降级 `lettre`、退回
  `deadpool-redis 0.22.1`、`dashmap 7` 预发布；核心不可突破条件均在项目控制面之外。
- **本轮范围**：3 条方案已落地主工作区，baseline `scripts/ci/duplicate_deps_baseline` 已收紧为 **10**，
  审计文档 §0.1 守卫数字同步为 10 组；后续 `cargo update` 需复核 `indexmap` 精确锁（耐久性提示）。
