#!/bin/bash
# ============================================================================
# Database Backup Script
# ============================================================================
# 功能: 备份 PostgreSQL 数据库和 Redis 数据
# 使用: ./backup_database.sh
#
# 依赖: docker, pg_dump, gzip
# 环境变量:
#   BACKUP_DIR - 备份目录 (默认: ./backups，与仓库同级的持久目录)
#                ⚠️ 不要指向 /tmp：那是易失目录，重启/清理即丢备份。
#                生产上必须指向**数据卷之外**的挂载点（异地/对象存储见 BACKUP_OFFSITE_*）。
#   KEEP_DAYS  - 保留天数 (默认: 7)
#   PG_CONTAINER - PostgreSQL 容器名 (默认: synapse-postgres)
#   REDIS_CONTAINER - Redis 容器名 (默认: synapse-redis)
#   BACKUP_OFFSITE_REMOTE - 可选，rclone remote:path；设置后会把备份同步到异地
#   BACKUP_PUSHGATEWAY_URL - 可选，pushgateway 基址（如 http://127.0.0.1:9091）；
#                            设置后把"最近成功备份时间戳/体积"上报，供
#                            PostgresBackupStale / PostgresBackupMetricMissing 告警使用
#   BACKUP_MIN_BYTES - 备份体积下限 (默认: 1024)，低于它即判失败（防"空备份记成功"）
#   BACKUP_ENCRYPTION_KEY_FILE / BACKUP_ENCRYPTION_KEY_REF - 设置后对 PostgreSQL dump 做
#                        KEK/DEK 信封加密（AES-256-CBC + HMAC-SHA256），回读校验后删除明文；
#                        KEY_REF 支持 env:/file:/kms:/hsm:（kms/hsm 需 SYNAPSE_AUTH_SECRETS_RESOLVER）
#   BACKUP_ALLOW_PLAINTEXT_OFFSITE - 默认 false；设置 BACKUP_OFFSITE_REMOTE 但未配置加密时直接失败，
#                        只有显式设为 true 才允许明文异地同步
#
# Crontab 示例 (每日凌晨 2 点执行):
# SCRIPT_DIR=/path/to/synapse-rust/scripts
# 0 2 * * * ${SCRIPT_DIR}/backup_database.sh >> /var/log/db_backup.log 2>&1
# ============================================================================

# ⚠️ `pipefail` 不可省：本脚本用 `docker exec … pg_dump | …` 这类管道。
# 没有它时管道退出码取自**最后一个命令**，`if` 又会屏蔽 `set -e` —— 实测（2026-10-15）
# pg_dump 失败会产出**空备份**并打印 "backup completed"，即"静默空备份"。
# 详见 docs/audit/DB_REVIEW_2026-10-15.md §1 与 DB_OPTIMIZATION_PLAN_2026-10-15.md §B1.3。
set -eo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=ops/backup_crypto.sh
source "$SCRIPT_DIR/ops/backup_crypto.sh"

# 配置
# ⚠️ 默认值从 /tmp/backups 改为仓库同级 ./backups：/tmp 是易失目录（重启/系统清理即丢），
# 而备份的全部价值就是"数据没了它还在"。生产请显式指向数据卷之外的挂载点。
BACKUP_DIR="${BACKUP_DIR:-./backups}"
KEEP_DAYS="${KEEP_DAYS:-7}"
PG_CONTAINER="${PG_CONTAINER:-synapse-postgres}"
REDIS_CONTAINER="${REDIS_CONTAINER:-synapse-redis}"
COMPRESS="${COMPRESS:-true}"
# 体积下限：低于它即判失败（空库场景用 BACKUP_MIN_BYTES=1 显式放行，而不是默认放行）
BACKUP_MIN_BYTES="${BACKUP_MIN_BYTES:-1024}"
# 异地同步（可选）：设置后调用 rclone；未设置时**显式打印 SKIP**，不静默跳过
BACKUP_OFFSITE_REMOTE="${BACKUP_OFFSITE_REMOTE:-}"
# pushgateway 上报（可选）：备份新鲜度告警的数据源；未设置时**显式打印 SKIP**
BACKUP_PUSHGATEWAY_URL="${BACKUP_PUSHGATEWAY_URL:-}"
BACKUP_PUSHGATEWAY_JOB="${BACKUP_PUSHGATEWAY_JOB:-synapse_backup}"

