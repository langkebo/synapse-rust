#!/usr/bin/env bash
# =============================================================================
# 客户端 mTLS 证书生命周期管理（CA / 签发 / 吊销 / CRL）
# =============================================================================
# 目录默认：docker/deploy/ssl（可用 MTLS_SSL_DIR 覆盖）
#   client-ca.pem/client-ca.key  — 客户端 CA（nginx ssl_client_certificate 信任根）
#   client-ca.crl                — CRL（nginx ssl_crl 引用，吊销后立即生效）
#   mtls-ca/                     — OpenSSL CA 数据库（index.txt/serial/crlnumber/openssl.cnf）
#   <name>.pem/<name>.key        — 由本脚本签发的客户端证书与私钥
#
# 用法：
#   scripts/ops/client_mtls_cert.sh init
#   scripts/ops/client_mtls_cert.sh issue <name> [days]
#   scripts/ops/client_mtls_cert.sh revoke <name|cert.pem>
#   scripts/ops/client_mtls_cert.sh crl
#   scripts/ops/client_mtls_cert.sh status
#   scripts/ops/client_mtls_cert.sh selftest   # 临时目录演练签发/吊销/重签/CRL
#
# 证书有效期与轮换：默认 365 天（部署测试客户端可用 3650 天）；CRL 默认 30 天，
# 部署/定时任务必须周期性执行 `crl` 刷新 nextUpdate，否则 nginx 会因 CRL 过期
# 拒绝客户端证书。吊销后必须重新分发新 CRL（或由反向代理/客户端拉取最新 CRL）。
# =============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
SSL_DIR="${MTLS_SSL_DIR:-$PROJECT_ROOT/docker/deploy/ssl}"
CA_KEY="$SSL_DIR/client-ca.key"
CA_CERT="$SSL_DIR/client-ca.pem"
CRL_FILE="$SSL_DIR/client-ca.crl"
DB_DIR="$SSL_DIR/mtls-ca"
CONF="$DB_DIR/openssl.cnf"

die() {
    echo "client_mtls_cert: $*" >&2
    exit 1
}

usage() {
    cat >&2 <<'EOF'
Usage:
  scripts/ops/client_mtls_cert.sh init
  scripts/ops/client_mtls_cert.sh issue <name> [days]
  scripts/ops/client_mtls_cert.sh revoke <name|cert.pem>
  scripts/ops/client_mtls_cert.sh crl
  scripts/ops/client_mtls_cert.sh status
  scripts/ops/client_mtls_cert.sh selftest
EOF
    exit 1
}

require_openssl() {
    command -v openssl >/dev/null 2>&1 || die "openssl is required"
}

write_ca_config() {
    mkdir -p "$DB_DIR/newcerts"
    chmod 700 "$DB_DIR" "$DB_DIR/newcerts"
    if [ ! -f "$DB_DIR/index.txt" ]; then
        : >"$DB_DIR/index.txt"
    fi
    if [ ! -s "$DB_DIR/serial" ]; then
        printf '1000\n' >"$DB_DIR/serial"
    fi
    if [ ! -s "$DB_DIR/crlnumber" ]; then
        printf '1000\n' >"$DB_DIR/crlnumber"
    fi
    chmod 600 "$DB_DIR/index.txt" "$DB_DIR/serial" "$DB_DIR/crlnumber"
    cat >"$CONF" <<EOF
[ ca ]
default_ca = CA_default

[ CA_default ]
dir = $DB_DIR
database = \$dir/index.txt
new_certs_dir = \$dir/newcerts
certificate = $CA_CERT
private_key = $CA_KEY
serial = \$dir/serial
crlnumber = \$dir/crlnumber
default_md = sha256
default_days = 365
default_crl_days = 30
preserve = no
policy = policy_any
x509_extensions = v3_client
unique_subject = no

[ policy_any ]
commonName = supplied
organizationName = optional

[ v3_client ]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = clientAuth

[ req ]
prompt = no
distinguished_name = req_distinguished_name

[ req_distinguished_name ]
EOF
    chmod 600 "$CONF"
}

