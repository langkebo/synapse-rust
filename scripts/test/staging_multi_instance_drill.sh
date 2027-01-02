#!/usr/bin/env bash
# =============================================================================
# staging 多实例演练（Top 10 #9）
# =============================================================================
# 在专用 compose 项目里叠加 base + workers + staging 三层，验证 ADR-009 的
# 四项 staging 验收点（可机器断言的版本）：
#   1. 跨实例同步唤醒：长轮询落在 sync_worker_b，写请求走 master（经
#      event_persister 落库 + Redis 扇出），断言长轮询在超时前被唤醒并带回事件；
#      反向（sync_worker 长轮询）再验一次；
#   2. 连接池容量：读 `SHOW max_connections` 与 `pg_stat_activity` 实际连接数，
#      断言未超上限并打印占用率（容量模型见 runbook §连接池）；
#   3. 单实例故障不静默丢事件：停掉 sync_worker，经 master 写入 + 等待长轮询
#      唤醒 + 直查 events 表；确认 ingress 仍可响应 /sync；
#   4. 回滚路径：停掉 staging-ingress 与 sync_worker_b（保留 base+workers），
#      直连 master 仍可读回全部演练事件，数据不丢。
#
# 用法：
#   scripts/test/staging_multi_instance_drill.sh              # 构建镜像 + 演练
#   SKIP_BUILD=1 scripts/test/staging_multi_instance_drill.sh # 复用已有镜像
#   KEEP_STACK=1 scripts/test/staging_multi_instance_drill.sh # 失败现场保留
#
# 隔离：专用项目名、独立网段与宿主端口（18108/18020/18014…），启动前断言端口空闲。
# =============================================================================

set -euo pipefail

readonly ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
readonly COMPOSE_BASE="$ROOT_DIR/docker/docker-compose.yml"
readonly COMPOSE_WORKERS="$ROOT_DIR/docker/docker-compose.workers.yml"
readonly COMPOSE_STAGING="$ROOT_DIR/docker/docker-compose.staging.yml"

readonly PROJECT_NAME="${COMPOSE_PROJECT_NAME:-synapse-staging-drill}"
export COMPOSE_PROJECT_NAME="$PROJECT_NAME"
export SYNAPSE_NETWORK_SUBNET="${DRILL_NETWORK_SUBNET:-192.168.99.0/24}"
export DB_HOST_PORT="${DRILL_DB_HOST_PORT:-15433}"
export SYNAPSE_PORT="${DRILL_SYNAPSE_PORT:-18108}"
export FEDERATION_PORT="${DRILL_FEDERATION_PORT:-28450}"
export STAGING_INGRESS_PORT="${STAGING_INGRESS_PORT:-18020}"
export STAGING_SYNC_WORKER_B_PORT="${STAGING_SYNC_WORKER_B_PORT:-18014}"
export WORKER_SYNC_WORKER_PORT="${WORKER_SYNC_WORKER_PORT:-18010}"
export SMOKE_WRITE_FORWARDING="${SMOKE_WRITE_FORWARDING:-1}"

readonly BASE_URL="http://127.0.0.1:${SYNAPSE_PORT}"
readonly INGRESS_URL="http://127.0.0.1:${STAGING_INGRESS_PORT}"
readonly SYNC_A_URL="http://127.0.0.1:${WORKER_SYNC_WORKER_PORT}"
readonly SYNC_B_URL="http://127.0.0.1:${STAGING_SYNC_WORKER_B_PORT}"
readonly DB_USER="${DB_USER:-synapse}"
readonly DB_NAME="${DB_NAME:-synapse}"
readonly HEALTH_TIMEOUT_SECS="${HEALTH_TIMEOUT_SECS:-180}"

failures=0
tmp_dir="$(mktemp -d)"