# 日期格式
DATE=$(date +%Y%m%d_%H%M%S)
# 日志跟随 BACKUP_DIR（而不是独立的 /tmp/backups）：否则"备份目录改了、日志还写易失目录"，
# 且 LOG_FILE 的目录必须在**第一条日志之前**就存在 —— 旧版把它放在 main() 里 mkdir，
# 于是 `/tmp/backups` 不存在时脚本在第一条 log_info 就因 set -e 退出（实测 2026-10-15，
# 新旧版都会，属既有缺陷）。下面这行把它前置。
LOG_FILE="${LOG_FILE:-$BACKUP_DIR/backup.log}"
mkdir -p "$(dirname "$LOG_FILE")" 2>/dev/null || true

# 颜色输出
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

# ----------------------------------------------------------------------------
# 函数定义
# ----------------------------------------------------------------------------

log_info() {
    echo -e "${BLUE}[INFO]${NC} $(date '+%Y-%m-%d %H:%M:%S') - $1"
    echo "[INFO] $(date '+%Y-%m-%d %H:%M:%S') - $1" >>"$LOG_FILE"
}

log_success() {
    echo -e "${GREEN}[SUCCESS]${NC} $(date '+%Y-%m-%d %H:%M:%S') - $1"
    echo "[SUCCESS] $(date '+%Y-%m-%d %H:%M:%S') - $1" >>"$LOG_FILE"
}

log_warning() {
    echo -e "${YELLOW}[WARNING]${NC} $(date '+%Y-%m-%d %H:%M:%S') - $1"
    echo "[WARNING] $(date '+%Y-%m-%d %H:%M:%S') - $1" >>"$LOG_FILE"
}

log_error() {
    echo -e "${RED}[ERROR]${NC} $(date '+%Y-%m-%d %H:%M:%S') - $1"
    echo "[ERROR] $(date '+%Y-%m-%d %H:%M:%S') - $1" >>"$LOG_FILE"
}

cleanup() {
    local exit_code=$?
    if [ $exit_code -ne 0 ]; then
        log_error "Backup script failed with exit code $exit_code"
    fi
    exit $exit_code
}

trap cleanup EXIT

# ----------------------------------------------------------------------------
# 主流程
# ----------------------------------------------------------------------------

