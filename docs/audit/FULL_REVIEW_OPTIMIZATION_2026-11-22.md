# 全量审查与优化报告（2026-11-22）

> **范围**：workspace 全量（根 crate + 8 个成员 crate，1,339 个 `.rs` 文件 / 约 54 万行）
> **基线 commit**：`4f490b03`
> **口径**：只报告可复现的问题；每条修复都附复现命令与复验结论。环境差异（如 `E2EE_INTEROP`）
> 单独标注，不计为代码缺陷。

## 0. 结论速览

| 类别 | 结果 |
|------|------|
| 编译告警 | 0（`cargo clippy --workspace --all-targets` 两档 feature 均 `-D warnings` 通过） |
| 格式化 | 0 差异（`cargo fmt --all -- --check`） |
| 运行时/测试失败 | 0（修复 2 条真实的测试缺陷，见 §2.7 / §2.8；另 3 条 interop 用例需 `E2EE_INTEROP=1`，属环境门禁设计，见 §6.3） |
| 测试全量 | **11,148 个用例全过**（unit 2063 / integration 1815 / lib 7250 / e2e 20，见 §6.1、§6.4） |
| 依赖漏洞 | 1 项（RUSTSEC-2026-0459，不可达），已按"证据 + 到期日"登记忽略 |
| 安全专项 | 未发现可证实的注入 / 鉴权缺失 / 敏感信息泄露；4 类高风险面逐项复核（§4） |
| 已修复 | 9 项（§2.1–§2.9） |
| 待跟进 | 6 项，均为非阻塞（§7） |

## 1. 方法与工具

| 步骤 | 命令（可复现） | 结果 |
|------|----------------|------|
| 格式化 | `cargo fmt --all -- --check` | 通过 |
| 静态检查（CI 同款） | `cargo clippy --workspace --all-targets --features test-utils --locked -- -D warnings` | 通过（4m50s） |
| 静态检查（全 feature） | 同上追加 `--all-features` | 通过 |
| 未使用依赖 | `cargo machete` | 无未使用依赖 |
| 依赖漏洞 | `cargo audit --db /tmp/rustsec-advisory-db` | 修复后 0 vulnerability |
| 依赖策略 | `cargo deny check bans licenses sources` | exit 0（仅 Windows 目标重复版本提示） |
| 仓库守卫 | `scripts/ci/check_*.py` 全量相关脚本 | 见 §3 |
| 测试回归 | 见 §6 | 见 §6 |

说明：`cargo audit` 默认库目录 `~/.cargo/advisory-db` 在本机已损坏（非 git 目录），因此显式使用
`--db /tmp/rustsec-advisory-db`；这只是取库方式差异，不影响结论。

## 2. 已修复内容

### 2.1 RUSTSEC-2026-0459（libsqlite3-sys）依赖漏洞登记

- **现象**：`cargo audit` 报告 `libsqlite3-sys < 0.39.0` 命中 RUSTSEC-2026-0459（bundled SQLite
  CVE-2026-119375）。
- **根因**：`sqlx-sqlite 0.8.6` 的**可选**依赖带入 `libsqlite3-sys 0.30.1`。本项目不启用 sqlx 的
  `sqlite` feature、生产库为 PostgreSQL，该 crate 从未进入构建图。
- **证据**：`cargo tree -i libsqlite3-sys --workspace --all-features` 输出 `warning: nothing to print.`；
  全仓无 `sqlite` 引用。
- **修复**：在 `.cargo/audit.toml` 与 `deny.toml` 的 ignore 列表登记该 advisory，并写明上述证据与
  `Review-by 2026-12-31`；两份清单的"审计例外三条件"由
  `tests/unit/ci_test_scope_tests.rs`（`advisory_review_dates_are_not_overdue` 等）守住。
- **验证**：`cargo audit --db /tmp/rustsec-advisory-db` → `0 vulnerabilities`；
  `cargo deny check bans licenses sources` → exit 0。

### 2.2 `deny.toml` 8 条失效 `[bans].skip`

