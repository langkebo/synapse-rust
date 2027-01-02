# Key Transparency 原型与 Notary 查询现状（Top 10 #5）

> 日期：2027-01-02
> 对应方案：[下一代端到端加密、去中心化 IM 演进方案](../next-gen-e2ee-im-plan-2027-01-01.md) §6 #5
> 代码原型：[`synapse-e2ee/src/key_transparency.rs`](../../synapse-e2ee/src/key_transparency.rs)

## 1. 结论

- 本仓库已落地**纯 Rust 的 Key Transparency 验证原型**：RFC 6962 域分离 Merkle 树、Ed25519
  签名树头（STH）、inclusion/consistency proof 校验与 split-view（equivocation）检测，
  配套 7 个单元测试。该模块不涉及自研密码学原语（SHA-256 与 Ed25519 均复用既有 RustCrypto
  依赖），并配套客户端侧 STH 监控器（首次接触固定、回滚/分裂视图/不一致告警）。
- **存储、HTTP 端点与 gossip 已接线**（2027-01-02）：
  - 存储：[`synapse-storage/src/key_transparency.rs`](../../synapse-storage/src/key_transparency.rs)
    落三张表 `key_transparency_entries` / `key_transparency_heads` /
    `key_transparency_gossip_observations`（DDL 见 `migrations/00000000_unified_schema_v12.sql` 末尾）；
  - 业务与写入：[`synapse-e2ee/src/key_transparency_service.rs`](../../synapse-e2ee/src/key_transparency_service.rs)
    提供 head / key / entry / inclusion / consistency 查询；`key_transparency_device_store.rs`
    以装饰器方式包裹 `DeviceKeyStoreApi`，设备密钥上传成功后追加绑定，追加失败 **fail-closed**
    返回错误（不会静默吞掉日志写入失败）；
  - HTTP：[`synapse-web/src/routes/key_transparency.rs`](../../synapse-web/src/routes/key_transparency.rs)
    提供 6 个公开只读 GET 端点（见 §2.1），禁用时统一 404 `M_NOT_FOUND`；公开白名单登记于
    `scripts/contract/route_auth_public.txt`；
  - gossip：[`synapse-services/src/key_transparency_gossip.rs`](../../synapse-services/src/key_transparency_gossip.rs)
    按 `key_transparency.gossip_interval_secs` 周期拉取 `witness_urls` 的 STH，校验签名与
    `log_id`，同尺寸异根判定 split-view 并写入 `key_transparency_gossip_observations`
    留存证据、同时以 `error` 级日志（target `key_transparency.gossip`）输出供告警接入；
    由 `synapse-services/src/container/assembly.rs` 在
    `witness_urls` 非空时 spawn；每轮刷新 `key_transparency_tree_size` gauge，
    witness 不可达计 `key_transparency_gossip_poll_failures_total`，split-view 仲裁结果计
    `key_transparency_split_view_observations_total` / `..._confirmed_total`；
  - 外部 notary 上报：[`synapse-services/src/key_transparency_notary.rs`](../../synapse-services/src/key_transparency_notary.rs)
    在 split-view 仲裁后构造 `NotarySplitViewReport` JSON，按 `notary_report_urls` 逐个 POST；
    2xx 计 `key_transparency_notary_reports_total`，非 2xx/传输失败计
    `key_transparency_notary_report_errors_total`；同一 `(tree_size, conflicting_root, confirmed)`
    在 `notary_report_cooldown_secs` 内去重；日志对 URL 去除 userinfo/query/fragment；
  - 配置：`key_transparency.{enabled, log_id, signing_key_base64, gossip_interval_secs,
    witness_urls, witness_quorum, gossip_timeout_secs, notary_report_urls, notary_timeout_secs,
    notary_report_cooldown_secs}`，默认 `enabled=false`、`witness_quorum=1`、
    `notary_report_urls=[]`（关闭上报）；开启时缺少/非法 32 字节 Ed25519 seed、重复 witness、
    quorum 超出 witness 数量或为 0、notary URL 非 HTTPS（localhost HTTP 仅用于本地演练）或重复、
    notary 超时/冷却为 0 直接启动失败（fail-closed，不退回临时密钥）。
- **notary 查询并非“未实现”**：现有 `/_matrix/key/v2/query`（单服务器、全量查询与批量
  notary 查询）已经支持本地/远端服务器密钥抓取、响应校验、按 IP 限流与批量并发上限，见
  [`synapse-web/src/routes/federation/keys.rs`](../../synapse-web/src/routes/federation/keys.rs)
  与 [`synapse-web/src/routes/federation/keys/notary.rs`](../../synapse-web/src/routes/federation/keys/notary.rs)。
  当前缺口是**服务器密钥轮换的日志锚点、外部仲裁 quorum 与客户端告警 UI**，而不是查询入口本身。

## 2. 原型 API 与线格式