ensure_ca() {
    mkdir -p "$SSL_DIR"
    chmod 755 "$SSL_DIR"
    if [ ! -s "$CA_CERT" ] || [ ! -s "$CA_KEY" ]; then
        local tmp_key="${CA_KEY}.tmp.$$"
        local tmp_cert="${CA_CERT}.tmp.$$"
        if ! (umask 077 && openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
            -keyout "$tmp_key" -out "$tmp_cert" -days 3650 -sha256 \
            -subj "/CN=TJG Client CA/O=TJG" \
            -addext "basicConstraints=critical,CA:TRUE" \
            -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1); then
            rm -f "$tmp_key" "$tmp_cert"
            die "failed to generate mTLS client CA"
        fi
        mv -f "$tmp_key" "$CA_KEY"
        mv -f "$tmp_cert" "$CA_CERT"
        rm -f "$CRL_FILE"
    fi
    chmod 644 "$CA_CERT"
    chmod 600 "$CA_KEY"
    write_ca_config
}

generate_crl() {
    local tmp_crl="${CRL_FILE}.tmp.$$"
    if ! openssl ca -config "$CONF" -gencrl -batch -out "$tmp_crl" >/dev/null 2>&1; then
        rm -f "$tmp_crl"
        die "failed to generate CRL"
    fi
    mv -f "$tmp_crl" "$CRL_FILE"
    chmod 644 "$CRL_FILE"
}

cert_is_valid() {
    local cert="$1"
    [ -s "$cert" ] && [ -s "$CRL_FILE" ] || return 1
    openssl verify -crl_check -CAfile "$CA_CERT" -CRLfile "$CRL_FILE" "$cert" >/dev/null 2>&1 || return 1
    openssl x509 -in "$cert" -noout -checkend 86400 >/dev/null 2>&1 || return 1
}