- **现象**：`cargo deny check bans` 对 8 条 skip 报 `unmatched-skip` / `unnecessary-skip`，车道为红。
- **根因**：`criterion` / `quickcheck` / `quickcheck_macros` / `arbitrary` / `mockall` / `wiremock` /
  `tempfile` / `fake` 均为 dev-dependency，cargo-deny 默认不参与 bans 判定，因此这些 skip 永远不会命中。
- **修复**：删除 8 条死配置，替换为一句说明注释（为什么不需要 skip）。
- **验证**：`cargo deny check bans licenses sources` exit 0，仅剩合法的 Windows 目标重复版本提示。

### 2.3 CI 棘轮基线漂移（2 个）

| 基线文件 | 漂移 | 处置 |
|----------|------|------|
| `scripts/ci/deny_unknown_fields_baseline` | `cas.rs` 拆分为 `cas/` 目录（2→0 / 0→2）；`burn_after_read.rs` 有一处按设计移除 | `--update` 重算：183 站点 / 57 文件；复验 OK |
| `scripts/ci/trait_count_baseline` | `pub trait` 76→77，新增 `EventNotificationRecorder`（`36382000`） | 更新为 77 并写入理由块（生产实现 `impl … for NotificationPipeline` + 测试替身 `RecordingRecorder`）；复验 OK |

两者都不是代码缺陷，而是"守卫正确发现了真实结构变化"：基线必须跟着**已确认的**结构变化走，
不能靠人记。

### 2.4 `url_preview` 的 HTML 实体双重解码（逻辑错误）

- **现象**：`decode_entities("&amp;lt;")` 返回 `<`。
- **根因**：用链式 `str::replace` 依次解码，`&amp;` 先变成 `&`，随后 `&lt;` 又被解码一次，
  于是页面上本该显示为 `&lt;` 的文本被渲染成 `<`。
- **修复**：改为单次从左到右扫描，每个实体最多消费一次（与 HTML 解析器一致），未知实体原样保留。
  实现与单测移入 [url_preview/html.rs](../../synapse-services/src/url_preview/html.rs)，父模块用
  `mod html;` 引入（原因见 §2.9）。
- **验证**：新增单测 `entities_are_decoded_exactly_once`（`&amp;lt;` → `&lt;`、`&amp;amp;` → `&amp;`、
  未知实体保留、常规 `&lt;b&gt;` 仍正确）。

### 2.5 文档门禁同步（aspell / 度量真源）

- **现象**：`scripts/quality/preflight.sh` 在两个文档守卫上失败：新报告的 `sqlite` / `libsqlite` / `sys`
  不在 `.aspell.ignore.txt`；`synapse-services` 改动的 +41 行使
  `docs/synapse-rust-vs-synapse-comparison.md` 的代码规模行过期（539,658 → 实测值；本轮全部改动落地后为 539,784）。
- **修复**：按脚本自带命令写入 ignore 词表；用 `check_doc_metrics.py --print` 取真值后更新内联数字
  （不手算）。
- **验证**：`bash scripts/quality/preflight.sh` → exit 0（§6.2）。

### 2.6 工作区既有改动（上一任务，非本轮引入）

`Cargo.toml` / `synapse-web/Cargo.toml` / `Cargo.lock` 的 tower-http feature 裁剪（去掉未使用的
`fs` / `compression-*` 等），以及 `docs/synapse-rust/ROUTE_CONTRACT.md` 的自动生成日期漂移。
本轮在它们之上继续工作，未做回退。

### 2.7 路由派生表的 SDK 车道 fixture 漂移（`sdk_all_profile_matches_fixture` 失败）

- **现象**：`--all-features` 下
  `ALL profile entry count mismatch left: 984, right: 970`（`derived_routes.rs` 的 fixture 测试）。
- **根因**：P4-2 把 `cas-sso` 从 `all-extensions` 移除，SDK 出货面是 **970** 条；但派生表描述的是
  "编译器能看到的全部注册面"，`--all-features` 会多编译进 14 条 CAS 路由（源码可见面 **984** 条）。
  测试却拿这张 984 条的表直接与 970 条的 SDK fixture 比较。生成器本身是用 `feats_sdk` 建模的，
  所以 `gen_derived_routes.py --check` 一直是绿的——失败只在 Rust 测试侧。
