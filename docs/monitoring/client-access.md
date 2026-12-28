# 客户端访问控制监控与告警口径

适用版本：`client_access` 中间件启用（`audit` / `app_only`）。当前参考部署已按 `matrix_open → audit → app_only` 灰度路线切换为 `app_only`，并启用 `require_attestation` / `attestation_verifier_mode`（参考默认 `development` 契约 stub，生产切 `production` 指向真实 Play Integrity / DeviceCheck 验证器）/ `mtls_mode`（参考默认 `optional`，证书分发完成后切 `required`）/ `require_origin`；`matrix_open` 或 `audit` 回退时相关强制拒绝指标与告警行为按模式区分。`optional` 下证书缺失放行、证书无效返回 `mtls_invalid`；`required` 下缺失返回 `mtls_required`。

## 指标来源

指标注册于 `synapse-common/src/server_metrics.rs`：

| 指标 | 类型 | 标签 | 埋点位置 |
|---|---|---|---|
| `client_access_rejections_total` | counter | `mode`（`audit`/`app_only`）、`reason`（错误码或拒绝原因） | `synapse-web/src/middleware/client_access/mod.rs` 每次拒绝/审计记录 |
| `client_access_proof_verification_duration_ms` | histogram | 无（`_bucket/_sum/_count`） | 中间件完成 Proof 校验后记录耗时（毫秒） |
| `client_access_active_installations` | gauge | 无 | `src/server/startup_tasks.rs` 周期统计 `client_installations` 活跃数（仅启用中间件时刷新） |
| `client_access_attestation_verifier_calls_total` | counter | 无 | `synapse-services/src/client_access/attestation.rs` 实际调用外部验证服务次数 |
| `client_access_attestation_cache_hits_total` | counter | 无 | 应用证明验证结果短期缓存命中次数（缓存键绑定 Proof nonce） |
| `client_access_attestation_failures_total` | counter | `reason`（`missing`/`rejected`/`missing_verdict`/`nonce_mismatch`/`package_mismatch`/`expired`/`network`/`upstream_status`/`response_too_large`/`invalid_json`/`read_failed`） | 应用证明校验失败/验证服务不可用原因 |
| `client_access_binding_conflicts_total` | counter | `reason`（`anonymous_key_conflict`/`anonymous_install_conflict`/`token_binding_mismatch`/`missing_installation`/`installation_mismatch`/`missing_binding`/`upsert_conflict`） | Token/安装绑定冲突分类统计 |
| `client_access_key_backing_reports_total` | counter | `backing`（`hardware`/`software`/`unknown`） | 登录/refresh 重绑时客户端 `X-Tjg-Key-Backing` 上报 |
| `client_access_old_kid_bindings` | gauge | 无 | `token_client_bindings.signing_kid` 不在当前 `token_signing` 密钥环内的残留绑定数（启动对账与清理任务刷新） |
| `client_access_binding_cleanup_deleted_total` | counter | 无 | `src/server/client_access_tasks.rs` 过期绑定清理删除数量 |
| `client_access_binding_cleanup_failures_total` | counter | 无 | `src/server/client_access_tasks.rs` 过期绑定清理失败次数 |
| `client_access_key_rotations_total` | counter | `kind`（`normal`/`emergency`） | `src/server/client_access_tasks.rs` `token_signing` 密钥轮换对账 |

`reason` 取值：

- 协议错误码：`M_CLIENT_PROOF_REQUIRED`、`M_CLIENT_PROOF_REPLAY`、`M_CLIENT_FORBIDDEN`、`M_CLIENT_REVOKED`、`M_CLIENT_ATTESTATION_REQUIRED`、`M_CLIENT_ATTESTATION_UNAVAILABLE`、`M_CLIENT_BINDING_MISMATCH`
- 中间件本地拒绝原因：`mtls_required`、`mtls_invalid`、`origin_not_allowed`、`browser_fallback`、`attestation_required`（以中间件实际记录为准）
- `app_only` 下 Redis nonce 存储不可用时 fail-closed 返回 500 `M_UNKNOWN`，同时输出 `Client proof nonce store unavailable; failing closed` 错误日志；`audit` 模式回退本地表并告警。

