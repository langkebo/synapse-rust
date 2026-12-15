# ADR：ARCH-04 归档 S3 客户端选型（2026-12-15）

> **状态**：已采纳（Accepted）
> **关联**：[`ARCH04_EVENTS_ARCHIVE_FOLLOWUP_RECOMMENDATIONS_2026-12-15.md`](ARCH04_EVENTS_ARCHIVE_FOLLOWUP_RECOMMENDATIONS_2026-12-15.md) §1（F1）
> **落点**：
> [`s3_sink.rs`](../../synapse-services/src/event_archive_service/s3_sink.rs)、
> [`s3_sink/s3_http.rs`](../../synapse-services/src/event_archive_service/s3_sink/s3_http.rs)、
> [`retention.rs`](../../synapse-common/src/config/retention.rs)

---

## 1. 背景

ARCH-04 首期归档只实现了 `LocalDirSink`（本地目录，临时文件 + fsync + rename）。
F1 要新增 S3/MinIO 后端，需要选择 S3 客户端实现方式。仓库当时没有对象存储 SDK 依赖，
可选方案有三类：

1. `object_store` crate（Apache Arrow 生态，统一 local/S3/GCS/Azure 接口）；
2. `aws-sdk-s3`（AWS 官方 Rust SDK，功能完整）；
3. 复用现有 `reqwest` + `hmac` + `sha2` 自建最小 S3 SigV4 客户端。

仓库约束：新增依赖需过依赖分裂 / 重复率 / 离线构建与 `Cargo.lock` 锁文件门禁；
归档只用到对象 `put` / `get` / `head` / `delete`，不需要对象存储全量能力。

---

## 2. 方案对比

| 维度 | `object_store` | `aws-sdk-s3` | 自建最小客户端（已采纳） |
|---|---|---|---|
| 新增依赖面 | 中：引入 `object_store` 及 `reqwest`/`bytes`/`url` 等传递依赖 | 大：`aws-sdk-s3` + `aws-smithy-*` + `aws-config` 等数十个 crate | 零：复用工作区已有 `reqwest`、`hmac`、`sha2`、`chrono`、`url`、`serde` |
| 编译 / 锁文件影响 | 增加构建时间与 `Cargo.lock` 条目 | 显著增加构建时间与锁文件条目 | 无新增依赖，离线构建与门禁零扰动 |
| 能力覆盖 | S3/MinIO + 本地统一抽象；S3 侧高级特性有限 | SigV4、STS、预签名、分片、重试、SSE、凭据链齐全 | 覆盖归档所需子集：SigV4、单 PUT + multipart、GET/HEAD/DELETE、SSE-S3/KMS、超时、指数退避重试、TLS 校验、环境变量 / ECS / EC2 IMDSv2 凭据 |
| 与 ARCH-04 抽象契合度 | `object_store` 自带 `ObjectStore` trait，与现有 `ArchiveSink` 重叠，需要包装适配 | 同样需要包装适配，且 API 面更大 | 直接实现现有 `ArchiveSink`（补 `delete` / `head`），不引入第二套抽象 |
| 维护与审计成本 | 依赖上游版本节奏与安全公告 | 依赖上游版本节奏与安全公告 | 代码量小且集中（`s3_sink.rs` + `s3_http.rs`），门禁与审查可见；后续如需 STS 等能力可再评估切换 |
| 风险 | 版本升级、MSRV、行为变化 | 依赖树重、版本升级与编译成本高 | 需自行维护签名与协议细节；通过单元测试 + wiremock + 真实数据库链路测试覆盖 |

### 2.1 为什么不选 `object_store`

`object_store` 的价值在于多后端统一抽象，但 ARCH-04 已有自己的 `ArchiveSink` 边界，
直接实现该 trait 更贴合「只扩 sink，不动服务编排」。同时它仍会引入一批新依赖并改变
`Cargo.lock`，对当前以离线构建与棘轮门禁为主的仓库收益不足。

### 2.2 为什么不选 `aws-sdk-s3`

`aws-sdk-s3` 能力最全，但对本任务过重：依赖树、编译时间与锁文件扰动明显，
且归档路径只需要四个对象操作。未来若需要 STS `AssumeRole`、预签名 URL、
跨账号桶或 S3 专有高级特性，可在本 ADR 基础上重新评估切换。

### 2.3 为什么自建可行

- 签名算法固定：AWS Signature Version 4，HMAC-SHA256 链已由现有 `hmac` / `sha2` 提供；
- 协议面小：单 PUT、multipart（create / upload part / complete / abort）、GET、HEAD、DELETE；
- 与配置/存储层解耦：`S3Sink` 实现 `ArchiveSink`，key 与校验语义不变；
- 可测试：`wiremock` 覆盖协议头、重试、超时、分片、故障注入与篡改回读，
  另有真实数据库链路测试验证 `exported → deleted` 与失败不删 `events`。

