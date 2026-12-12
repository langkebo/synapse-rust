# DEPENDENCY_UPGRADE_TRACKER.md

> 深层重复依赖跟踪表，记录无法通过本地 `[patch]` 解决的 SemVer 不兼容重复依赖。
> 最后更新: 2026-12-12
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

**当前基线统计（2026-12-12 复核，与 2026-12-11 逐项一致）：**

> 复核方式：`cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu` 按 crate 名聚合。
> 产出 **37 个 crate 名 → 11 个多版本名 → 13 个分裂组**。CI 门禁 `check_duplicate_deps_ratchet.py`
> 与本节同口径；2026-12-11 起 baseline 文件值 = **13**（2026-12-12 复跑仍 13，逐项一致）。
> ⚠️ **`--workspace` 与 `--target x86_64-unknown-linux-gnu` 不可省**（CI 以 Linux 为准；宿主 macOS 可能多出
> 平台专属组）。也不要用 `Cargo.lock` 直接数「同名包 major.minor 不同」来复算 —— 那是错误口径。

| 指标 | 值 |
|------|-----|
| 版本分裂组（同名 ≥2 个不同版本） | **13 组**（2026-12-11 实测、2026-12-12 复跑同值；上一版 16 组、再上一版 25 组） |
| 同版本多来源出现（非 SemVer 分裂） | 见 §5（本次复核后另列） |
| 可本地 `[patch]` 解决 | 0 组（全部跨主版本，`[patch]` 只能锁定同主版本） |
| 最大根因 | `vodozemac 0.11` / `opentelemetry_sdk`（`rand 0.9`）/ `dashmap 6`（`hashbrown`）/ `lettre`+`vodozemac`（`base64`）/ `wiremock`（`deadpool`）/ `redis` 1.x（`num-bigint 0.5`）/ `syn` 2/3 生态 |

**剩余 11 个多版本名（13 组）**：`base64`(0.22/0.23)、`deadpool`(0.12/0.13)、`deadpool-runtime`(0.1/0.3)、
`getrandom`(0.2/0.3/0.4)、`hashbrown`(0.14/0.16/0.17)、`itertools`(0.13/0.14，dev-only)、
`libwebp-sys2`(0.1/0.2)、`num-bigint`(0.4/0.5)、`rand`(0.9/0.10)、`rand_core`(0.9/0.10)、`syn`(2/3)。
这 13 组均受上游锁定，本地无可再收窄项（BE-21 范围已全部落地）。

> §2/§3 的逐族表已于 **2026-12-11** 按同一口径整体重算（A 0 / B 4 / C 2 / D 2 / E 1 / G 1 / H 1 / I 1 / K 1）。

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

**13 组版本分裂落在 7 个仍有分裂的族**（2026-12-11 按当前树实测重算，逐组见 §3；族 A / F / J 已归零，表中保留行以记录状态）。**主体是族 B（`rand` 系，4 组）与族 C（`hashbrown` 系，2 组）**：`sqlx 0.8.6 → 0.9.1`（2026-12-09）把 RustCrypto 整族收敛为 0 组（§3.1），同时把 `hashlink 0.11` / `hashbrown 0.16` 拉进图；随后 `config` 从 `=0.15.22` 松到 `0.15`（2026-12-11，落 0.15.27 / `yaml-rust2 0.11`）让 config 侧也落到 `hashlink 0.11` / `hashbrown 0.16`，`hashbrown` 因此只剩 `0.14`（`dashmap 6.2`）/ `0.16` / `0.17`（`indexmap`、`lru`）三个版本（§3.3）。

> ⚠️ 与 2026-10-04 的 10 族 / 38 组相比，本表是**重算结果**，不是平移：`aead` / `aes` / `chacha20` / `chacha20poly1305` / `cipher` / `inout` / `poly1305` / `universal-hash` 8 组**已消失**（本项目直连的 RustCrypto 依赖已升到新一代，见 §1），`socket2` 也已收敛；新增 `num-bigint`（`redis` 1.x 侧）与 `deadpool` / `deadpool-runtime`（`wiremock` 0.12 ↔ `deadpool-redis` 0.13）两个族。