- **修复**：生成器新增 `out_of_sdk_lane()`，对每条"在 SDK 车道不可见、且不在 SDK 三个 profile 结果集里"
  的行按其原始 `#[cfg]` 生成剔除集合；fixture 测试在比较前按该集合过滤。这样两种构建
  （`--all-features` 与 `--features all-extensions`）都与同一份 970 条 fixture 对齐，而显式
  `--features cas-sso` 仍能正常注册这 14 条路由。
- **验证**：两档 feature 各 3/3 PASS；`python3 scripts/contract/gen_derived_routes.py --check` 绿。
  见 [gen_derived_routes.py](../../scripts/contract/gen_derived_routes.py)、
  [derived_routes.rs](../../synapse-web/src/routes/derived_routes.rs)。

### 2.8 `TEST_DB_ISOLATION=database` 下 pooled-schema 用例误报结构漂移（测试缺陷）

- **现象**：`pooled_schema_can_insert_into_a_reseeded_table` panic：
  `structure drift against template test_template_v2_15f32250456b7077
  (constraint:application_service_statistics_as_id_key, constraint:application_service_statistics_pkey,
  constraint:audit_events_pkey, constraint:background_update_history_pkey,
  constraint:background_update_locks_pkey); schema will be dropped, not pooled`。
- **根因**：该模式下 `acquire_pooled_schema()` 走 `db_isolation::prepare_pool`（**整库克隆**），
  连接上的 `current_schema()` 是 `public`；用例随后仍调用
  `truncate_and_reseed_schema(base_url, "public", <模板 schema>)`，比较的是**基础库**里空的
  `public` 与 221 张表的模板，必然是全量差异；`LIMIT 5` 只截取字母序前 5 条，看起来像"只有几个约束"
  的局部漂移。该模式下每个测试独占一个数据库，根本不存在"复用 schema / 归还前重置"这条路径。
- **修复**：用例开头在 `db_isolation::enabled()` 时跳过并打印原因（与"`TEST_DATABASE_URL` 未设则跳过"
  同一口径，避免把环境前提报成代码缺陷）。
- **验证**：`TEST_DB_ISOLATION=database` 下单跑 PASS（触发跳过）；schema 隔离下仍真实执行并 PASS
  （53.7 s，含模板克隆）。见
  [pooled_schema_reseed_tests.rs](../../synapse-test-utils/src/pooled_schema_reseed_tests.rs)。

> 排查提示：本机同时存在 5432（deploy 栈）与 55432（测试容器）两个 PostgreSQL，测试实际走
> `TEST_DATABASE_URL`（本机为 55432）。本次曾误在 5432 上核对模板，得到"模板不存在"的假象；
> 结论以 55432 为准。

### 2.9 文件大小棘轮的处置：拆分而非抬高上限

- **现象**：`git commit` 被 pre-commit 的 `file_size_ratchet` 拦下：
  `synapse-services/src/url_preview.rs: 607 -> 648`、`synapse-test-utils/src/lib.rs: 2786 -> 2799`。
- **根因**：两个文件都在基线的上限以内（"已登记的超限文件"），本轮功能改动使它们**增长**，而该棘轮
  是单向的——只允许缩小，不允许任何增长。
- **处置**：不修改基线放宽上限（否则棘轮失去意义），改为**物理拆分**：
  - `url_preview.rs`：`title_tag` / `decode_entities` 及其单测移入 `url_preview/html.rs`，
    父文件 648 → **579**（跌破 600 阈值，自动从基线移除）；
  - `synapse-test-utils/src/lib.rs`：`pooled_schema_reseed_tests` 模块整体移入同名独立文件
    （该 crate 已有 `db_schema_pool_tests` 的同款先例），父文件 2799 → **2724**。
- **副作用**：`check_file_size_ratchet.py` 在门禁模式会就地收紧基线，本轮自动重写
  `scripts/ci/file_size_baseline`（`2786 -> 2724`，并删除 `url_preview.rs` 一行），该基线更新随本 commit 一起提交。
- **验证**：`python3 scripts/ci/check_file_size_ratchet.py` exit 0。