---

## 3. 决策

采用**自建最小 S3 客户端**：在 `synapse-services/src/event_archive_service/s3_sink.rs`
及其子模块 `s3_sink/s3_http.rs` 内实现，不新增 `Cargo.toml` 依赖。

### 3.1 能力范围

- **寻址**：AWS 默认 `https://s3.{region}.amazonaws.com`（中国区 `amazonaws.com.cn`），
  默认 virtual-host；`force_path_style = true` 时使用 `/{bucket}` 路径风格。
  自定义 endpoint 支持 path-style 与 virtual-host，IP / IPv6 端点必须开启 `force_path_style`。
- **prefix**：`archive.s3.prefix` 仅拼接到底层存储路径，不修改 manifest 的 `object_key`，
  保持 `{room_id}/{cutoff_ts}-{manifest_id}.ndjson.zst` 语义。
- **加密**：`server_side_encryption` 支持 `AES256`（默认）、`KMS`（要求 `kms_key_id`）、`none`。
- **传输**：单 PUT；超过 `multipart_threshold_bytes`（默认 8 MiB）走 multipart，
  分片大小 `multipart_part_size_bytes`（默认 8 MiB）；multipart 失败 best-effort abort。
- **可靠性**：单请求超时 `request_timeout_secs`（默认 30s）；可重试失败
  （连接/超时、HTTP 408/429/5xx）按指数退避重试 `max_retries` 次（默认 3，总尝试 1+3）；
  其他 4xx、签名或配置错误不重试。保持 TLS 证书校验，不跟随重定向。
- **凭据**：仅从环境变量（`AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` /
  `AWS_SESSION_TOKEN`，回退 `MINIO_ROOT_USER` / `MINIO_ROOT_PASSWORD`、
  `MINIO_ACCESS_KEY` / `MINIO_SECRET_KEY`）或云实例角色（ECS 凭据 URI、
  EC2 IMDSv2）懒解析，**禁止写入 YAML**。
- **失败语义**：`put` 失败不推进 manifest 到 `exported`；`get` 回读校验默认强制；
  `put` 成功但回读校验失败时 best-effort `delete` 清理残留对象，清理失败只告警，
  仍返回原验证错误且不删除 `events` 行。

### 3.2 明确不支持（当前范围）

- STS `AssumeRole` / WebIdentity / IRSA 等复杂凭据链（可按需后续扩展）；
- 预签名 URL、桶策略 / 版本控制 / 对象锁 / 生命周期管理（由部署侧配置桶能力）；
- 流式分块上传协议（`aws-chunked` / `STREAMING-AWS4-HMAC-SHA256-PAYLOAD`）；
- 分片并发上传（当前顺序上传分片；`multipart_part_size_bytes` 控制内存峰值）；
- 多部分拷贝、条件请求（`If-Match` 等）。

---

## 4. 安全与运维说明

- 配置中的 S3 字段被 `synapse-common` 校验与 `wiring/admin.rs` 接线；
  `backend = s3` 但配置非法（缺 bucket、KMS 缺 key、阈值非法等）时构造
  `UnavailableSink` fail-closed，归档写入失败并保留 `events`，不会静默回退本地。
- 凭据不出现在配置、日志或 manifest 中；SigV4 请求头只包含访问密钥 ID 与签名。
- 建议生产桶开启版本控制或对象锁并配置生命周期策略；归档对象保留期限与清理责任由运维侧明确。
- 回滚：把 `retention.archive.backend` 改回 `local` 即可恢复本地目录写入，旧对象不自动迁移；
  如需搬迁，按 manifest 逐条 `put` 后校验，不要直接 `mv` 后改库。

---

## 5. 验证记录

- `s3_sink` 单元测试（wiremock）：SigV4 头、SSE 模式、session token、put/get/head/delete、
  5xx 重试成功与耗尽、4xx 不重试、超时边界、multipart 往返与失败 abort、endpoint/prefix 校验、
  凭据环境变量解析、XML 辅助函数。
- 数据库链路测试（`s3_sink/interop_tests.rs`）：导出 → 回读校验 → 删除 → manifest `deleted`；
  `put` 连续 5xx / 超时、`get` 篡改校验失败并清理残留、清理 `delete` 失败保留原验证错误，
  以上失败均不删除 `events` 行。
- 既有本地后端回归：`event_archive_service` 全套测试、`api_room_retention_tests` 通过。
- 恢复演练脚本 `scripts/ops/archive_restore_drill.sh --backend s3` 在本地 mock S3 上
  实测恢复行数与 sha256 校验通过（见 [`DB_RESTORE_DRILL.md`](../runbook/DB_RESTORE_DRILL.md) §7.5）。