| 类型 / 函数 | 作用 |
|---|---|
| `KeyBinding` | 上报的 `(user_id, device_id, key_id, public_key)` 绑定，JSON 序列化后做叶子哈希 |
| `KeyTransparencyLog` | 内存追加日志：`append`、`signed_tree_head`、`inclusion_proof`、`consistency_proof` |
| `SignedTreeHead` | `log_id / tree_size / root_hash / timestamp_ms / signature` |
| `InclusionProof` | `leaf_index / tree_size / leaf_hash / audit_path` |
| `ConsistencyProof` | `first_size / second_size / first_root / second_root / proof` |
| `verify_signed_tree_head` | 校验 STH 的 base64 编码、签名字段长度与 Ed25519 签名 |
| `verify_inclusion` | 按 RFC 9162 迭代算法校验叶子存在性与根一致性 |
| `verify_consistency` | 校验旧树是新树前缀（`first_size == 0` 与等长场景单独处理） |
| `detect_split_view` | 同 `log_id`、同 `tree_size` 但根不同即输出 `EquivocationEvidence::SplitView` |
| `KeyTransparencyMonitor`（`key_transparency_monitor.rs`） | 固定最新可信 STH：校验签名/log_id，识别首次接触、无变化、合法推进，并对 split-view、回滚、缺失/不匹配 consistency proof 输出 `KeyTransparencyAlert` |
| `WitnessQuorumStatus` / `KeyTransparencyService::arbitrate_witness_quorum` | 按 `(tree_size, local_root)` 聚合冲突观察，按冲突根分组并统计**去重后的独立 witness 来源**；达到 `witness_quorum` 才标记 `confirmed=true`，供 gossip 告警与客户端告警 UI 使用 |

哈希与签名口径：

- 叶子：`SHA256(0x00 || leaf_bytes)`，其中 `leaf_bytes` 是 `KeyBinding` 的 JSON 序列化结果；
- 内部节点：`SHA256(0x01 || left || right)`；空树根：`SHA256("")`；
- STH 签名载荷：`b"synapse.keytransparency.sth.v1" || 0x00 || u64_be(len(log_id)) || log_id ||
  u64_be(tree_size) || root_hash(32B) || i64_be(timestamp_ms)`；
- 哈希与签名使用标准 base64，解码兼容带/不带填充。

### 2.1 已接线的 HTTP 端点（公开只读，无 bearer token）

| 方法与路径 | 返回 |
|---|---|
| `GET /_matrix/vendor/v1/key_transparency/head` | 当前签名树头 `SignedTreeHead` |
| `GET /_matrix/vendor/v1/key_transparency/key` | STH 验签公钥 `KeyTransparencyVerificationKey` |
| `GET /_matrix/vendor/v1/key_transparency/entry/{user_id}/{device_id}` | 最新设备密钥绑定及 inclusion proof（可选 `?key_id=` 精确过滤） |
| `GET /_matrix/vendor/v1/key_transparency/proof/inclusion/{leaf_index}` | 指定叶子的 inclusion proof 与对应 STH |
| `GET /_matrix/vendor/v1/key_transparency/proof/consistency/{first_size}` | 从 `first_size` 到当前树头的 consistency proof |
| `GET /_matrix/vendor/v1/key_transparency/gossip/status` | 当前树头与 witness quorum 仲裁状态（供客户端轮询告警） |

所有端点受全局 IP 限流保护；`key_transparency.enabled = false` 时统一返回 404 `M_NOT_FOUND`
（不暴露“功能存在但未授权”的差异）。

## 3. 威胁模型与边界

| 威胁 | 已有能力 | 仍需后续实现 |
|---|---|---|
| 恶意服务器隐藏/替换设备密钥 | 设备上传后 append 到持久化日志（失败 fail-closed）；客户端可用 inclusion proof + STH 验证绑定确在日志内 | 客户端缓存与首次接触校验 UI、外部审计/第三方 witness 运营 |
| 分裂视图（对不同用户给不同根） | `detect_split_view` + 周期 witness gossip：同尺寸异根写入 observation 表并 error 日志告警；`arbitrate_witness_quorum` 按冲突根聚合去重 witness，达到 quorum 输出 `SPLIT VIEW CONFIRMED` 告警；Prometheus 指标（poll 失败、split-view 观察/确认、notary 上报成功/失败、本地 tree size）与外部 notary 节流上报已接线；客户端告警 UI 原型见 [`key-transparency-alert-ui-prototype.html`](./key-transparency-alert-ui-prototype.html) | 真实客户端 App 接入与本地持久化、第三方 witness/notary 运营 |
| 历史重写 | consistency proof 拒绝回滚或分叉 | 客户端持久化上次 STH、后台一致性抽查 |
| 日志服务宕机或拒绝服务 | 查询端点受全局限流；gossip 对单个 witness 不可达容错并继续 | 多日志/仲裁 quorum、缓存与退避策略 |

本原型**不**提供：密钥历史隐私（日志内容对运维可见时需要加密或哈希承诺策略，需单独评审）、
匿名读取、防拒绝服务，以及删除/撤销语义（需在协议层定义 tombstone 与保留策略）。
当前日志仅覆盖**设备密钥上传**的 append 路径；跨签名密钥与服务器密钥轮换尚未写入同一日志。