log() { printf '\n== %s ==\n' "$*"; }
ok() { printf 'OK   %s\n' "$*"; }
fail() {
    printf 'FAIL %s\n' "$*" >&2
    failures=$((failures + 1))
}
assert_eq() { # assert_eq <实际> <期望> <说明>
    if [[ "$1" == "$2" ]]; then
        ok "$3"
    else
        fail "$3 —— 期望 [$2]，实际 [$1]"
    fi
}

compose() {
    local files=(-f "$COMPOSE_BASE" -f "$COMPOSE_WORKERS" -f "$COMPOSE_STAGING")
    if [[ -f "${tmp_dir}/client-access-override.yml" ]]; then
        files+=(-f "${tmp_dir}/client-access-override.yml")
    fi
    docker compose -p "$PROJECT_NAME" "${files[@]}" "$@"
}

teardown_done=0
teardown() {
    if [[ "$teardown_done" == "1" ]]; then
        return
    fi
    teardown_done=1
    if [[ "${KEEP_STACK:-0}" == "1" ]]; then
        printf 'KEEP_STACK=1 ⇒ 栈保留，临时目录 %s（含演练 secrets）保留；清理：docker compose -p %s -f docker/docker-compose.yml -f docker/docker-compose.workers.yml -f docker/docker-compose.staging.yml down\n' "$tmp_dir" "$PROJECT_NAME"
        return
    fi
    log "收栈"
    # 先 down 再删临时 secrets：compose 解析 secrets 文件缺失会拒绝执行 down，导致栈残留。
    # -v：演练栈使用专用项目名与一次性数据卷，收栈时一并清掉避免残留。
    compose down --remove-orphans -v >/dev/null 2>&1 || true
    rm -rf "$tmp_dir"
}

require_commands() {
    local missing=0 cmd
    for cmd in docker curl python3 lsof; do
        if ! command -v "$cmd" >/dev/null 2>&1; then
            fail "缺少命令 $cmd"
            missing=1
        fi
    done
    if ! docker compose version >/dev/null 2>&1; then
        fail "docker compose (v2 插件) 不可用"
        missing=1
    fi
    [[ "$missing" == "0" ]]
}

require_env_file() {
    if [[ ! -f "$ROOT_DIR/docker/.env" ]]; then
        fail "docker/.env 不存在 —— 先从模板填好 DB_PASSWORD / REDIS_PASSWORD / WORKER_REPLICATION_SECRET"
        return 1
    fi
    local key
    for key in DB_PASSWORD REDIS_PASSWORD WORKER_REPLICATION_SECRET; do
        if ! grep -qE "^${key}=.+" "$ROOT_DIR/docker/.env"; then
            fail "docker/.env 里缺少 ${key}"
            return 1
        fi
    done
    return 0
}

assert_ports_free() {
    local port
    for port in "$SYNAPSE_PORT" "$FEDERATION_PORT" "$STAGING_INGRESS_PORT" \
        "$STAGING_SYNC_WORKER_B_PORT" "$WORKER_SYNC_WORKER_PORT" "$DB_HOST_PORT"; do
        if lsof -nP -iTCP:"$port" -sTCP:LISTEN >/dev/null 2>&1; then
            fail "端口 ${port} 已被占用 —— 换一个 DRILL_* / *_PORT 覆盖值"
            return 1
        fi
    done
    return 0
}

env_value() { # env_value <KEY>
    grep -E "^$1=" "$ROOT_DIR/docker/.env" | head -n1 | cut -d= -f2- | tr -d '\r"'
}

# 演练自包含：docker/secrets 被 .gitignore 排除，在干净检出上不存在。
# 在临时目录生成与 docker/.env 匹配的 ADMIN_SHARED_SECRET 及其他占位 secret，
# 通过 TJG_SECRETS_DIR 注入 compose，避免依赖宿主机预置密钥文件。
prepare_secrets() {
    local secrets_dir="${tmp_dir}/secrets" name admin_secret
    mkdir -p "$secrets_dir"
    admin_secret="${ADMIN_SHARED_SECRET:-$(env_value ADMIN_SHARED_SECRET)}"
    if [[ -z "$admin_secret" ]]; then
        admin_secret="$(openssl rand -hex 24)"
    fi
    printf '%s' "$admin_secret" >"${secrets_dir}/admin_shared_secret"
    for name in smtp_password turn_shared_secret registration_shared_secret admin_mfa_shared_secret; do
        printf 'staging-drill-%s' "$name" >"${secrets_dir}/${name}"
    done
    export TJG_SECRETS_DIR="$secrets_dir"
    export ADMIN_SHARED_SECRET="$admin_secret"
    ok "已生成演练临时 secrets（TJG_SECRETS_DIR=${secrets_dir}）"
}