| 族 | 主题 | 组数 | 优先级 |
|----|------|------|--------|
| A | RustCrypto 新老两代（`digest` 0.10↔0.11 / `sha2` 0.10↔0.11 / `hkdf` 0.12↔0.13 …） | **0**（已整族收敛，§3.1） | — |
| B | `rand` 0.9 / 0.10 两代 + `getrandom` 三代 | 4 | P0 |
| C | `hashbrown`（0.14 / 0.16 / 0.17 三版本） | 2 | P2 |
| D | `deadpool` / `deadpool-runtime`（`wiremock` ↔ `deadpool-redis`） | 2 | P3 |
| E | `num-bigint`（`sqlx-postgres`/`bigdecimal`/`simple_asn1` ↔ `redis` 1.x） | 1 | P2 |
| F | ~~`nom`~~（`config 0.15` 已改用 `winnow`，树中只剩 `nom 8`） | 0 | — |
| G | `base64`（`lettre`/`vodozemac` 用 0.23） | 1 | P2 |
| H | `syn` 2↔3（proc-macro 生态换代） | 1 | P2 |
| I | `itertools`（`criterion` dev-only） | 1 | P3 |
| J | `core-foundation`（仅 macOS 宿主树；棘轮固定 Linux target，口径内 0 组） | 0 | — |
| K | `libwebp-sys2`（图像 WebP 链） | 1 | P3 |

**族数为什么从 10 变 11**：老的 D 族（`socket2`）整族消失，新的 D/E 两族（`deadpool`、`num-bigint`）各自独立成族 —— 不是把老族拆开，而是分裂集合本身变了（`git log --oneline -- Cargo.lock` 可见 10-24 的 46 处版本变更）。

**2026-11-30 族数 11 → 10**：族 F（`nom`）随 `config 0.14 → 0.15.22` 整族消失（`config 0.15` 用 `winnow` 解析，树中只剩 `nom 8`）；族 C 由 4 组降到 3 组（`hashlink` 收敛，见 §3.3）。

**2026-12-11 组数 25 → 16**：主因是 `sqlx 0.8.6 → 0.9.1`（`d50eb5a97`，2026-12-09，`rust-version` 同步 1.93 → 1.94）—— 它把 RustCrypto 旧一代整链带走（族 A 7 → **0**，§3.1），同时把 `hashlink 0.11` / `hashbrown 0.16` 拉进图，族 C 由 3 升到 **5**（`hashbrown` 四版本 = 3 组，加 `foldhash` 1、`hashlink` 1，见 §3.3）；`rand 0.8` / `rand_core 0.6` / `rand_chacha 0.3` 随 `rsa 0.10` + `sqlx 0.9.1` 退出（族 B 7 → **4**，§3.2）；族 J 只在 macOS 宿主树出现，棘轮口径固定 `x86_64-unknown-linux-gnu` 后计 0（§0；§3.6 保留原记录）。

**2026-12-11 组数 16 → 13（族 C 5 → 2）**：`synapse-common` 的 `config` 从 `=0.15.22` 松到 `0.15`（落 0.15.27），`yaml-rust2` 随之 0.10.4 → 0.11.1（`hashlink ^0.11`），与 `sqlx-core 0.9.1` 收敛到 `hashlink 0.11.1` / `hashbrown 0.16.1` ⇒ `hashlink` 组、`hashbrown 0.15` 组与 `foldhash 0.1` 组同时消失（§3.3）。**精确锁的初衷（躲开 `hashlink 0.11`）在 sqlx 0.9.1 落地后已反向失效**，这是本轮唯一的本地收敛点。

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

**防复发**：本族归零后，任何旧一代 crate 重新进图都会让 `check_duplicate_deps_ratchet.py` 的组数超过 baseline（16）而判红；`cargo update -p <crate> --precise` 时不要把这些 crate 降回 0.10 / 0.12 代。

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
| | 0.3.4 | `rand_core 0.9.5`、`tempfile 3.27.0`（dev） |
| | 0.4.3 | `rand 0.10.2`、`crypto-bigint 0.7.11`、`crypto-common 0.2.2`、`hpke 0.14.1`、`password-hash 0.6.1`、`phc 0.6.1`、`uuid 1.24.0`、`vodozemac 0.11.2` |