## 4. 验证与复现

```bash
cargo test -p synapse-e2ee key_transparency
```

当前覆盖：1–9 叶子形状的全部 inclusion proof、1–12 叶子的全部 consistency 组合、篡改
audit path/根哈希/树大小/签名密钥的拒绝、split-view 正反例、越界与非法区间错误，以及
monitor 的首次接触/无变化/推进/分裂视图/回滚/不一致/坏签名与 log_id 错配（共 14 个用例）。

接线后的回归入口：

```bash
# 存储 + 业务服务 + 装饰器用例（synapse-storage / synapse-e2ee）
cargo test -p synapse-e2ee --lib key_transparency
cargo test -p synapse-storage --lib key_transparency
# gossip 周期任务与判定单测
cargo test -p synapse-services --lib --features "test-utils,privacy-ext,voice-extended,voip-tracking,beacons,server-notifications" key_transparency_gossip
# 真实 HTTP 端到端 + 设备密钥上传触发 append 的集成测试
cargo test --features "test-utils,privacy-ext,voice-extended,voip-tracking,beacons,server-notifications" --test integration key_transparency
```

集成测试 `tests/integration/api_key_transparency_tests.rs` 覆盖：设备密钥上传后条目可查、
head/key/inclusion/consistency 端点返回可本地验签/验根、禁用时 404、以及去掉装饰器 append
后条目缺失（变异验证靶点）。

## 5. 接线现状与后续

已完成（2027-01-02）：

1. **存储与写入**：`key_transparency_entries`（`(log_id, leaf_index)` 主键、绑定唯一约束、
   32 字节叶子哈希检查）/ `key_transparency_heads` / `key_transparency_gossip_observations`
   三张表；`KeyTransparencyDeviceStore` 以装饰器包住设备密钥上传，append 失败即让上传失败；
2. **查询 HTTP 面**：6 个 `/_matrix/vendor/v1/key_transparency/*` 只读端点，已登记 manifest、
   `ROUTE_HANDLERS.json` 与公开鉴权白名单；
3. **STH gossip**：`key_transparency.gossip_interval_secs` 周期拉取 `witness_urls` 的
   `/_matrix/vendor/v1/key_transparency/head`，同尺寸异根判定 split-view 并持久化证据 +
   error 日志；
4. **witness quorum 仲裁（2027-01-02 续）**：新增 `key_transparency.witness_quorum`
   （默认 1，校验重复 witness 与 quorum 上限）与
   `KeyTransparencyService::arbitrate_witness_quorum`，按冲突根聚合去重 witness 来源；
   达到 quorum 后 gossip 输出 `KEY TRANSPARENCY SPLIT VIEW CONFIRMED BY WITNESS QUORUM`
   error 日志，未达到时输出 warn；服务层与集成测试覆盖“重复观察不叠加 quorum”；
5. **客户端告警 UI 原型（2027-01-02 续）**：
   [`key-transparency-alert-ui-prototype.html`](./key-transparency-alert-ui-prototype.html)
   覆盖正常验证、首次接触、split-view quorum 确认、树头回滚四态，使用内联 CSS/JS/SVG，
   展示本地/远端根对比、去重 witness 仲裁进度、证据导出与阻断发送状态（未接入真实客户端）；
6. **Prometheus 指标与外部 notary 上报（2027-01-02 续）**：
   `ServerMetrics` 注册 5 个 Key Transparency Counter 与 1 个 tree size Gauge
   （`key_transparency_gossip_poll_failures_total`、`key_transparency_split_view_observations_total`、
   `key_transparency_split_view_confirmed_total`、`key_transparency_notary_reports_total`、
   `key_transparency_notary_report_errors_total`、`key_transparency_tree_size`），gossip worker
   在每轮 poll 与仲裁路径写指标；新增 `key_transparency_notary.rs` 将仲裁后的 split-view 证据
   JSON POST 到配置的完整 HTTPS URL（localhost HTTP 允许用于演练），成功/失败更新指标并输出
   脱敏日志；`notary_report_cooldown_secs` 内相同冲突去重，配置在 `enabled=true` 时 fail-closed
   校验 URL/超时/冷却；单元测试覆盖配置校验、节流去重、URL 脱敏与 wiremock 2xx/5xx 上报。

后续（未纳入本轮）：

1. 将告警 UI 接入真实客户端（Tauri/移动端）并落地本地 STH 持久化、首次接触确认、
   验签失败/回滚/split-view 时阻断发送的真实链路（当前为可交互原型）；
2. 运营真实第三方 witness/notary 端点并演练 quorum 确认到外部上报的端到端链路
   （客户端已可通过 `GET /_matrix/vendor/v1/key_transparency/gossip/status` 轮询）；
3. 将服务器密钥轮换、cross-signing key 变更纳入同一日志，并定义撤销/墓碑与保留策略；
4. 评估日志条目的隐私增强（哈希承诺/加密分片）与日志扩容性能。