# app_only 模式要求 Tauri Proof/mTLS，脚本化 curl 无法构造；演练只验证多实例同步、
# 落库、故障转移与回滚（非安全面），故在 SYNAPSE_DEPLOYMENT_LOCKDOWN=0 的本地栈
# 临时把应用进程切到 audit 模式放行并保留拒绝日志。绝不修改仓库内 compose 文件。
prepare_client_access_override() {
    local override="${tmp_dir}/client-access-override.yml" svc
    {
        printf 'services:\n'
        for svc in synapse-rust sync_worker sync_worker_b client_reader event_persister \
            federation_reader synapse_worker media_repository; do
            printf '  %s:\n    environment:\n      CLIENT_ACCESS_MODE: "audit"\n      SYNAPSE_DEPLOYMENT_LOCKDOWN: "0"\n' "$svc"
        done
    } >"$override"
    ok "已生成演练 client_access=audit 覆盖（仅本地演练栈）"
}

# `/app/data` 挂载到 docker/data（gitignored，干净检出为空）。主进程按
# auth_secrets.* 配置对缺失文件 fail-closed 拒绝启动，因此演练在文件缺失时
# 按 deploy.sh 同一格式生成临时数据密钥；已存在的文件绝不覆盖（保留现役密钥）。
prepare_data_keys() {
    local data_dir="${ROOT_DIR}/docker/data"
    mkdir -p "$data_dir"
    if [[ ! -s "${data_dir}/auth_token_signing_2026_12.pem" ]]; then
        (umask 077 && openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 \
            -out "${data_dir}/auth_token_signing_2026_12.pem") || return 1
    fi
    local secret
    for secret in auth_email_token_hmac_2026_12.secret auth_password_pepper_2026_12.secret; do
        if [[ ! -s "${data_dir}/${secret}" ]]; then
            (umask 077 && openssl rand -base64 32 >"${data_dir}/${secret}") || return 1
        fi
    done
    if [[ ! -s "${data_dir}/attestation_verifier_token" ]]; then
        (umask 077 && openssl rand -hex 32 >"${data_dir}/attestation_verifier_token") || return 1
    fi
    if [[ ! -s "${data_dir}/megolm.key" ]]; then
        (umask 077 && openssl rand -base64 32 >"${data_dir}/megolm.key") || return 1
    fi
    if [[ ! -s "${data_dir}/signing.key" ]]; then
        # server.signing_key_path 与 federation.signing_key 必须同种子，否则启动即失败。
        local seed version
        seed="${FEDERATION_SIGNING_KEY:-$(env_value FEDERATION_SIGNING_KEY)}"
        if [[ -z "$seed" ]]; then
            printf 'FAIL docker/.env 缺少 FEDERATION_SIGNING_KEY，无法生成一致的 signing.key\n' >&2
            return 1
        fi
        version="${FEDERATION_KEY_ID:-$(env_value FEDERATION_KEY_ID)}"
        version="${version#ed25519:}"
        [[ -n "$version" ]] || version="dev"
        (umask 077 && printf 'ed25519 %s %s\n' "$version" "$seed" >"${data_dir}/signing.key") || return 1
    fi
    chmod 600 "${data_dir}"/*.pem "${data_dir}"/*.secret "${data_dir}/attestation_verifier_token" \
        "${data_dir}/megolm.key" "${data_dir}/signing.key" 2>/dev/null || true
    ok "已确保演练数据密钥就绪（$(basename "$data_dir")）"
}

wait_for_url() { # wait_for_url <url> <说明>
    local url="$1" desc="$2" deadline=$((SECONDS + HEALTH_TIMEOUT_SECS))
    log "等待 ${desc} 健康（最多 ${HEALTH_TIMEOUT_SECS}s）"
    while ((SECONDS < deadline)); do
        if curl -fsS "$url" >/dev/null 2>&1; then
            ok "${desc} 已就绪"
            return 0
        fi
        sleep 3
    done
    fail "${desc} 在 ${HEALTH_TIMEOUT_SECS}s 内没有就绪"
    compose ps || true
    return 1
}

admin_token() {
    local admin_secret nonce username password mac response
    admin_secret="${ADMIN_SHARED_SECRET:-$(env_value ADMIN_SHARED_SECRET)}"
    if [[ -z "$admin_secret" ]]; then
        fail "docker/.env 里没有 ADMIN_SHARED_SECRET"
        return 1
    fi
    nonce="$(curl -fsS "$BASE_URL/_synapse/admin/v1/register/nonce" |
        python3 -c 'import json,sys; print(json.load(sys.stdin).get("nonce",""))' 2>/dev/null || true)"
    if [[ -z "$nonce" ]]; then
        fail "拿不到管理员注册 nonce"
        return 1
    fi
    username="drill_admin_$(date +%s)_$$"
    password="Drill-$(openssl rand -hex 8)!Aa1"
    mac="$(python3 - "$nonce" "$username" "$password" "$admin_secret" <<'PY'
import hashlib, hmac, sys
nonce, username, password, secret = sys.argv[1:5]
message = (nonce.encode() + b"\x00" + username.encode() + b"\x00" + password.encode()
           + b"\x00" + b"admin\x00\x00\x00" + b"\x00" + b"super_admin")
print(hmac.new(secret.encode(), message, hashlib.sha256).hexdigest())
PY
)"
    response="$(curl -fsS -X POST "$BASE_URL/_synapse/admin/v1/register" \
        -H 'Content-Type: application/json' \
        -d "{\"nonce\":\"$nonce\",\"username\":\"$username\",\"password\":\"$password\",\"admin\":true,\"user_type\":\"super_admin\",\"mac\":\"$mac\"}")" || {
        fail "管理员注册请求失败"
        return 1
    }
    python3 -c 'import json,sys; print(json.load(sys.stdin).get("access_token",""))' <<<"$response"
}

initial_since() { # initial_since <base-url> <token>
    curl -fsS "$1/_matrix/client/v3/sync?timeout=0" \
        -H "Authorization: Bearer $2" |
        python3 -c 'import json,sys; print(json.load(sys.stdin).get("next_batch",""))'
}

send_message() { # send_message <token> <room_id> <txn> <body> → event_id
    curl -fsS -X PUT \
        "$BASE_URL/_matrix/client/v3/rooms/$2/send/m.room.message/$3" \
        -H "Authorization: Bearer $1" -H 'Content-Type: application/json' \
        -d "{\"msgtype\":\"m.text\",\"body\":\"$4\"}" |
        python3 -c 'import json,sys; print(json.load(sys.stdin).get("event_id",""))'
}

event_in_db() { # event_in_db <event_id>
    local row
    # </dev/null：避免 docker compose exec 吞掉调用方 while read 的 stdin，导致循环只跑一轮。
    row="$(compose exec -T db psql -U "$DB_USER" -d "$DB_NAME" -tAc \
        "SELECT event_id FROM events WHERE event_id = '$1'" </dev/null 2>/dev/null | tr -d '[:space:]')"
    [[ "$row" == "$1" ]]
}

# 核心断言：长轮询挂在 <poll_base_url>，写请求走 master，断言在 <timeout> 内被唤醒。
assert_cross_instance_wake() { # assert_cross_instance_wake <poll_base> <label> <token> <room_id>
    local poll_base="$1" label="$2" token="$3" room_id="$4"
    local since txn body event_id poll_file start elapsed response

    since="$(initial_since "$poll_base" "$token")"
    assert_eq "$([[ -n "$since" ]] && echo yes || echo no)" "yes" "${label}：拿到 next_batch"

    txn="drill-${label}-$(date +%s)-${RANDOM}"
    body="${label}-wake-body-${RANDOM}"
    poll_file="${tmp_dir}/${label}.json"
    start=$SECONDS

    # 后台长轮询（timeout=30000ms：被唤醒应远早于 30s 返回）。
    curl -fsS --max-time 35 \
        "$poll_base/_matrix/client/v3/sync?since=${since}&timeout=30000" \
        -H "Authorization: Bearer $token" -o "$poll_file" &
    local poll_pid=$!
    sleep 1
    event_id="$(send_message "$token" "$room_id" "$txn" "$body")"
    assert_eq "$([[ -n "$event_id" ]] && echo yes || echo no)" "yes" "${label}：写请求返回 event_id"
    wait "$poll_pid" || true
    elapsed=$((SECONDS - start))

    if grep -q "$body" "$poll_file" 2>/dev/null; then
        ok "${label}：长轮询被跨实例唤醒并带回事件（${elapsed}s）"
    else
        fail "${label}：长轮询未在超时前带回事件（${elapsed}s）"
    fi
    if ((elapsed < 20)); then
        ok "${label}：唤醒延迟 ${elapsed}s < 20s（未退化为 30s 超时）"
    else
        fail "${label}：唤醒延迟 ${elapsed}s 过大（疑似 Redis 扇出未生效）"
    fi
    if event_in_db "$event_id"; then
        ok "${label}：事件落库（直查 events 表）"
    else
        fail "${label}：事件未落库（event_id=${event_id}）"
    fi
    if [[ "$event_id" =~ ^\$[A-Za-z0-9_-]+(:[^[:space:]]+)?$ ]]; then
        printf '%s\n' "$event_id" >>"${tmp_dir}/event_ids"
    else
        fail "${label}：event_id 格式异常（${event_id}）"
    fi
}

assert_connection_budget() {
    log "连接池容量：pg_stat_activity 实际连接 vs max_connections"
    local max_conn total master_backends reserve
    max_conn="$(compose exec -T db psql -U "$DB_USER" -d "$DB_NAME" -tAc \
        "SHOW max_connections" 2>/dev/null | tr -d '[:space:]')"
    total="$(compose exec -T db psql -U "$DB_USER" -d "$DB_NAME" -tAc \
        "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()" 2>/dev/null | tr -d '[:space:]')"
    master_backends="$(compose exec -T db psql -U "$DB_USER" -d "$DB_NAME" -tAc \
        "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND state <> 'idle'" 2>/dev/null | tr -d '[:space:]')"
    if [[ -z "$max_conn" || -z "$total" ]]; then
        fail "无法读取 max_connections / pg_stat_activity"
        return
    fi
    reserve=20
    local procs=8 pool="${STAGING_DB_MAX_SIZE:-20}" planned
    planned=$((procs * pool))
    ok "max_connections=${max_conn}，当前库连接=${total}，活动连接=${master_backends:-?}"
    if ((planned + reserve <= max_conn)); then
        ok "连接池静态预算满足：${procs} 进程 × ${pool} + ${reserve} 保留 = $((planned + reserve)) ≤ ${max_conn}"
    else
        fail "连接池静态超预算：${procs}×${pool}+${reserve} > ${max_conn}（调小 STAGING_DB_MAX_SIZE 或减少实例）"
    fi
    if ((total + reserve <= max_conn)); then
        ok "连接池运行态满足：当前 ${total} + ${reserve} 保留 ≤ ${max_conn}"
    else
        fail "连接池运行态超预算：${total} + ${reserve} > ${max_conn}"
    fi
}

assert_single_instance_failure() {
    log "单实例故障：停掉 sync_worker，剩余实例仍可唤醒且事件不丢"
    compose stop sync_worker >/dev/null 2>&1 || true

    # 1) ingress 仍可响应 /sync（轮询到存活的 sync_worker_b）。
    local status
    status="$(curl -s -o /dev/null -w '%{http_code}' \
        "$INGRESS_URL/_matrix/client/v3/sync?timeout=0" \
        -H 'Authorization: Bearer invalid-token-for-401-check')"
    if [[ "$status" == "401" || "$status" == "200" ]]; then
        ok "sync_worker 故障后 ingress /sync 仍可达（HTTP ${status}）"
    else
        fail "sync_worker 故障后 ingress /sync 返回 ${status}（期望 401/200）"
    fi

    # 2) 长轮询落在 sync_worker_b，写走 master，断言唤醒 + 落库。
    assert_cross_instance_wake "$SYNC_B_URL" "failover" "$1" "$2"

    # 3) 恢复 sync_worker（收尾回滚前保持栈完整）。
    compose start sync_worker >/dev/null 2>&1 || true
}

assert_rollback_path() {
    log "回滚路径：停掉 staging-ingress 与 sync_worker_b，直连 master 读回全部事件"
    compose stop staging-ingress sync_worker_b >/dev/null 2>&1 || true

    local event_id count=0
    while IFS= read -r event_id; do
        [[ -n "$event_id" ]] || continue
        count=$((count + 1))
        if event_in_db "$event_id"; then
            ok "回滚后事件仍在库：${event_id}"
        else
            fail "回滚后事件丢失：${event_id}"
        fi
    done <"${tmp_dir}/event_ids"
    if ((count == 0)); then
        fail "没有可校验的事件 id（前置唤醒断言失败）"
    fi

    local status
    status="$(curl -s -o /dev/null -w '%{http_code}' "$BASE_URL/health")"
    assert_eq "$status" "200" "回滚后 master /health 仍为 200"
}

main() {
    log "环境检查"
    : >"${tmp_dir}/event_ids"
    require_commands || return 1
    require_env_file || return 1
    prepare_secrets
    prepare_client_access_override
    prepare_data_keys || return 1
    assert_ports_free || return 1

    if [[ "${SKIP_BUILD:-0}" == "1" ]]; then
        log "起栈（复用已有镜像）"
        compose up -d >/dev/null
    else
        log "起栈（构建镜像：首次会编译 release 二进制，可能很久）"
        compose up -d --build >/dev/null
    fi

    wait_for_url "$BASE_URL/health" "master" || return 1
    wait_for_url "$INGRESS_URL/health" "staging-ingress" || return 1

    local token room_id
    token="$(admin_token)" || return 1
    room_id="$(curl -fsS -X POST "$BASE_URL/_matrix/client/v3/createRoom" \
        -H "Authorization: Bearer $token" -H 'Content-Type: application/json' \
        -d '{"name":"staging-multi-instance-drill","preset":"private_chat"}' |
        python3 -c 'import json,sys; print(json.load(sys.stdin).get("room_id",""))')"
    assert_eq "$([[ -n "$room_id" ]] && echo yes || echo no)" "yes" "createRoom 返回 room_id"
    [[ -n "$room_id" ]] || return 1

    assert_cross_instance_wake "$SYNC_B_URL" "sync-b" "$token" "$room_id"
    assert_cross_instance_wake "$SYNC_A_URL" "sync-a" "$token" "$room_id"
    assert_connection_budget
    assert_single_instance_failure "$token" "$room_id"
    assert_rollback_path
    return 0
}

trap teardown EXIT
# 以 `main || status=$?` 调用：避免 set -e 在起栈/健康检查失败时直接退出而跳过总结，
# 同时让 EXIT trap 兜底清理残留容器。
status=0
main || status=$?
teardown

log "结论"
if [[ "$failures" -eq 0 && "$status" -eq 0 ]]; then
    echo "全部通过"
    exit 0
fi
echo "有失败项（failures=${failures}）" >&2
exit 1