**消除路径（2026-12-11 复核，结论：0 组可本地消除）**：

- **0.9 分支**：`rand 0.9.5` 的父族只有两支 —— ● 本项目直连（`rand = "0.9"`）与 `opentelemetry_sdk 0.31.0`。直连侧**不能**单独升 0.10：本地 crate 索引实测 `opentelemetry_sdk` 直到最新 0.33.1 的 manifest 仍是 `rand ^0.9`，直连走了它仍会把 0.9 拉回，组数不变，只会引入无收益的跨大版本迁移（2026-11-30 已据此撤回该建议）。
- **0.10 分支**：由 `vodozemac 0.11.2`（E2EE 核心）、`sqlx-postgres 0.9.1`、`quickcheck`（dev）与 ● `synapse-services`（`rand010` 别名，复用 vodozemac 已带入的 0.10，不新增版本）固定，不可移除。
- **连带项**：`rand_core 0.9.5` / `rand_chacha 0.9.0` / `getrandom 0.3.4` 只挂在 `rand 0.9` 之下（`getrandom 0.3.4` 另有 `tempfile` 这个 dev 父节点），随 0.9 分支一起等 `opentelemetry_sdk`。
- **`getrandom 0.2.17`**：与 `rand` 已无关系，只剩 `ring 0.17.14`（rustls TLS 栈）一个父节点；消除需等 `ring` 侧迁到 `getrandom 0.3+`，属上游事项。

**0.8 分支如何退出的（历史，2026-12-06 ~ 2026-12-11）**：

- `fake 2.10.0` 曾把 `rand 0.8` 拉进图，但全仓零引用（`fake::` / `use fake` / `Dummy` derive 全部无命中，只有本项目自有的 `FakeUserStore` 同名前缀），已作为未使用 dev-dependency 删除，连带 `deunicode` 消失（包总数 623 → 621）。
- `rsa 0.9 → 0.10` 让 `num-bigint-dig`（`rand 0.8` 的主要父节点）整包退出；`sqlx 0.8 → 0.9.1`（`rust-version` 同时抬到 1.94.0）把最后一个父节点 `sqlx-postgres 0.8.6` 切到 `rand 0.10.2`。
- 因此 `rand 0.8.7` / `rand_core 0.6.4` / `rand_chacha 0.3.1` 全部退出锁文件，`deny.toml` 中对应的两条 `skip` 也于 2026-12-11 删除（`unmatched-skip` 归零，见 §7）。

**检查频率**：每月

### 3.3 族 C — `hashbrown`（3 个版本，2 组；`hashlink` / `foldhash` 已收敛）

> **2026-12-11 最终态**：本族 **5 → 2 组**。当日把 `synapse-common` 的 `config` 从 `=0.15.22` 松到 `0.15`（落 0.15.27），`yaml-rust2 0.10.4 → 0.11.1`（`hashlink ^0.11`），与 `sqlx-core 0.9.1` 的 `hashlink 0.11` 收敛 ⇒ `hashlink 0.10.0`、`hashbrown 0.15.5`、`foldhash 0.1.5` 三个包整包退出。

| crate | 版本 | 直接依赖者（`cargo tree -i <crate>@<ver> --depth 1`） | 根本原因 |
|-------|------|-----------|----------|
| `hashbrown` | 0.14.5 | `dashmap 6.2.1` | `dashmap` 稳定版锁 `hashbrown ^0.14.5`；`7.0.0-rc2` 才是 `^0.15.2`，无正式版 |
| | 0.16.1 | `hashlink 0.11.1`（← `sqlx-core 0.9.1`、`yaml-rust2 0.11.1`）、`sqlx-core 0.9.1` | sqlx 与 config 两侧都收敛到 `hashlink 0.11` / `hashbrown 0.16` |
| | 0.17.1 | `indexmap 2.14.0`、`lru 0.18.4` | 新一代 `indexmap` / `lru` 用 `hashbrown 0.17`（`--all-features` 下另有 `structured-asn1 0.30`） |

其余同族 crate 已单版本：`hashlink 0.11.1`（`sqlx-core 0.9.1`、`yaml-rust2 0.11.1`）、`foldhash 0.2.0`（`hashbrown 0.16 / 0.17`）。