> 排查提示：本机同时存在 5432（deploy 栈）与 55432（测试容器）两个 PostgreSQL，测试实际走
> `TEST_DATABASE_URL`（本机为 55432）。本次曾误在 5432 上核对模板，得到"模板不存在"的假象；
> 结论以 55432 为准。

## 3. 静态检查与仓库守卫

| 守卫 | 结果 |
|------|------|
| `check_deny_unknown_fields_ratchet.py` | OK（183 / 57，与基线一致） |
| `check_trait_ratchet.py` | OK（TOTAL=77 / STORE_API=33） |
| `check_sleep_ratchet.py` | OK |
| `check_rand_rng_ratchet.sh` | OK |
| `check_file_size_ratchet.py` | 见 §6.2（preflight 结果）、§2.9（拆分处置） |
| `cargo fmt` / `clippy` 两档 | OK（§1） |

## 4. 安全专项结论

| 检查项 | 结论 | 证据 / 位置 |
|--------|------|-------------|
| SQL 注入 | **无**。动态 SQL 仅从静态常量中选择片段，所有值走 `.bind()`；`format!` 拼 SQL 只出现在测试隔离夹具（schema/表名来自固定常量或生成器），生产代码为零 | `synapse-storage/src/event/pagination.rs`、`pruning.rs`、`server_notification/repository.rs` |
| 鉴权覆盖 | **无缺失**。客户端主路由走 `auth_middleware`；`/_synapse/admin` 走管理员鉴权 + 403 审计；代理路由（MSC4512）强制认证并替换 `Authorization`、剥离 hop-by-hop 头 | [auth.rs](../../synapse-web/src/middleware/auth.rs)、`msc4512_proxy.rs` |
| 敏感信息泄露 | **无**。请求日志只记 path（不记 query/body）；URL 预览的日志只保留 host + 截断 path，query 丢弃；错误响应统一 `errcode`/`error` 结构，不回显内部细节 | [router.rs](../../src/server/router.rs)、`url_preview::loggable_url` |
| 依赖组件漏洞 | 1 项不可达 advisory，已登记（§2.1）；`cargo deny` 策略全绿 | `.cargo/audit.toml`、`deny.toml` |
| 加密 / 配置 | **无弱默认**。JWT 校验完整（签名/过期/撤销）；管理注册用 HMAC-SHA256 且 `verify_slice` 常数时间比较；部署配置禁止服务端持有 megolm 密钥（`scripts/check_deploy_privacy.sh` 守）；dev 模式 CORS 放开仅限 loopback + 明文 HTTP | `synapse-services/src/auth/token.rs`、`admin_registration.rs`、`check_deploy_privacy.sh` |
| SSRF | **防护完整**：scheme 白名单、IP 黑名单、DNS pinning、每跳重定向复检、响应体大小上限、`url_preview_enabled` 总开关 | `synapse-services/src/url_preview.rs` |
| 401 错误码边界 | 由 `check_unauthorized_errcode.py` 静态守住（`M_UNAUTHORIZED` 仅限非 access-token 凭据） | `scripts/ci/unauthorized_errcode_allowlist.txt` |

## 5. 代码质量专项

已处理的：

1. **`url_preview` 实体解码**（§2.4）：可读性 + 正确性同时改善，函数契约写进文档注释。
2. **`deny.toml` 死配置清理**（§2.2）：配置噪声是"看起来有防护、其实没有"的典型形态。
3. 基线文件补写"为什么变"的理由块，避免下一次维护者把棘轮当成可以随手刷新的装饰。

评估后**未改动**的（附理由）：

| 候选 | 结论 | 理由 |
|------|------|------|
| 6 个成员 crate 补 `[lints] workspace = true` | ✅ 已完成（2026-12-10 核验） | 上一轮暂缓的顾虑（测试模块大量 `unwrap/expect` 会让 CI 变红）已由文件级 `#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]` 解决：9 个成员 crate 现已全部 `[lints] workspace = true`（`[workspace.lints.clippy]` 对三项 `deny`），`scripts/ci/check_clippy.sh all` 无告警 |
| `.clippy.toml` 的 pedantic 阈值 | 保持现状 | 注释已说明：未启用 `pedantic` 组，阈值不生效；其中 `too-many-lines` 由 `check_file_size_ratchet.py` 独立执行（两处数值需同步） |

