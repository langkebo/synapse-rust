#!/bin/bash
# ============================================================================
# 备份信封加密库（KEK/DEK，AES-256-CBC + HMAC-SHA256）
# ============================================================================
# 文件格式：
#   第 1 行: SYNAPSE-BACKUP-ENV-V1
#   第 2 行: base64(用 KEK 加密后的 32 字节随机 DEK)
#   第 3 行: hex(HMAC-SHA256(DEK, 密文))    —— encrypt-then-MAC
#   第 4 行起: AES-256-CBC(PBKDF2, SHA-256) 密文（含 Salted__ 头）
#
# KEK 来源（按优先级）：
#   BACKUP_ENCRYPTION_KEY_FILE - 密钥文件路径（>= 32 字节，建议 0600，openssl rand -base64 48 生成）
#   BACKUP_ENCRYPTION_KEY_REF  - SecretRef：env:VAR / file:PATH / kms:REF / hsm:REF
#                                kms:/hsm: 通过 SYNAPSE_AUTH_SECRETS_RESOLVER 外部解析器命令获取
#
# 依赖：openssl（支持 -pbkdf2 与 -mac HMAC）、base64、od、awk、mktemp。
# ============================================================================

BACKUP_ENCRYPTION_MAGIC="SYNAPSE-BACKUP-ENV-V1"

backup_crypto_fail() {
    echo "ERROR(backup_crypto): $*" >&2
    return 1
}

backup_crypto_require_tools() {
    local tool
    for tool in openssl base64 od awk mktemp; do
        command -v "$tool" >/dev/null 2>&1 || {
            backup_crypto_fail "required tool not found: $tool"
            return 1
        }
    done
}

# 输出 32 字节 DEK 的 hex（用于 openssl hmac 的 hexkey）。
backup_crypto_hex_of_file() {
    od -An -v -tx1 "$1" | tr -d ' \n'
}

# 把 SecretRef 指定的 KEK 解析到 $2（0600 文件），强制 >= 32 字节。
backup_crypto_write_kek() {
    local ref="$1" target="$2" secret=""
    case "$ref" in
        env:*)
            local name="${ref#env:}"
            [ -n "$name" ] || {
                backup_crypto_fail "empty env reference in BACKUP_ENCRYPTION_KEY_REF"
                return 1
            }
            secret="${!name:-}"
            ;;
        file:*)
            local key_path="${ref#file:}"
            [ -f "$key_path" ] && [ -r "$key_path" ] || {
                backup_crypto_fail "BACKUP_ENCRYPTION_KEY_REF file not readable: $key_path"
                return 1
            }
            secret="$(cat "$key_path")"
            ;;
        kms:* | hsm:*)
            local resolver="${SYNAPSE_AUTH_SECRETS_RESOLVER:-}"
            [ -n "$resolver" ] || {
                backup_crypto_fail "BACKUP_ENCRYPTION_KEY_REF using ${ref%%:*} requires SYNAPSE_AUTH_SECRETS_RESOLVER"
                return 1
            }
            command -v "$resolver" >/dev/null 2>&1 || {
                backup_crypto_fail "SYNAPSE_AUTH_SECRETS_RESOLVER command not found"
                return 1
            }
            secret="$("$resolver" "$ref")" || {
                backup_crypto_fail "secret resolver failed for ${ref%%:*} reference"
                return 1
            }
            ;;
        *)
            backup_crypto_fail "unsupported BACKUP_ENCRYPTION_KEY_REF (expected env/file/kms/hsm)"
            return 1
            ;;
    esac
    # 去掉解析器/文件末尾换行后再校验长度，避免把换行充当密钥熵。
    secret="${secret%$'\n'}"
    secret="${secret%$'\r'}"
    [ "${#secret}" -ge 32 ] || {
        backup_crypto_fail "backup encryption KEK must be at least 32 bytes"
        return 1
    }
    (umask 077 && printf '%s' "$secret" >"$target")
}

# 解析 KEK 到临时文件并输出其路径；调用方负责清理所在临时目录。
backup_crypto_resolve_kek_file() {
    local work="$1" kek_file="$1/kek"
    if [ -n "${BACKUP_ENCRYPTION_KEY_FILE:-}" ]; then
        local key_path="$BACKUP_ENCRYPTION_KEY_FILE"
        [ -f "$key_path" ] && [ -r "$key_path" ] || {
            backup_crypto_fail "BACKUP_ENCRYPTION_KEY_FILE not readable: $key_path"
            return 1
        }
        backup_crypto_write_kek "file:$key_path" "$kek_file" || return 1
    elif [ -n "${BACKUP_ENCRYPTION_KEY_REF:-}" ]; then
        backup_crypto_write_kek "$BACKUP_ENCRYPTION_KEY_REF" "$kek_file" || return 1
    else
        backup_crypto_fail "encryption requested but neither BACKUP_ENCRYPTION_KEY_FILE nor BACKUP_ENCRYPTION_KEY_REF is set"
        return 1
    fi
    printf '%s\n' "$kek_file"
}

