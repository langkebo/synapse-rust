# 本地固定密钥交付目录（绝不入库）

本目录集中保存**前后端握手与运行所需的固定密钥原件**，供开发、联调和部署人员在受控范围内使用。
它已经成为后端密钥清单 [`docker/config/secrets-manifest.json`](../docker/config/secrets-manifest.json) 所覆盖文件的本地归档副本。

> **安全红线**
>
> 1. 禁止提交到 GitHub：`local-secrets/*` 已在 `.gitignore` 中排除，仅本 README 允许入库；禁止使用 `git add -f` 绕过。
> 2. 禁止进入镜像/构建上下文：`.dockerignore` 已排除整个 `local-secrets/`。
> 3. 禁止粘贴到聊天、工单、日志、文档、测试夹具或前端构建产物中。
> 4. 禁止通过明文邮件、即时通讯群或公共网盘分发；交接须使用受控介质或加密通道，并记录交接人与时间。
> 5. 不随代码仓库克隆自动获取；新环境请从保管人处通过安全通道领取。
> 6. 一旦怀疑泄露，立即按 [`docs/runbook/AUTH_SECRETS_RUNBOOK.md`](../docs/runbook/AUTH_SECRETS_RUNBOOK.md) 轮换对应密钥/证书，并保留审计证据。

## 目录结构

```text
local-secrets/
├── README.md                         # 本说明（唯一允许入库的文件）
├── backend/
│   ├── runtime/                      # 运行期服务密钥（挂载到容器 /run/secrets）
│   │   ├── admin_mfa_shared_secret
│   │   ├── admin_shared_secret
│   │   ├── registration_shared_secret
│   │   ├── smtp_password
│   │   └── turn_shared_secret
│   ├── app-data/                     # 应用数据固定密钥（挂载到 /app/data）
│   │   ├── attestation_verifier_token
│   │   ├── auth_email_token_hmac_2026_12.secret
│   │   ├── auth_password_pepper_2026_12.secret
│   │   ├── auth_token_signing_2026_12.pem
│   │   ├── megolm.key
│   │   └── signing.key               # Federation Ed25519 签名密钥
│   ├── pki/                          # 服务端 TLS 与 mTLS 客户端 PKI
│   │   ├── ca.crt                    # 本地 Root CA 公共证书（可公开，私钥不在此目录）
│   │   ├── cert.pem                  # 服务端证书链（nginx / coturn）
│   │   ├── key.pem                   # 服务端私钥
│   │   ├── client-ca.pem             # mTLS 客户端 CA 证书（nginx 校验客户端用）
│   │   ├── client-ca.key             # mTLS 客户端 CA 私钥（仅签发/吊销用，不得挂载给 nginx）
│   │   ├── client-ca.crl             # 客户端证书吊销列表
│   │   ├── client-tjg.pem            # 参考前端客户端证书
│   │   └── client-tjg.key            # 参考前端客户端私钥
│   └── observability/                # Prometheus 抓取凭证
│       ├── app-token
│       ├── worker-token
│       └── basic_auth
└── frontend/
    └── client-mtls/                  # 前端接入握手交付包（与后端 pki 对应）
        ├── client-access-contract.json
        ├── client-ca.pem
        ├── client-tjg.key
        ├── client-tjg.pem
        ├── handoff-manifest.json
        ├── HANDOFF.md
        ├── server-ca-mkcert-root.pem
        ├── server-cert.pem
        └── tjg-client-proof-v1.md
```

清单中每个文件均由 `docker/config/secrets-manifest.json` 统一登记（`runtime` / `app_data` / `pki` / `observability`），
并由 `scripts/ops/verify_secrets.py` 校验存在性、最小长度、PEM 标记与最大权限。

## 权限约定

| 类型 | 文件权限 | 说明 |
| --- | --- | --- |
| 目录 | `700` | 仅当前用户可进入 |
| 私钥 / 共享密钥 / 令牌 | `600` | `*.key`、`*.secret`、`*token*`、`basic_auth`、`*shared_secret`、`smtp_password`、`megolm.key`、`signing.key` |
| 公共证书 / CRL / 契约 / 文档 | `644` | 不含私钥，可用于挂载或交付 |

检查权限：

```bash
find local-secrets -type f -name '*.key' -exec stat -f '%Sp %N' {} \;
```

## 后端恢复（开发/部署宿主机）

将归档文件复制回部署目录（已在 `.gitignore` 忽略，不会入库）：

```bash
cp -p local-secrets/backend/runtime/*               docker/deploy/secrets/
cp -p local-secrets/backend/app-data/*              docker/deploy/synapse-data/
cp -p local-secrets/backend/pki/cert.pem \
      local-secrets/backend/pki/key.pem \
      local-secrets/backend/pki/client-ca.pem \
      local-secrets/backend/pki/client-ca.key \
      local-secrets/backend/pki/client-ca.crl \
      local-secrets/backend/pki/client-tjg.pem \
      local-secrets/backend/pki/client-tjg.key \
      docker/deploy/ssl/
cp -p local-secrets/backend/observability/*         docker/deploy/prometheus/auth/
```

注意：`docker/deploy/ssl/client-ca.key` 不挂载给 nginx，只用于签发/吊销客户端证书；
恢复后确认权限：

```bash
chmod 600 docker/deploy/secrets/* \
          docker/deploy/synapse-data/attestation_verifier_token \
          docker/deploy/synapse-data/*.secret \
          docker/deploy/synapse-data/*.pem \
          docker/deploy/synapse-data/megolm.key \
          docker/deploy/synapse-data/signing.key \
          docker/deploy/ssl/key.pem \
          docker/deploy/ssl/client-ca.key \
          docker/deploy/ssl/client-tjg.key \
          docker/deploy/prometheus/auth/app-token \
          docker/deploy/prometheus/auth/worker-token \
          docker/deploy/prometheus/auth/basic_auth
```

部署前运行统一校验：

```bash
python3 scripts/ops/verify_secrets.py \
  --secrets-dir docker/deploy/secrets \
  --data-dir docker/deploy/synapse-data \
  --ssl-dir docker/deploy/ssl \
  --prometheus-auth-dir docker/deploy/prometheus/auth \
  --coturn-conf ../coturn/turnserver.conf
```

## 前端恢复

将 `local-secrets/frontend/client-mtls/` 整体复制到前端工程约定的受控证书目录（例如 `Tjg/certs/client-mtls/`），
并保持该目录在 `.gitignore` 中忽略。前端使用：

- `client-tjg.pem` + `client-tjg.key`：发起客户端 mTLS 请求时出示；
- `client-ca.pem`：校验证书链；
- `server-ca-mkcert-root.pem` / `server-cert.pem`：校验服务端证书；
- `client-access-contract.json`、`handoff-manifest.json`、`HANDOFF.md`、`tjg-client-proof-v1.md`：握手契约与接入说明。

不要把 `client-tjg.key` 打包进前端发布的安装包或静态资源；应放在开发者本机受控目录或运行期注入。

## 轮换与交接

- 轮换周期见 `docker/config/secrets-manifest.json` 的 `rotate_days`（证书、CRL、密钥各有不同）。
- 轮换后同步更新本目录归档和对应部署目录，并重新运行 `verify_secrets.py`。
- 交接时核对文件清单与 SHA-256（仅记录摘要，不记录密钥内容）：

  ```bash
  find local-secrets -type f ! -name README.md -print0 | sort -z | xargs -0 shasum -a 256
  ```

- 本目录不纳入 Dart/前端资源、Docker 构建上下文或任何发布产物。