## 6. 回归验证

> 环境：本机测试容器 PostgreSQL `127.0.0.1:55432`（由 `TEST_DATABASE_URL` 指定）+ 本地 Redis；
> `E2EE_INTEROP=1`、`SQLX_OFFLINE=true`。所有数据库测试互斥执行（`nextest` 共享锁 + `--test-threads 4`），
> 未与其它 worktree 的测试并发。

### 6.1 测试车道

| 车道 | 命令 | 结果 |
|------|------|------|
| 单元 | `cargo nextest run --test unit --all-features --test-threads 4 --no-fail-fast` | **2063 run: 2063 passed, 2 skipped**（107.7 s） |
| 集成 | `env -u TEST_DB_TEMPLATE_SCHEMA TEST_DB_ISOLATION=database cargo nextest run --test integration --all-features --test-threads 4 --no-fail-fast` | **1815 run: 1815 passed, 0 skipped**（533.4 s） |
| lib（workspace） | `env -u TEST_DB_TEMPLATE_SCHEMA -u TEST_DB_ISOLATION cargo nextest run --workspace --all-features --lib --test-threads 4 --no-fail-fast` | **7250 run: 7250 passed, 3 skipped**（3672.2 s，4 slow） |
| e2e | `env -u TEST_DB_TEMPLATE_SCHEMA -u TEST_DB_ISOLATION cargo nextest run --test e2e --all-features --test-threads 4` | **20 run: 20 passed, 7 skipped** |
| `url_preview` 单测 | `cargo nextest run -p synapse-services --lib --features test-utils -E 'test(url_preview)' --test-threads 1` | **18/18 passed**（含移入 `url_preview::html` 的解码用例） |
| pooled-schema 单测（schema 隔离） | `env -u TEST_DB_TEMPLATE_SCHEMA -u TEST_DB_ISOLATION cargo nextest run -p synapse-test-utils --lib -E 'test(pooled_schema_reseed)' --test-threads 1` | **PASS**（真实执行克隆 + 重置；耗时随模板缓存 11.9 s / 53.7 s 波动） |
| pooled-schema 单测（整库隔离） | 同上 + `TEST_DB_ISOLATION=database` | **PASS**（按 §2.8 的设计跳过） |
| 路由派生表 | `python3 scripts/contract/gen_derived_routes.py --check` | `986 rows`，`--check OK`（984 条源码可见 / 970 条 SDK 出货） |

### 6.2 静态检查与守卫

| 命令 | 结果 |
|------|------|
| `cargo fmt --all -- --check` | exit 0 |
| `cargo clippy --workspace --all-targets --features test-utils --locked -- -D warnings` | exit 0（45.4 s） |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | exit 0（53.8 s） |
| `cargo machete` | 无未使用依赖 |
| `cargo deny check bans licenses sources` | 通过（仅 1 条已取证忽略的 advisory） |
| `python3 scripts/ci/check_doc_metrics.py` | OK（16 项块 / 41 处内联；测试文件 319 = 137/171/3/5） |
| `bash scripts/quality/preflight.sh` | exit 0（快档全绿；clippy/慢档由 CI 覆盖） |

### 6.3 关于"失败"的甄别

本轮排查中先后出现过 4 条红色信号，全部定性完毕：

1. `sdk_all_profile_matches_fixture`：真实缺陷（§2.7），已修复。
2. `pooled_schema_can_insert_into_a_reseeded_table`：整库隔离模式下的测试前提错误（§2.8），已修复。
3. `synapse-storage --lib -E 'test(worker::db_tests)'` 偶发失败：**并发假失败**——与另一个测试进程争用同一批
   模板 schema（互删）；串行重跑 45/45 PASS。
4. 本机同时有两个 PostgreSQL（5432 deploy 栈 / 55432 测试容器），最初在 5432 上核对模板得到"模板不存在"，
   属**查错实例**；以 `TEST_DATABASE_URL` 指向的 55432 复核后结论成立。