main() {
    log_info "=========================================="
    log_info "Database Backup Script Started"
    log_info "=========================================="
    log_info "Backup directory: $BACKUP_DIR"
    log_info "Keep days: $KEEP_DAYS"
    log_info "Date: $DATE"
    echo ""

    # 创建备份目录
    mkdir -p "$BACKUP_DIR"
    mkdir -p "$(dirname "$LOG_FILE")"

    # 检查 docker 是否可用
    if ! docker ps --format '{{.Names}}' | grep -q "$PG_CONTAINER"; then
        log_error "PostgreSQL container '$PG_CONTAINER' is not running"
        exit 1
    fi

    # ----------------------------------------------------------------------------
    # PostgreSQL 备份
    # ----------------------------------------------------------------------------
    log_info "Starting PostgreSQL backup..."

    PG_BACKUP_FILE="$BACKUP_DIR/synapse_pg_${DATE}.dump"

    # `pg_dump -Fc` 输出**已经是压缩的自定义格式**（外层再 gzip 属重复压缩），故直接落盘。
    # ⚠️ 用**重定向**而不是管道：退出码来自 pg_dump 本身；也**不吞 stderr** ——
    #    `2>/dev/null` 会让"认证失败 / 库不存在 / 权限不足"这些真正原因彻底消失。
    if docker exec "$PG_CONTAINER" pg_dump -U synapse -d synapse -Fc -b >"$PG_BACKUP_FILE"; then
        PG_BACKUP_FINAL="$PG_BACKUP_FILE"
    else
        log_error "PostgreSQL backup failed: pg_dump 非零退出"
        exit 1
    fi

    # ① 体积下限：防"命令成功但产物为空"（这正是修复前的故障形态）
    PG_BYTES=$(wc -c <"$PG_BACKUP_FINAL" | tr -d '[:space:]')
    if [ "$PG_BYTES" -lt "$BACKUP_MIN_BYTES" ]; then
        log_error "PostgreSQL backup too small: ${PG_BYTES}B < ${BACKUP_MIN_BYTES}B（疑似空备份），判失败"
        log_error "  （空库场景请显式设 BACKUP_MIN_BYTES=1 放行，而不是让本检查默认放行）"
        exit 1
    fi

    # ② 可读性校验：自定义格式归档必须能被 pg_restore 列出目录（廉价校验，秒级）
    if ! docker exec -i "$PG_CONTAINER" pg_restore --list <"$PG_BACKUP_FINAL" >/dev/null 2>&1; then
        log_error "PostgreSQL backup is not restorable（pg_restore --list 失败）: $PG_BACKUP_FINAL"
        exit 1
    fi

    # ③ 可选信封加密：配置了 KEK 即启用；启用后回读解密比对，再删除明文 dump。
    local encrypt_backup=false
    if [ -n "${BACKUP_ENCRYPTION_KEY_FILE:-}" ] || [ -n "${BACKUP_ENCRYPTION_KEY_REF:-}" ]; then
        encrypt_backup=true
    fi
    if [ -n "$BACKUP_OFFSITE_REMOTE" ] && [ "$encrypt_backup" != true ] && [ "${BACKUP_ALLOW_PLAINTEXT_OFFSITE:-false}" != "true" ]; then
        log_error "异地同步要求先加密备份：请设置 BACKUP_ENCRYPTION_KEY_FILE 或 BACKUP_ENCRYPTION_KEY_REF"
        log_error "  （仅显式接受明文异地风险时才设 BACKUP_ALLOW_PLAINTEXT_OFFSITE=true）"
        exit 1
    fi
    if [ "$encrypt_backup" = true ]; then
        PG_ENCRYPTED_FILE="${PG_BACKUP_FILE}.enc"
        PG_VERIFY_FILE="${PG_BACKUP_FILE}.verify"
        if ! backup_crypto_encrypt "$PG_BACKUP_FILE" "$PG_ENCRYPTED_FILE"; then
            log_error "PostgreSQL backup encryption failed"
            exit 1
        fi
        if ! backup_crypto_decrypt "$PG_ENCRYPTED_FILE" "$PG_VERIFY_FILE" || ! cmp -s "$PG_BACKUP_FILE" "$PG_VERIFY_FILE"; then
            rm -f "$PG_ENCRYPTED_FILE" "$PG_VERIFY_FILE"
            log_error "加密备份回读校验失败（解密结果与原始 dump 不一致），已清理产物"
            exit 1
        fi
        rm -f "$PG_VERIFY_FILE" "$PG_BACKUP_FILE"
        PG_BACKUP_FINAL="$PG_ENCRYPTED_FILE"
        PG_BYTES=$(wc -c <"$PG_BACKUP_FINAL" | tr -d '[:space:]')
        log_success "PostgreSQL backup encrypted (KEK/DEK envelope): $PG_BACKUP_FINAL"
    fi

    log_success "PostgreSQL backup completed: $PG_BACKUP_FINAL"

    # 记录备份文件大小
    PG_SIZE=$(du -h "$PG_BACKUP_FINAL" | cut -f1)
    log_info "PostgreSQL backup size: $PG_SIZE (${PG_BYTES} bytes)"

    # ----------------------------------------------------------------------------
    # Redis 备份
    # ----------------------------------------------------------------------------
    log_info "Starting Redis backup..."

    REDIS_BACKUP_FILE="$BACKUP_DIR/synapse_redis_${DATE}.rdb"
    REDIS_BACKUP_COMPRESSED="${REDIS_BACKUP_FILE}.gz"

    # Redis BGSAVE 触发后台保存
    docker exec "$REDIS_CONTAINER" redis-cli BGSAVE 2>/dev/null || true

    # 等待保存完成 (最多 30 秒)
    for i in $(seq 1 30); do
        if docker exec "$REDIS_CONTAINER" redis-cli LASTSAVE 2>/dev/null | grep -q "^1"; then
            sleep 1
            break
        fi
        sleep 1
    done

    # 复制 Redis dump 文件
    if docker cp "$REDIS_CONTAINER:/data/dump.rdb" "/tmp/synapse_redis_${DATE}.rdb" 2>/dev/null; then
        if [ "$COMPRESS" = "true" ]; then
            gzip -c "/tmp/synapse_redis_${DATE}.rdb" >"$REDIS_BACKUP_COMPRESSED"
            rm -f "/tmp/synapse_redis_${DATE}.rdb"
            log_success "Redis backup completed: $REDIS_BACKUP_COMPRESSED"
            REDIS_BACKUP_FINAL="$REDIS_BACKUP_COMPRESSED"
        else
            mv "/tmp/synapse_redis_${DATE}.rdb" "$REDIS_BACKUP_FILE"
            log_success "Redis backup completed: $REDIS_BACKUP_FILE"
            REDIS_BACKUP_FINAL="$REDIS_BACKUP_FILE"
        fi
    else
        log_warning "Redis backup failed, Redis may not support backup"
        REDIS_BACKUP_FINAL=""
    fi

    # ----------------------------------------------------------------------------
    # 异地同步（可选；未配置时**显式 SKIP**，绝不静默跳过）
    # ----------------------------------------------------------------------------
    if [ -n "$BACKUP_OFFSITE_REMOTE" ]; then
        log_info "Offsite sync → $BACKUP_OFFSITE_REMOTE ..."
        if command -v rclone >/dev/null 2>&1 && rclone copy "$PG_BACKUP_FINAL" "$BACKUP_OFFSITE_REMOTE/"; then
            log_success "Offsite sync completed"
        else
            # 失败必须非零退出：本机备份成功但异地没成功，等于"主机损毁仍然全失"，
            # 这种情况报绿会让运维误以为有异地副本。
            log_error "异地同步失败（本机备份仍在，但本机损毁即全失）: $BACKUP_OFFSITE_REMOTE"
            exit 1
        fi
    else
        log_warning "SKIP offsite sync：未设置 BACKUP_OFFSITE_REMOTE —— 备份与数据同机，主机损毁会同时丢失两者"
    fi

    # ----------------------------------------------------------------------------
    # 清理旧备份
    # ----------------------------------------------------------------------------
    log_info "Cleaning up backups older than $KEEP_DAYS days..."

    # 清理 PostgreSQL 备份
    find "$BACKUP_DIR" -name "synapse_pg_*" -type f -mtime +"$KEEP_DAYS" -delete 2>/dev/null || true

    # 清理 Redis 备份
    find "$BACKUP_DIR" -name "synapse_redis_*" -type f -mtime +"$KEEP_DAYS" -delete 2>/dev/null || true

    # 清理旧的日志文件
    find "$(dirname "$LOG_FILE")" -name "backup.log*" -type f -mtime +"$KEEP_DAYS" -delete 2>/dev/null || true

    log_info "Cleanup completed"

    # ----------------------------------------------------------------------------
    # 列出当前备份
    # ----------------------------------------------------------------------------
    echo ""
    log_info "Current backups:"
    echo "----------------------------------------"
    ls -lh "$BACKUP_DIR"/synapse_* 2>/dev/null | tail -20 || log_info "No backups found"
    echo "----------------------------------------"

    # ----------------------------------------------------------------------------
    # 生成备份清单
    # ----------------------------------------------------------------------------
    MANIFEST_FILE="$BACKUP_DIR/backup_manifest_${DATE}.txt"
    local restore_section
    if [ "$encrypt_backup" = true ]; then
        restore_section="# 1) 解密（KEK 通过 BACKUP_ENCRYPTION_KEY_FILE 或 BACKUP_ENCRYPTION_KEY_REF 提供）
source scripts/ops/backup_crypto.sh
backup_crypto_decrypt \"$PG_BACKUP_FINAL\" /tmp/synapse_restore.dump
# 2) 恢复
docker exec -i $PG_CONTAINER pg_restore -U synapse -d synapse --clean --if-exists < /tmp/synapse_restore.dump
rm -f /tmp/synapse_restore.dump"
    else
        restore_section="docker exec -i $PG_CONTAINER pg_restore -U synapse -d synapse --clean --if-exists < $PG_BACKUP_FINAL"
    fi
    cat >"$MANIFEST_FILE" <<EOF
# Database Backup Manifest
# Date: $DATE
# Generated: $(date '+%Y-%m-%d %H:%M:%S')

## PostgreSQL Backup
File: $PG_BACKUP_FINAL
Size: $PG_SIZE
Compressed: $COMPRESS
Encrypted: $encrypt_backup (KEK/DEK envelope, AES-256-CBC + HMAC-SHA256)

## Redis Backup
File: $REDIS_BACKUP_FINAL
Compressed: $COMPRESS

## Backup Command
docker exec $PG_CONTAINER pg_dump -U synapse -d synapse -Fc -b > ${PG_BACKUP_FILE}
体积下限检查: >= ${BACKUP_MIN_BYTES} bytes
可读性校验: docker exec -i $PG_CONTAINER pg_restore --list < ${PG_BACKUP_FILE}

## Restore Command
$restore_section

## Offsite
Remote: ${BACKUP_OFFSITE_REMOTE:-<未配置：备份与数据同机>}

## Metadata
PostgreSQL Version: $(docker exec "$PG_CONTAINER" psql -V 2>/dev/null || echo "unknown")
Redis Version: $(docker exec "$REDIS_CONTAINER" redis-cli INFO server 2>/dev/null | grep redis_version || echo "unknown")
Backup Host: $(hostname)
EOF

    log_success "Backup manifest created: $MANIFEST_FILE"

    # ----------------------------------------------------------------------------
    # 上报备份新鲜度到 pushgateway（可选；供 PostgresBackupStale 告警使用）
    # ----------------------------------------------------------------------------
    # 为什么必须上报：Prometheus 只能看见"被采集到的时序"。备份是外部定时任务，
    # 没有天然导出器 —— 不上报就等于**没有**这条监控（而且看起来一切正常）。
    if [ -n "$BACKUP_PUSHGATEWAY_URL" ]; then
        local ts
        ts=$(date +%s)
        if command -v curl >/dev/null 2>&1 &&
            printf '# TYPE synapse_backup_last_success_timestamp_seconds gauge\nsynapse_backup_last_success_timestamp_seconds %s\n# TYPE synapse_backup_last_size_bytes gauge\nsynapse_backup_last_size_bytes %s\n' \
                "$ts" "$PG_BYTES" |
            curl -fsS --data-binary @- "${BACKUP_PUSHGATEWAY_URL%/}/metrics/job/${BACKUP_PUSHGATEWAY_JOB}" >/dev/null; then
            log_success "已上报备份新鲜度到 pushgateway（ts=${ts}, size=${PG_BYTES}B）"
        else
            # 备份**本身是成功的**，这里失败只影响可观测性；但"以为有监控其实没有"比
            # "没有监控"更危险，所以在显式配置了 URL 的情况下判失败。
            log_error "上报 pushgateway 失败：备份已成功，但『备份新鲜度』告警将失去数据源"
            exit 1
        fi
    else
        log_warning "SKIP pushgateway 上报：未设置 BACKUP_PUSHGATEWAY_URL —— 备份新鲜度告警没有数据源（等于这条监控不存在）"
    fi

    # ----------------------------------------------------------------------------
    # 完成
    # ----------------------------------------------------------------------------
    echo ""
    log_info "=========================================="
    log_success "Database Backup Completed Successfully"
    log_info "=========================================="
    log_info "All backups are stored in: $BACKUP_DIR"
    echo ""
}

# 运行主函数
main "$@"