仪表盘：`docker/deploy/grafana/dashboards/client-access.json`（Grafana uid `client-access`），包含：

1. Proof 拒绝速率（按 `mode`/`reason`）
2. Proof 校验耗时 P50/P95/P99
3. 活跃客户端安装数
4. 近 1 小时拒绝总数（按 `reason`）

## 告警规则与阈值

规则组 `client-access` 位于 `docker/deploy/prometheus/alerting-rules.yml`。语法校验：`python3 scripts/ci/check_prometheus_config.py`。

| 告警 | 表达式要点 | 阈值 / `for` | 严重级 | 含义与处置 |
|---|---|---|---|---|
| `ClientAccessRejectionRateHigh` | `sum(rate(client_access_rejections_total[5m])) / clamp_min(sum(rate(http_requests_total[5m])), 1) > 0.05` | 5% / 5m | warning | 拒绝占比过高。`audit` 模式用于灰度评估，`app_only` 表示真实用户受阻。先按 `reason` 拆解：旧客户端未升级、时钟偏差、设备吊销、mTLS 证书头缺失或 Origin 变更。 |
| `ClientAccessCriticalRejections` | `sum by (mode, reason) (rate(client_access_rejections_total{reason=~"M_CLIENT_PROOF_REQUIRED\|M_CLIENT_BINDING_MISMATCH\|M_CLIENT_REVOKED\|mtls_required\|origin_not_allowed"}[5m])) > 0.2` | 0.2/s / 5m | warning | 关键拒绝持续出现。`M_CLIENT_PROOF_REQUIRED` 激增优先排查客户端升级与时钟；`M_CLIENT_BINDING_MISMATCH`/`M_CLIENT_REVOKED` 对照审计事件 `auth_secrets.token_signing.emergency_rotate` 与管理员吊销记录；`mtls_required` 检查可信网关是否正确透传 `mtls_client_cert_header`；`origin_not_allowed` 检查 `client_access.allowed_origins`。 |
| `ClientAccessProofVerificationSlow` | `histogram_quantile(0.99, sum(rate(client_access_proof_verification_duration_ms_bucket[5m])) by (le)) > 100` | P99 100ms / 5m | warning | ES256 验签本身为毫秒级；持续偏高通常是 Redis nonce 操作变慢、`client_installations` 缓存频繁回源 PostgreSQL、CPU 饱和，或启用 `require_attestation` 后外部验证服务变慢。 |
| `ClientAccessActiveInstallationsZero` | `max(client_access_active_installations) == 0` | 0 / 15m | warning | 仅启用中间件时该指标存在。持续为 0 说明设备绑定全部过期/被吊销，或登录/刷新未写入绑定。检查过期绑定清理任务日志与最近的吊销/应急轮换审计事件；新部署尚无登录时确认后可静默。 |
| `ClientAccessBindingCleanupFailures` | `increase(client_access_binding_cleanup_failures_total[15m]) > 0` | > 0 / 10m | warning | 过期绑定清理失败。检查 PostgreSQL 可用性、锁等待与 `token binding cleanup failed` 日志；长期失败会导致绑定表膨胀并延长过期 Token 残留窗口。 |
| `ClientAccessKeyRotationEmergency` | `increase(client_access_key_rotations_total{kind="emergency"}[5m]) > 0` | > 0 / 立即 | warning | 发现 `token_signing` 应急轮换并已吊销全部会话/绑定。核对是否为计划操作，并检查 `auth_secrets.token_signing.emergency_rotate` 审计事件。 |
| `ClientAccessAttestationUnavailable` | `sum by (reason) (rate(client_access_attestation_failures_total{reason=~"network\|upstream_status\|response_too_large\|invalid_json\|read_failed"}[5m])) > 0` | > 0 / 2m | warning | 应用证明验证服务临时故障（503 `M_CLIENT_ATTESTATION_UNAVAILABLE`）。检查 verifier 连通性、超时、认证 Token 与响应契约。 |
| `ClientAccessAttestationFailuresHigh` | `sum by (reason) (rate(client_access_attestation_failures_total[5m])) > 0.05` | 0.05/s / 5m | warning | 应用证明持续失败（403 `M_CLIENT_ATTESTATION_REQUIRED` 或 503）；按 `reason` 排查平台策略、包名、nonce/challenge 与客户端版本。 |
| `ClientAccessBindingConflicts` | `sum by (reason) (increase(client_access_binding_conflicts_total[15m])) > 0` | > 0 / 5m | warning | 出现 Token/安装绑定冲突；排查设备身份复制、刷新/吊销后重绑、多账号安装映射异常。 |
| `ClientAccessOldKidBindingsRemain` | `max(client_access_old_kid_bindings) > 0` | > 0 / 30m | warning | 存在已移出密钥环的旧签名 kid 绑定残留；核对移除旧 kid 的启动对账与清理任务。 |
| `ClientAccessSoftwareKeyBacking` | `sum(rate(client_access_key_backing_reports_total{backing="software"}[15m])) > 0` | > 0 / 15m | warning | 客户端设备密钥降级/使用软件 backing；核对 `client_key_backing` 审计日志中的平台与 key_id。 |