**消除路径（2026-12-11 复核，剩余 2 组均为上游锁定）**：

- `hashbrown 0.14.5`：只能等 `dashmap 7` 正式版（`^0.15.2`）；rc 阶段不升。
- `hashbrown 0.17.1`：`indexmap` / `lru` / `structured-asn1` 侧已是最新；`hashbrown 0.16` 与 `0.17` 主版本 API 不兼容，短期无汇合路径。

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

**消除路径**：`deadpool` 一组**只影响 dev**（`wiremock` 生产不消费），优先级 P3；`num-bigint` 需 `redis` 与 `sqlx` 两侧对齐 `num-bigint` 主版本，本地不可动。**检查频率**：每季度

### 3.5 族 G / H — `base64` / `syn`（族 F `nom` 已消除）

> 2026-11-30：`config 0.14 → =0.15.22` 后树中只剩 `nom 8.0.0`（`av1-grain`、`lettre`），
> `nom 7.1.3`（仅 `config 0.14` 使用）退出 ⇒ 族 F 整族消除，本表不再列出 `nom`。

| crate | 版本 | 主要引入者 |
|-------|------|-----------|
| `base64` | 0.22.1 | `sqlx-core`/`sqlx-postgres 0.9.1`、`reqwest 0.12.28`、`jsonwebtoken 9.3.1`、`tonic 0.14.6`、`pem 3.0.6`、`hyper-util 0.1.20`、`wiremock 0.6.5`、● 多数 workspace crate（`base64 = "0.22"`） |
| | 0.23.1 | `lettre 0.11.26`、`email-encoding 0.4.4`、`vodozemac 0.11.2` |
| `syn` | 2.0.119 | `axum-macros`、`darling`、`derive_arbitrary`、`mockall_derive`、`prost-derive`、`quickcheck_macros`、`sqlx-macros`、`thiserror`（旧）等大量 proc-macro |
| | 3.0.3 | `async-trait`、`displaydoc`、`educe`、`enum-ordinalize-derive`、`proc-macro-error3`、`serde_derive`、`thiserror-impl`、`tokio-macros` |

**`base64` 消除路径**：待 `lettre`/`vodozemac` 与 `sqlx`/`reqwest` 两侧对齐同一主版本；本项目直连的 `base64 0.22` 可在其余依赖就绪后升到 0.23。**检查频率**：每季度
**`syn` 消除路径**：纯 proc-macro 生态换代，随各宏 crate 自然收敛，无本地动作。**检查频率**：每季度

### 3.6 族 I / J / K — `itertools` / `core-foundation` / `libwebp-sys2`

| crate | 版本 | 主要引入者 | 备注 |
|-------|------|-----------|------|
| `itertools` | 0.13.0 | `criterion 0.8.2`（dev） | 仅 dev-dependency，不进生产二进制 |
| | 0.14.0 | `prost-derive`、`rav1e` | |
| `core-foundation` | 0.9.4 | `system-configuration` | **仅 macOS** |
| | 0.10.1 | `security-framework` | |
| `libwebp-sys2` | 0.2.0 | `webp-animation 0.10.0`（← ● `synapse-services`） | 直连链的当前版本 |
| | 0.1.11 | `libwebp-sys2 0.2.0` | 上游自引用边（`cargo tree -i libwebp-sys2@0.1.11 -e normal,build --depth 2` 实测），本地无钉版本位置 |

**消除路径**：`itertools` 的 dev 侧已在 2026-12-06 随 `criterion 0.5 → 0.8` 从 0.10 升到 0.13，但仍与 `prost-derive` / `rav1e` 的 0.14 分裂（0.13 ↔ 0.14 差一个次版本，`criterion 0.8` 尚用 `itertools ^0.13`），只能等 `criterion` 追到 0.14；`core-foundation` 待 `security-framework` 与 `system-configuration` 统一；`libwebp-sys2` 待 `webp-animation` 升级。**检查频率**：每季度

### 3.7 2026-12-12 全量取证（DEP-01 / DEP-03 收窄结论）