5. 提交后首轮全量集成测试中 2 条用例失败
   （`test_search_rooms_contract_hides_private_rooms_from_outsiders`、
   `test_set_deactivation_status_batch_is_symmetric_for_reactivation`）：报错均在整库克隆后连接新库时出现
   `unknown message type '\0'`（sqlx 读到非 PostgreSQL 协议字节），属连接层瞬态错误。两条单跑均 PASS，
   整车道重跑 **1815/1815 全绿**，定性为**环境抖动**而非代码缺陷；按 `.config/nextest.toml` 的既有策略
   （`retries = 0`、`flaky-result = "fail"`，CI 曾因重试掩盖 11 个真实克隆失败而收回重试）不加重试掩盖。

另外：`CI=true` 由 IDE 注入，未设 `E2EE_INTEROP=1` 时 3 条 interop 用例会失败——这是"禁止静默跳过"的门禁设计，
不是回归（见 §7）。

### 6.4 提交后全量复验（2026-11-23）

在 `b7dde213` 之上重跑四条车道，共 **11,148 个用例**：unit 2063 / integration 1815 /
lib（workspace）7250 / e2e 20，全部通过（跳过 12 条均为环境门控）。无源码改动需要提交。

随后以 `bash docker/deploy/deploy.sh --all` 重新部署：exit 0，26 个步骤全过——健康检查与 API 基础接口
（`server_holds_room_keys=false`）、`https://matrix.test` 与 `/health` HTTPS 验证、数据库版本一致性
（canonical=1 / 失败=0）、日志告警分析（无 ERROR / 无未知 WARNING）、监控栈启动；
`synapse-app` / `synapse-nginx` / `synapse-postgres` / `synapse-redis` 均 `healthy`。

### 6.5 API 响应快照刷新（`probe_responses.py --check`）

部署复验后，preflight 的「API 响应快照新鲜度（P4-5）」报 5 条不一致：
CAS `redirect` / `redirect/callback` 由 `400` 变 `404`，两个 `/versions` 端点的响应结构变化。定性如下：

- **CAS 404 是当前真相**：`4f490b03`（P4-2）把 `cas-sso` 从 `all-extensions` 移除，但同一次提交重采快照时
  连接的是**旧镜像**（仍带 CAS），因此存档停在 `400`。按 HEAD 重新构建部署后这 14 条路由不再注册，
  返回 `404` 正确，属基线过期而非回归。
- **`/versions` 是能力新增**：`unstable_features` 自上次采集后新增 `org.matrix.msc3245.voice`、
  `org.matrix.msc3983.thread` 等键（与源码 `capability_governance/versions.rs` 一致）；`org.matrix.msc4140`
  由 `true` 变 `false`，因为它由配置 `msc4140_capability()` 决定，当前部署配置未启用。

处置：用 `python3 scripts/api_test/probe_responses.py` 重采（`51 probed: 7×2xx / 44×4xx / 0 error`），
`--check` 复验 `OK: 51 条路由一致`；`docs/openapi/client.yaml` 无差异。重采保持**匿名口径**
（`config.yaml` 的 `test2` 在部署库中不存在，登录 403）：若带 token 重采，38 条鉴权端点会由 `401` 变
`200`，那是语义漂移而不是本门禁要守的响应形状。

## 7. 待跟进事项

| 优先级 | 事项 | 说明 |
|--------|------|------|
| P2 | 6 个成员 crate 的 lint 继承 | ✅ 2026-12-10 已核验：见 §5；9 个成员 crate 均已 `[lints] workspace = true`，测试模块以文件级 `#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]` 豁免，`scripts/ci/check_clippy.sh all` 无告警 |
| P2 | `sqlx` sqlite feature 链路 | 若上游发布 `sqlx-sqlite` 使用 `libsqlite3-sys ≥ 0.39` 的版本，可彻底消除 RUSTSEC-2026-0459 的登记（当前 Review-by 2026-12-31） |
| P2 | `cargo audit` 默认库目录损坏 | ✅ 2026-12-07 已本地重建：`~/.cargo/advisory-db` 恢复为 git 工作树，加载 1617 条 advisory，`cargo audit` exit 0 |
| P3 | `E2EE_INTEROP` 的本地体验 | ✅ 2026-12-07 核对：`TESTING.md` 本地命令示例已显式带 `E2EE_INTEROP=1`，并说明 `CI=true` 下未设会导致 3 条 interop 用例失败 |
| P3 | 全量测试耗时 | 全量约 9 小时（`TESTING.md`），本地只跑 lib + unit + integration 关键路径；e2e / performance 建议留在 CI |
| P3 | `deny.toml` 的 Windows 重复版本提示 | ✅ 2026-12-07 已在 `[bans]` 补注释：多版本仅出现在 Windows 目标，`multiple-versions = "warn"` 只告警不阻断，不新增 skip |
| P3 | 快照门禁的采集口径 | ✅ 2026-12-07 已实现：`probe_responses.py --anonymous` 对 `--record` 与 `--check` 均生效，重采失败提示也改为带 `--anonymous`（见 §6.5） |