validate_name() {
    local name="$1"
    case "$name" in
        "" | */* | *\\* | .* | *..*) die "invalid client name: $name" ;;
    esac
    if ! printf '%s' "$name" | grep -Eq '^[A-Za-z0-9._-]+$'; then
        die "client name must match [A-Za-z0-9._-]+: $name"
    fi
}

cmd_init() {
    require_openssl
    ensure_ca
    generate_crl
    echo "mTLS CA ready: $CA_CERT"
    echo "mTLS CRL ready: $CRL_FILE"
}

cmd_issue() {
    local name="${1:-}"
    local days="${2:-365}"
    [ -n "$name" ] || die "issue requires a client name"
    validate_name "$name"
    case "$days" in
        '' | *[!0-9]*) die "days must be a positive integer: $days" ;;
    esac
    [ "$days" -ge 1 ] && [ "$days" -le 3650 ] || die "days must be between 1 and 3650: $days"
    require_openssl
    ensure_ca
    generate_crl

    local cert="$SSL_DIR/$name.pem"
    local key="$SSL_DIR/$name.key"
    if cert_is_valid "$cert" && [ -s "$key" ]; then
        echo "mTLS client certificate already valid: $cert"
        return 0
    fi

    local tmp_key="${key}.tmp.$$"
    local tmp_csr="${DB_DIR}/${name}.csr.tmp.$$"
    local tmp_cert="${cert}.tmp.$$"
    if ! (umask 077 && openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
        -keyout "$tmp_key" -out "$tmp_csr" -subj "/CN=$name/O=TJG" >/dev/null 2>&1); then
        rm -f "$tmp_key" "$tmp_csr" "$tmp_cert"
        die "failed to generate client key/CSR for $name"
    fi
    if ! openssl ca -config "$CONF" -batch -days "$days" -notext \
        -in "$tmp_csr" -out "$tmp_cert" >/dev/null 2>&1; then
        rm -f "$tmp_key" "$tmp_csr" "$tmp_cert"
        die "failed to sign client certificate for $name"
    fi
    mv -f "$tmp_key" "$key"
    mv -f "$tmp_cert" "$cert"
    rm -f "$tmp_csr"
    chmod 600 "$key"
    chmod 644 "$cert"
    echo "issued mTLS client certificate: $cert ($days days)"
}

cmd_revoke() {
    local target="${1:-}"
    [ -n "$target" ] || die "revoke requires a client name or certificate path"
    require_openssl
    ensure_ca
    local cert="$target"
    if [ ! -f "$cert" ]; then
        validate_name "$target"
        cert="$SSL_DIR/$target.pem"
    fi
    [ -s "$cert" ] || die "client certificate not found: $cert"
    local serial
    serial="$(openssl x509 -in "$cert" -noout -serial 2>/dev/null | cut -d= -f2)"
    [ -n "$serial" ] || die "cannot read certificate serial: $cert"
    if ! openssl ca -config "$CONF" -batch -revoke "$cert" >/dev/null 2>&1; then
        if ! [ "$(awk -F '\t' -v serial="$serial" '$1 == "R" && tolower($4) == tolower(serial) { count++ } END { print count + 0 }' "$DB_DIR/index.txt")" -gt 0 ]; then
            die "failed to revoke certificate: $cert"
        fi
    fi
    generate_crl
    echo "revoked client certificate: $cert (CRL updated: $CRL_FILE)"
}

cmd_crl() {
    require_openssl
    ensure_ca
    generate_crl
    echo "mTLS CRL updated: $CRL_FILE"
}

cmd_status() {
    require_openssl
    ensure_ca
    if [ ! -s "$CRL_FILE" ]; then
        generate_crl
    fi
    openssl x509 -in "$CA_CERT" -noout -subject -dates
    openssl crl -in "$CRL_FILE" -noout -lastupdate -nextupdate
    local valid revoked
    valid="$(awk -F '\t' '$1 == "V" { count++ } END { print count + 0 }' "$DB_DIR/index.txt")"
    revoked="$(awk -F '\t' '$1 == "R" { count++ } END { print count + 0 }' "$DB_DIR/index.txt")"
    echo "issued(valid)=$valid revoked=$revoked"
}

cmd_selftest() {
    require_openssl
    local tmp script
    tmp="$(mktemp -d "${TMPDIR:-/tmp}/client-mtls-selftest.XXXXXX")"
    script="${BASH_SOURCE[0]}"
    trap "rm -rf '$tmp'" EXIT

    MTLS_SSL_DIR="$tmp" bash "$script" init >/dev/null
    MTLS_SSL_DIR="$tmp" bash "$script" issue client-a 30 >/dev/null
    openssl verify -crl_check -CAfile "$tmp/client-ca.pem" -CRLfile "$tmp/client-ca.crl" \
        "$tmp/client-a.pem" >/dev/null 2>&1 || die "selftest: issued certificate should verify"
    local serial1 serial2
    serial1="$(openssl x509 -in "$tmp/client-a.pem" -noout -serial)"

    MTLS_SSL_DIR="$tmp" bash "$script" revoke client-a >/dev/null
    if openssl verify -crl_check -CAfile "$tmp/client-ca.pem" -CRLfile "$tmp/client-ca.crl" \
        "$tmp/client-a.pem" >/dev/null 2>&1; then
        die "selftest: revoked certificate should be rejected by CRL"
    fi

    MTLS_SSL_DIR="$tmp" bash "$script" issue client-a 30 >/dev/null
    serial2="$(openssl x509 -in "$tmp/client-a.pem" -noout -serial)"
    [ "$serial1" != "$serial2" ] || die "selftest: re-issued certificate must use a new serial"
    openssl verify -crl_check -CAfile "$tmp/client-ca.pem" -CRLfile "$tmp/client-ca.crl" \
        "$tmp/client-a.pem" >/dev/null 2>&1 || die "selftest: re-issued certificate should verify"

    MTLS_SSL_DIR="$tmp" bash "$script" crl >/dev/null
    MTLS_SSL_DIR="$tmp" bash "$script" status >/dev/null
    echo "client mTLS selftest passed: issue -> verify -> revoke(CRL reject) -> reissue(new serial) -> status"
}

main() {
    local command="${1:-}"
    case "$command" in
        init) cmd_init ;;
        selftest) cmd_selftest ;;
        issue)
            shift
            cmd_issue "$@"
            ;;
        revoke)
            shift
            cmd_revoke "$@"
            ;;
        crl) cmd_crl ;;
        status) cmd_status ;;
        -h | --help | help) usage ;;
        *) usage ;;
    esac
}

main "$@"