> 复现命令（逐组跑，共 21 条，输出已按 `--depth 1` 取直接依赖者）：
> `cargo tree -i <crate>@<version> --depth 1 --workspace --locked --target x86_64-unknown-linux-gnu`
> 全仓口径：`cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu`
> → **37 个 crate 名 / 11 个多版本名 / 13 个分裂组**；棘轮 `check_duplicate_deps_ratchet.py` = `OK`（13）。

| crate@version | 直接依赖者（实测，● = 本项目直连） | 是否可由本地收窄 |
|---------------|-------------------------------------|------------------|
| `base64@0.22.1` | `sqlx-core`/`sqlx-postgres 0.9.1`、`reqwest 0.12.28`、`jsonwebtoken 9.3.1`、`tonic 0.14.6`、`pem 3.0.6`、`hyper-util 0.1.20`、`wiremock 0.6.5`、● `synapse-*` | ❌ 本地升 0.23 后 0.22 仍由 sqlx/reqwest/tonic 固定 |
| `base64@0.23.1` | `lettre 0.11.26`、`email-encoding 0.4.4`、`vodozemac 0.11.2` | ❌ 三者均为上游最新 |
| `deadpool@0.12.3` | `wiremock 0.6.5`（dev） | ❌ `wiremock` 最新稳定版仍是 0.6.5 |
| `deadpool@0.13.1` | `deadpool-redis 0.23.1`（dev） | ❌ 上游 |
| `deadpool-runtime@0.1.4` / `@0.3.1` | 分别由 `deadpool 0.12.3` / `0.13.1` 固定 | ❌ 随 `deadpool` |
| `getrandom@0.2.17` | `ring 0.17.14`（rustls TLS 栈） | ❌ 需 `ring` 迁到 0.3+ |
| `getrandom@0.3.4` | `rand_core 0.9.5`、`tempfile 3.27.0`（dev） | ❌ 随 `rand 0.9` / dev 夹具 |
| `getrandom@0.4.3` | `rand 0.10.2`、`crypto-bigint 0.7.11`、`crypto-common 0.2.2`、`hpke 0.14.1`、`password-hash 0.6.1`、`phc 0.6.1`、`uuid 1.24.0`、`vodozemac 0.11.2` | ❌ 新一代侧，无旧版本可退 |
| `hashbrown@0.14.5` | `dashmap 6.2.1`（● `synapse-e2ee` / `synapse-services` 直连 `dashmap = "6.2"`） | ❌ 注册表实测 `dashmap` 仅 `7.0.0-rc0/rc1/rc2` 才用 `hashbrown ^0.15.2`，无正式版 |
| `hashbrown@0.16.1` | `hashlink 0.11.1`（← `sqlx-core 0.9.1`、`yaml-rust2 0.11.1`）、`sqlx-core 0.9.1` | ❌ 上游 |
| `hashbrown@0.17.1` | `indexmap 2.14.0`、`lru 0.18.4`（● 直连 `lru = "0.18.2"`，已是最新 0.18.4） | ❌ `indexmap` 侧上游；0.16↔0.17 主版本不兼容 |
| `itertools@0.13.0` | `criterion 0.8.2`（dev，最新稳定版） | ❌ dev-only |
| `itertools@0.14.0` | `prost-derive 0.14.4`、`rav1e 0.8.1` | ❌ 上游 |
| `libwebp-sys2@0.1.11` | `libwebp-sys2 0.2.0`（上游自引用边） | ❌ 上游 |
| `libwebp-sys2@0.2.0` | `webp-animation 0.10.0`（● `synapse-services`，最新 0.10.0） | ❌ 上游 |
| `num-bigint@0.4.8` | `bigdecimal 0.4.10`、`num-rational 0.4.2`、`simple_asn1 0.6.4`、`sqlx-postgres 0.9.1` | ❌ 上游 |
| `num-bigint@0.5.1` | `redis 1.7.1` | ❌ 上游 |
| `rand@0.9.5` | `opentelemetry_sdk 0.31.0`、● `synapse-*`（`[workspace.dependencies] rand = "0.9"`） | ❌ 本地升 0.10 不消除：`opentelemetry_sdk` 直到 **0.33.1** 仍是 `rand ^0.9`（索引实测） |
| `rand@0.10.2` | `vodozemac 0.11.2`、`sqlx-postgres 0.9.1`、`quickcheck 1.1.0`（dev）、● `synapse-services`（`rand010` 别名） | ❌ 上游 |
| `rand_core@0.9.5` | `rand 0.9.5`、`rand_chacha 0.9.0` | ❌ 随 `rand 0.9` |
| `rand_core@0.10.1` | `rand 0.10.2`、`chacha20 0.10.2`、`crypto-bigint 0.7.11`、`crypto-common 0.2.2`、`crypto-primes 0.7.2`、`curve25519-dalek 5.1.0`、`ed25519-dalek 3.0.0`、`getrandom 0.4.3`、`hpke 0.14.1`、`rsa 0.10.0`、`signature 3.0.0`、`x25519-dalek 3.0.0` | ❌ 新一代侧 |
| `syn@2.0.119` | 22 个 proc-macro（`axum-macros`、`sqlx-macros`、`tracing-attributes`、`zerocopy-derive` 等） | ❌ proc-macro 生态换代 |
| `syn@3.0.3` | 8 个 proc-macro（`async-trait`、`serde_derive`、`thiserror-impl`、`tokio-macros` 等） | ❌ 同上 |