## 排障常用查询

```promql
# 各拒绝原因速率
sum by (mode, reason) (rate(client_access_rejections_total[5m]))

# Proof 校验 P99
histogram_quantile(0.99, sum(rate(client_access_proof_verification_duration_ms_bucket[5m])) by (le))

# 活跃安装数（仅启用中间件时有值）
max(client_access_active_installations)

# 应用证明外部调用、缓存命中与失败原因
sum(rate(client_access_attestation_verifier_calls_total[5m]))
sum(rate(client_access_attestation_cache_hits_total[5m]))
sum by (reason) (rate(client_access_attestation_failures_total[5m]))

# 绑定冲突、密钥 backing 与旧 kid 残留
sum by (reason) (increase(client_access_binding_conflicts_total[1h]))
sum by (backing) (rate(client_access_key_backing_reports_total[15m]))
max(client_access_old_kid_bindings)

# 过期绑定清理与密钥轮换
increase(client_access_binding_cleanup_deleted_total[1h])
increase(client_access_binding_cleanup_failures_total[1h])
sum by (kind) (increase(client_access_key_rotations_total[24h]))

# 拒绝原因占比
sum by (reason) (increase(client_access_rejections_total[1h])) / sum(increase(client_access_rejections_total[1h]))
```

## 结构化审计日志配合

中间件拒绝、登录成功/刷新、设备密钥 backing 上报（`client_key_backing`/`client_key_backing_refresh`）、管理员建号/设备吊销、`token_signing` 正常/应急轮换会输出 `target="security_audit"` 的 JSON 日志，字段包含 `event`、`request_id`、`user_id`、`install_id`、`kid`、`details`（不记录密钥明文与明文 Token）。与上述指标联查时可用 `install_id`/`user_id` 在日志系统过滤；密钥轮换与吊销事件同时写入 `audit_events` 表。

## 告警验证

- 规则语法：`python3 scripts/ci/check_prometheus_config.py`（依赖 `promtool` 或 Docker）
- 面板指标可达性：`python3 scripts/ci/check_dashboard_metrics.py`
- 部署后重载/校验：`docker restart synapse-prometheus` 后用 `curl -fsS http://127.0.0.1:9092/api/v1/rules | grep ClientAccess` 确认 `client-access` 规则组已加载；`curl -fsS 'http://127.0.0.1:9092/api/v1/query?query=client_access_old_kid_bindings'` 确认指标存在。
- 灰度验收脚本：`python3 scripts/ops/client_access_gray_acceptance.py --base-url https://10.168.1.231`（覆盖 mTLS、Origin、平台 attestation、Proof 防重放、注册/登录/refresh 与 `X-Tjg-Key-Backing` 上报；多实例场景配合 `--replay-base-url`）。
- 阈值依据：拒绝率 5% 对应灰度阶段"少数客户端异常可接受、批量不兼容必须止血"的分界；P99 100ms 对应 ES256 + 一次 Redis 命令的十倍冗余；关键原因 0.2/s 过滤偶发单机重试但能在一分钟内发现批量异常。
