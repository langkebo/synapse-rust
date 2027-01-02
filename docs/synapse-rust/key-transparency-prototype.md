# Key Transparency 原型与 Notary 查询现状（Top 10 #5）

> 日期：2027-01-02
> 对应方案：[下一代端到端加密、去中心化 IM 演进方案](../next-gen-e2ee-im-plan-2027-01-01.md) §6 #5
> 代码原型：[`synapse-e2ee/src/key_transparency.rs`](../../synapse-e2ee/src/key_transparency.rs)

## 1. 结论

- 本仓库已落地**纯 Rust 的 Key Transparency 验证原型**：RFC 6962 域分离 Merkle 树、Ed25519
  签名树头（STH）、inclusion/consistency proof 校验与 split-view（equivocation）检测，
  配套 7 个单元测试。该模块不涉及自研密码学原语（SHA-256 与 Ed25519 均复用既有 RustCrypto
  依赖），并配套客户端侧 STH 监控器（首次接触固定、回滚/分裂视图/不一致告警），
  但尚未接入 HTTP 路由或数据库存储。
- **notary 查询并非“未实现”**：现有 `/_matrix/key/v2/query`（单服务器、全量查询与批量
  notary 查询）已经支持本地/远端服务器密钥抓取、响应校验、按 IP 限流与批量并发上限，见
  [`synapse-web/src/routes/federation/keys.rs`](../../synapse-web/src/routes/federation/keys.rs)
  与 [`synapse-web/src/routes/federation/keys/notary.rs`](../../synapse-web/src/routes/federation/keys/notary.rs)。
  当前缺口是**透明日志、STH gossip、仲裁与客户端告警**，而不是查询入口本身。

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

哈希与签名口径：

- 叶子：`SHA256(0x00 || leaf_bytes)`，其中 `leaf_bytes` 是 `KeyBinding` 的 JSON 序列化结果；
- 内部节点：`SHA256(0x01 || left || right)`；空树根：`SHA256("")`；
- STH 签名载荷：`b"synapse.keytransparency.sth.v1" || 0x00 || u64_be(len(log_id)) || log_id ||
  u64_be(tree_size) || root_hash(32B) || i64_be(timestamp_ms)`；
- 哈希与签名使用标准 base64，解码兼容带/不带填充。

## 3. 威胁模型与边界

| 威胁 | 原型能力 | 仍需后续实现 |
|---|---|---|
| 恶意服务器隐藏/替换设备密钥 | 客户端可用 inclusion proof + STH 验证绑定确在日志内 | 日志写入与查询 HTTP 端点、客户端缓存与首次接触校验 |
| 分裂视图（对不同用户给不同根） | `detect_split_view` 输出可公开举证证据 | STH gossip / 多见证人（witness）协议与告警 UI |
| 历史重写 | consistency proof 拒绝回滚或分叉 | 客户端持久化上次 STH、后台一致性抽查 |
| 日志服务宕机或拒绝服务 | 验证逻辑离线可运行 | 多日志/仲裁 quorum、缓存与退避策略 |

本原型**不**提供：密钥历史隐私（日志内容对运维可见时需要加密或哈希承诺策略，需单独评审）、
匿名读取、防拒绝服务、持久化存储，以及删除/撤销语义（需在协议层定义 tombstone 与保留策略）。

## 4. 验证与复现

```bash
cargo test -p synapse-e2ee key_transparency
```

当前覆盖：1–9 叶子形状的全部 inclusion proof、1–12 叶子的全部 consistency 组合、篡改
audit path/根哈希/树大小/签名密钥的拒绝、split-view 正反例、越界与非法区间错误，以及
monitor 的首次接触/无变化/推进/分裂视图/回滚/不一致/坏签名与 log_id 错配（共 14 个用例）。

## 5. 后续接线顺序

1. **存储与写入**：新增日志表（append-only，按 `tree_size` 递增）与签名密钥轮换；写入路径
   挂接设备密钥上传/变更。
2. **查询 HTTP 面**：新增 `/_matrix/key/v2/query` 之外的独立命名空间（或 vendor 扩展）返回
   STH、inclusion proof 与 consistency proof，并在路由契约中登记 manifest。
3. **STH gossip 与仲裁**：客户端/见证人定期拉取 STH，比较同尺寸根；冲突时上报 notary 仲裁
   并触发高优先级安全告警指标。
4. **客户端告警路径**：本地缓存上次 STH；首次接触提示；一致性校验失败或 split-view 时阻断
   发送并展示可验证证据。
