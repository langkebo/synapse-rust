# Prometheus 抓取 / Web 认证凭证

本目录存放 **部署期生成** 的凭证文件。除本 README 外，目录内容全部被
`.gitignore` 忽略（`docker/deploy/prometheus/auth/*`），**任何情况下都不要提交**。

## 文件说明

| 文件 | 用途 | 挂载点 |
|---|---|---|
| `app-token` | Prometheus 抓取 synapse-rust 主进程指标时使用的 bearer token（app 侧以 `PROMETHEUS_AUTH_TOKEN_FILE` 读取） | `/etc/prometheus/app-token`（Prometheus） / `/run/secrets/prometheus-app-token`（app） |
| `worker-token` | Prometheus 抓取 synapse worker 指标时使用的 bearer token，以单行纯文本存放 | `/etc/prometheus/worker-token` |
| `basic_auth` | Prometheus Web UI 的 htpasswd 条目（`<user>:<apr1-hash>`） | 预留，当前未挂载 |

## 生成方式

`app-token` / `worker-token`：任意高熵随机串，单行、无换行符之外的空白。
`deploy.sh` 的 `ensure_prometheus_tokens` 会在启动核心栈前自动生成缺失的 token；
手动生成方式：

```bash
openssl rand -hex 32 > app-token && chmod 600 app-token
openssl rand -hex 32 > worker-token && chmod 600 worker-token
```

`basic_auth`：**必须**先生成哈希再写入，不要把 `$(...)` 原样写进文件。

```bash
printf 'admin:%s\n' "$(openssl passwd -apr1 "$PROMETHEUS_ADMIN_PASSWORD")" > basic_auth
chmod 600 basic_auth
```

> ⚠️ 历史坑：本目录曾出现一份内容是字面量
> `admin:$(openssl passwd -apr1 'test1234')` 的 `basic_auth` —— 命令替换从未被
> shell 展开，文件本身不可用于认证，同时又把口令明文写进了仓库工作区。
> 生成后请用 `grep -c '\$(' basic_auth` 自检，结果必须为 `0`。

## 与 compose 的关系

`homeserver.yaml` 的 `prometheus.public: false` 是安全默认：`/metrics` 要求 Bearer token
（`PROMETHEUS_AUTH_TOKEN` 或 `PROMETHEUS_AUTH_TOKEN_FILE` 至少配一个，否则一律 401）。
`prometheus.yml` 的 `synapse-rust` 抓取任务通过 `credentials_file: /etc/prometheus/app-token`
带 token 抓 `synapse-app:9090`；**不需要** `basic_auth`。`app-token` 与 `worker-token`
都被实际挂载进 `synapse-prometheus`。