## 8. 后续质量提升建议

1. **把"守卫为什么变"写进基线**：本轮两个棘轮都是"结构确实变了"，但基线文件此前没有理由块。
   建议同类基线统一采用"日期 + 变化 + 证据（commit/符号）"的三行格式。
2. **依赖漏洞的取证模板化**：本次 RUSTSEC-2026-0459 的处置是可复用模板——
   `cargo tree -i <crate> --workspace --all-features` 证明不可达 + 到期日 + 守卫三条件。
   建议在 `.cargo/audit.toml` 顶部写明这个模板，降低下一条 advisory 的处置成本。
3. **测试与生产 lint 口径分离**：若要推进全 workspace lint 继承，先引入
   `clippy.toml` 的 `allow-unwrap-in-tests = true`（需 clippy ≥ 1.84），再逐 crate 打开，
   避免一次性大规模 `#[allow]`。
4. **审查报告入库即索引**：本报告已登记到 `docs/audit/INDEX.md`，后续同类报告沿用该入口。

## 9. 附录：本轮工作区改动

| 文件 | 改动 |
|------|------|
| `.cargo/audit.toml` | 新增 RUSTSEC-2026-0459 证据注释与 ignore 项 |
| `deny.toml` | 同步 ignore；删除 8 条失效 `[bans].skip` |
| `scripts/ci/deny_unknown_fields_baseline` | 按已确认的结构变化重算（183 / 57） |
| `scripts/ci/trait_count_baseline` | TOTAL 76→77 + 理由块 |
| `synapse-services/src/url_preview.rs` | 实体解码改单次扫描；`title_tag` / `decode_entities` 与单测移入 `url_preview/html.rs`（§2.9） |
| `synapse-services/src/url_preview/html.rs` | 新增：HTML 取标题与实体解码（单次扫描）+ 单测 |
| `scripts/api_test/response_schemas.json` | 按 HEAD 部署重采（CAS 404 / `/versions` 新能力，§6.5） |
| `scripts/ci/file_size_baseline` | 棘轮就地收紧（`2786 -> 2724`，删除 `url_preview.rs` 条目） |
| `scripts/contract/gen_derived_routes.py` | 新增 `out_of_sdk_lane()`：按原始 `#[cfg]` 剔除 14 条 SDK 车道外的 CAS 路由 |
| `synapse-web/src/routes/derived_routes.rs` | 生成器重生成（新增剔除函数 + fixture 测试按集合过滤） |
| `synapse-test-utils/src/lib.rs` | `pooled_schema_reseed_tests` 移出为独立文件（§2.9）；用例在 `TEST_DB_ISOLATION=database` 下跳过 |
| `synapse-test-utils/src/pooled_schema_reseed_tests.rs` | 新增：pooled-schema 重置回归测试（含整库隔离跳过） |
| `.aspell.ignore.txt` | 补 `libsqlite` / `sqlite` / `sys`（按脚本给出的命令写入并排序） |
| `docs/synapse-rust-vs-synapse-comparison.md` | 代码规模行同步为 `check_doc_metrics.py --print` 的真值 |
| `docs/audit/FULL_REVIEW_OPTIMIZATION_2026-11-22.md` | 本报告 |
| `docs/audit/INDEX.md` | 登记本报告 |
| （既有，上一任务）`Cargo.toml`、`synapse-web/Cargo.toml`、`Cargo.lock`、`docs/synapse-rust/ROUTE_CONTRACT.md` | tower-http feature 裁剪 / 生成日期漂移 |
