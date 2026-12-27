# 客户端访问控制监控与告警口径

适用版本：`client_access` 中间件启用（`audit` / `app_only`）。默认 `matrix_open` 部署下相关指标序列不存在，告警规则不会产生结果（不会被误报）。

## 指标来源

指标注册于 `synapse-common/src/server_metrics.rs`：

| 指标 | 类型 | 标签 | 埋点位置 |
|---|---|---|---|
| `client_access_rejections_total` | counter | `mode`（`audit`/`app_only`）、`reason`（错误码或拒绝原因） | `synapse-web/src/middleware/client_access/mod.rs` 每次拒绝/审计记录 |
| `client_access_proof_verification_duration_ms` | histogram | 无（`_bucket/_sum/_count`） | 中间件完成 Proof 校验后记录耗时（毫秒） |
| `client_access_active_installations` | gauge | 无 | `src/server/startup_tasks.rs` 周期统计 `client_installations` 活跃数（仅启用中间件时刷新） |
| `client_access_attestation_verifier_calls_total` | counter | 无 | `synapse-services/src/client_access/attestation.rs` 实际调用外部验证服务次数 |
| `client_access_attestation_cache_hits_total` | counter | 无 | 应用证明验证结果短期缓存命中次数 |
| `client_access_binding_cleanup_deleted_total` | counter | 无 | `src/server/client_access_tasks.rs` 过期绑定清理删除数量 |
| `client_access_binding_cleanup_failures_total` | counter | 无 | `src/server/client_access_tasks.rs` 过期绑定清理失败次数 |
| `client_access_key_rotations_total` | counter | `kind`（`normal`/`emergency`） | `src/server/client_access_tasks.rs` `token_signing` 密钥轮换对账 |

`reason` 取值：

- 协议错误码：`M_CLIENT_PROOF_REQUIRED`、`M_CLIENT_PROOF_REPLAY`、`M_CLIENT_FORBIDDEN`、`M_CLIENT_REVOKED`、`M_CLIENT_ATTESTATION_REQUIRED`、`M_CLIENT_BINDING_MISMATCH`
- 中间件本地拒绝原因：`mtls_required`、`origin_not_allowed`、`browser_fallback`、`attestation_required`（以中间件实际记录为准）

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

## 排障常用查询

```promql
# 各拒绝原因速率
sum by (mode, reason) (rate(client_access_rejections_total[5m]))

# Proof 校验 P99
histogram_quantile(0.99, sum(rate(client_access_proof_verification_duration_ms_bucket[5m])) by (le))

# 活跃安装数（仅启用中间件时有值）
max(client_access_active_installations)

# 应用证明外部调用与缓存命中
sum(rate(client_access_attestation_verifier_calls_total[5m]))
sum(rate(client_access_attestation_cache_hits_total[5m]))

# 过期绑定清理与密钥轮换
increase(client_access_binding_cleanup_deleted_total[1h])
increase(client_access_binding_cleanup_failures_total[1h])
sum by (kind) (increase(client_access_key_rotations_total[24h]))

# 拒绝原因占比
sum by (reason) (increase(client_access_rejections_total[1h])) / sum(increase(client_access_rejections_total[1h]))
```

## 结构化审计日志配合

中间件拒绝、登录成功/刷新、管理员建号/设备吊销、`token_signing` 正常/应急轮换会输出 `target="security_audit"` 的 JSON 日志，字段包含 `event`、`request_id`、`user_id`、`install_id`、`kid`、`details`（不记录密钥明文与明文 Token）。与上述指标联查时可用 `install_id`/`user_id` 在日志系统过滤；密钥轮换与吊销事件同时写入 `audit_events` 表。

## 告警验证

- 规则语法：`python3 scripts/ci/check_prometheus_config.py`（依赖 `promtool` 或 Docker）
- 面板指标可达性：`python3 scripts/ci/check_dashboard_metrics.py`
- 阈值依据：拒绝率 5% 对应灰度阶段"少数客户端异常可接受、批量不兼容必须止血"的分界；P99 100ms 对应 ES256 + 一次 Redis 命令的十倍冗余；关键原因 0.2/s 过滤偶发单机重试但能在一分钟内发现批量异常。