# 加密：backup_crypto_encrypt <明文文件> <密文输出文件>
backup_crypto_encrypt() {
    local plain="$1" out="$2"
    backup_crypto_require_tools || return 1
    [ -s "$plain" ] || {
        backup_crypto_fail "plaintext backup not found or empty: $plain"
        return 1
    }
    local work kek_file dek_hex wrapped mac
    work="$(umask 077 && mktemp -d)" || return 1
    if ! kek_file="$(backup_crypto_resolve_kek_file "$work")"; then
        rm -rf "$work"
        return 1
    fi
    if ! openssl rand 32 >"$work/dek"; then
        rm -rf "$work"
        backup_crypto_fail "openssl rand failed"
        return 1
    fi
    if ! openssl enc -aes-256-cbc -pbkdf2 -iter 200000 -md sha256 -salt \
        -pass "file:$kek_file" -in "$work/dek" -out "$work/dek.wrapped"; then
        rm -rf "$work"
        backup_crypto_fail "DEK wrap failed"
        return 1
    fi
    if ! openssl enc -aes-256-cbc -pbkdf2 -iter 200000 -md sha256 -salt \
        -pass "file:$work/dek" -in "$plain" -out "$work/data.enc"; then
        rm -rf "$work"
        backup_crypto_fail "payload encryption failed"
        return 1
    fi
    dek_hex="$(backup_crypto_hex_of_file "$work/dek")"
    mac="$(openssl dgst -sha256 -mac HMAC -macopt "hexkey:$dek_hex" "$work/data.enc" | awk '{print $NF}')"
    [ "${#mac}" -eq 64 ] || {
        rm -rf "$work"
        backup_crypto_fail "failed to compute ciphertext HMAC"
        return 1
    }
    wrapped="$(base64 <"$work/dek.wrapped" | tr -d '\n')"
    {
        printf '%s\n' "$BACKUP_ENCRYPTION_MAGIC"
        printf '%s\n' "$wrapped"
        printf '%s\n' "$mac"
        cat "$work/data.enc"
    } >"$out"
    rm -rf "$work"
}

# 解密：backup_crypto_decrypt <密文文件> <明文输出文件>
backup_crypto_decrypt() {
    local in="$1" out="$2"
    backup_crypto_require_tools || return 1
    [ -s "$in" ] || {
        backup_crypto_fail "encrypted backup not found or empty: $in"
        return 1
    }
    local work kek_file magic wrapped mac dek_hex computed
    work="$(umask 077 && mktemp -d)" || return 1
    if ! kek_file="$(backup_crypto_resolve_kek_file "$work")"; then
        rm -rf "$work"
        return 1
    fi
    magic="$(head -n 1 "$in" | tr -d '\r')"
    wrapped="$(head -n 2 "$in" | tail -n 1 | tr -d '\r')"
    mac="$(head -n 3 "$in" | tail -n 1 | tr -d '\r')"
    tail -n +4 "$in" >"$work/data.enc"
    if [ "$magic" != "$BACKUP_ENCRYPTION_MAGIC" ]; then
        rm -rf "$work"
        backup_crypto_fail "unsupported encrypted backup format"
        return 1
    fi
    if [ -z "$wrapped" ] || [ -z "$mac" ]; then
        rm -rf "$work"
        backup_crypto_fail "encrypted backup header incomplete"
        return 1
    fi
    if ! printf '%s' "$wrapped" | base64 -d >"$work/dek.wrapped" 2>/dev/null; then
        rm -rf "$work"
        backup_crypto_fail "wrapped DEK is not valid base64"
        return 1
    fi
    if ! openssl enc -d -aes-256-cbc -pbkdf2 -iter 200000 -md sha256 \
        -pass "file:$kek_file" -in "$work/dek.wrapped" -out "$work/dek"; then
        rm -rf "$work"
        backup_crypto_fail "DEK unwrap failed (wrong KEK or corrupted backup)"
        return 1
    fi
    local dek_bytes
    dek_bytes="$(wc -c <"$work/dek" | tr -d '[:space:]')"
    if [ "$dek_bytes" -ne 32 ]; then
        rm -rf "$work"
        backup_crypto_fail "unwrapped DEK has wrong length"
        return 1
    fi
    dek_hex="$(backup_crypto_hex_of_file "$work/dek")"
    computed="$(openssl dgst -sha256 -mac HMAC -macopt "hexkey:$dek_hex" "$work/data.enc" | awk '{print $NF}')"
    if [ "$computed" != "$mac" ]; then
        rm -rf "$work"
        backup_crypto_fail "ciphertext HMAC mismatch (wrong key or tampered backup)"
        return 1
    fi
    if ! openssl enc -d -aes-256-cbc -pbkdf2 -iter 200000 -md sha256 \
        -pass "file:$work/dek" -in "$work/data.enc" -out "$out"; then
        rm -rf "$work"
        rm -f "$out"
        backup_crypto_fail "payload decryption failed"
        return 1
    fi
    rm -rf "$work"
}