**结论（DEP-01 / DEP-03 收窄）**：13 组 21 个版本实例**无一**存在「本地踩旧版本、上游已就绪」的可收窄形态。
唯一的两个曾经可能的本地动作 —— 统一直连 `rand` 到 0.10、`dashmap` 升 7 —— 分别被
`opentelemetry_sdk`（`rand ^0.9`）与 `dashmap` 无 7 正式版否定，二者均已在上表留证。
因此本项从「待优化」降级为**棘轮守护**：`check_duplicate_deps_ratchet.py` 的 baseline=13 即验收口径，
只在组数上涨时要求定位新增来源。**检查频率**：每季度（随 `cargo update` 批次顺带复跑）

---

## 4. 整体影响评估

| 指标 | 值 |
|------|-----|
| 版本分裂组数 | **13 组**（2026-12-11 实测、2026-12-12 复跑同值；§2 的逐族拆分已按同一份数据重算：B 4 / C 2 / D 2 / E·G·H·I·K 各 1，A·F·J 为 0） |
| 可本地 `[patch]` 解决 | 0 组（全部跨主版本） |
| 需上游升级 | **13 组**（族 A 已整族收敛、族 C 已从 5 收到 2，见 §3.1 / §3.3；剩余 13 组本地无可收窄项） |
| 最高杠杆本地动作 | 暂无剩余（`sqlx 0.9.1` 于 2026-12-09、`config` 松锁于 2026-12-11 先后落地；族 B 与全量 13 组于 2026-12-12 复核为上游全锁定，逐组证据见 §3.7） |
| 主要阻塞上游 | `vodozemac 0.11`（`rand 0.10`）、`opentelemetry_sdk`（`rand 0.9`）、`dashmap 6`（`hashbrown 0.14`）、`indexmap` / `lru`（`hashbrown 0.17`）、`wiremock`（`deadpool`）、`redis 1.x`（`num-bigint 0.5`）、`syn` 2/3 生态、macOS `core-foundation`、`libwebp-sys2` |
| 编译体积影响 | 较小（Cargo 已做去重/LTO，重复主要体现为编译时间与 target 目录体积） |
| 运行时影响 | 无（链接期已去重，各版本独立符号） |

## 5. 同版本多来源出现（非 SemVer 分裂，不跟踪）

以下 16 个 crate 被 `cargo tree -d` 以**同一版本**多次列出（同版本、不同依赖路径来源），不属于版本分裂，不构成本跟踪表的治理对象：

`bitflags`、`byteorder`、`chrono`、`fastrand`、`futures-channel`、`futures-sink`、`futures-util`、`log`、`num-traits`、`slab`、`smallvec`、`sqlx-postgres`、`subtle`、`tokio`、`typenum`、`uuid`

> 2026-10-24 复核：旧表的 16 个里 `typenum` 曾收敛为单一来源（见 §1）。
> **2026-12-06 复核**：`rsa 0.9 → 0.10` 引入 `crypto-bigint 0.7`（其传递依赖 `typenum 0.2` 与其它 RustCrypto crate 同版本），`typenum` 重新以同版本多来源出现，列表回到 16 个。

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
