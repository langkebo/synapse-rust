#!/bin/bash
# =============================================================================
# synapse-rust 一键重建与部署脚本
# =============================================================================
# 支持按需部署：通过交互式菜单或 ENABLED_EXTENSIONS 环境变量选择启用哪些扩展功能。
#
# ⚠️ 选中的扩展**只影响编译期的 feature 集**（`--features …`），**不裁剪数据库**：
#    迁移恒为完整的 `migrations/00000000_unified_schema_v12.sql`（unified baseline），
#    不存在"按扩展挑迁移脚本"这一步。原文这里写的是"仅应用对应的数据库迁移脚本"，
#    但 `docker/deploy/scripts/container-migrate.sh` 与 `docker/db_migrate.sh` 都不读
#    `ENABLED_EXTENSIONS`（实测 0 命中）—— 那句承诺从来没被实现，2026-10-30 改成事实描述。
#    实际后果：`--core-only` 得到的是"少 12 项能力、但 schema 仍然全量"的库；
#    若真的需要小 schema，得另外维护一套裁剪迁移，目前没有。
#    （`run_migrations()` 仍把 `ENABLED_EXTENSIONS` 当 `-e` 传给 migrator 容器，
#      那是历史遗留的无效参数 —— 两个迁移脚本都不读它。保留只为不动容器命令行形状。）
#
# 用法:
#   ./deploy.sh                   # 交互式选择功能
#   ./deploy.sh --all             # 部署所有功能（跳过交互）
#   ./deploy.sh --core-private-chat # 部署核心私密聊天能力（默认推荐）
#   ./deploy.sh --core-only       # 仅部署核心 Matrix 功能
#   ./deploy.sh --features LIST   # 部署指定功能（逗号分隔）
#   ./deploy.sh --skip-build      # 跳过编译与镜像构建
#   ./deploy.sh --install-deps    # 自动安装缺失依赖 (brew/apt/yum)
#   ./deploy.sh --no-turn         # 跳过本地 coturn TURN 检查
#   ./deploy.sh --no-monitoring   # 跳过监控栈启动（prometheus/grafana/...）
#   ./deploy.sh --image REF       # 使用指定的远程镜像（跳过本地构建，自动 pull）
#   ./deploy.sh --keep-images     # 保留历史项目镜像（默认全量删除旧镜像）
#   ./deploy.sh --fresh-build     # 强制全量重建镜像（--no-cache，默认行为）
#   ./deploy.sh --reuse-cache     # 复用 Docker 层缓存（源码未变则跳过重新编译）
#   ./deploy.sh --mirror-url mirrors.aliyun.com # apt 镜像（默认 deb.debian.org 不可达时）
#   ./deploy.sh --cargo-registry https://rsproxy.cn/ # cargo 源（默认 crates.io 官方；国内加速用）
#   ./deploy.sh --no-strict-warnings # 未知 WARNING 不阻断部署（默认阻断）
#   ./deploy.sh --no-rollback     # 失败时不自动回滚（默认自动回滚）
#   ./deploy.sh --restore-db-on-rollback # 回滚时**同时**把数据库还原到部署前备份
#                                 # （默认只回滚镜像；仅当本次失败确由不可逆迁移引起时才用）
#   ./deploy.sh --stop-timeout 30 # 容器优雅停止(SIGTERM)等待秒数，默认 30
#   ./deploy.sh --provision-secrets # 显式一次性预置/校验固定密钥与证书（不启动/重建服务）
#
# 完整流程: 环境检查 → 依赖安装(可选) → 配置检查 → 功能选择 → 目录准备 →
#           SSL 证书自动生成 → 应用数据密钥( megolm.key )准备 → /etc/hosts 检查 →
#           本地 coturn 检查/启动 →
#           部署前备份 → 缓存清理 → 项目编译 → 容器优雅停止 →
#           移除旧部署 → 旧镜像清理 → 镜像构建 → 服务启动(含迁移) →
#           数据库连接验证 → DB 版本一致性校验 → 健康/HTTPS 验证 →
#           日志告警分析 → 监控栈启动 → 状态与访问信息
#
# 可靠性: 全部步骤经 run_step 包装，失败时打印失败的步骤/命令/行号/退出码，
#         并按 ROLLBACK_ENABLED 自动回滚（默认只恢复旧镜像标签 + 以旧镜像重启服务；
#         **数据库只在显式 --restore-db-on-rollback 时才还原**——因为多数失败
#         （nginx 健康检查超时、HTTPS 验证失败）与数据库无关，无条件还原会把
#         整个部署窗口内的写入一起丢掉）；任一步骤失败即停止后续步骤，避免半成品部署。
#
# 可用扩展功能:
#   friends, voice-extended,
#   beacons, voip-tracking, widgets, server-notifications,
#   burn-after-read, privacy-ext, external-services
# =============================================================================

set -Eeuo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
CYAN='\033[0;36m'
BOLD='\033[1m'
NC='\033[0m'

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
DEPLOY_ROOT="$SCRIPT_DIR"
LOG_DIR="$DEPLOY_ROOT/logs"
TIMESTAMP="$(date +%Y%m%d_%H%M%S)"
LOG_FILE="$LOG_DIR/deploy_${TIMESTAMP}.log"
LOG_PIPE=""
LOG_TEE_PID=""

# 部署开始时间（Unix 秒），日志门禁用它作为 `compose logs --since` 的下界。
# 为什么不用 `--tail=400`：那只覆盖启动窗口，健康检查之后才出现的运行期
# ERROR（例如 /state 的 500）全在视野之外（问题清单 §1.5 第 2 点）。
DEPLOY_START_EPOCH="${DEPLOY_START_EPOCH:-$(date +%s)}"

ROLLBACK_BACKUP=""
ROLLBACK_IMAGE_TAG=""
ROLLBACK_ENABLED=true
# 回滚时是否同时还原数据库。默认 false：多数失败（nginx 健康检查超时、HTTPS 验证
# 失败、日志告警）与数据库无关，无条件还原会连同部署窗口内的写入一起丢掉。
# 仅当失败确由不可逆迁移引起（rename/drop 等）时才用 --restore-db-on-rollback。
RESTORE_DB_ON_ROLLBACK=false
DEPLOYMENT_PHASE="initialization"
ROLLBACK_IN_PROGRESS=false
SKIP_BUILD=false
REMOTE_IMAGE=""
USE_REMOTE_IMAGE=false
INSTALL_DEPS=false
CHECK_TURN=true
# 仅显式 `--provision-secrets` 允许首次预置缺失的固定密钥/证书；
# 常规部署必须 fail-closed，不得在重建/清缓存/换机时静默生成新值。
PROVISION_SECRETS_ONLY=false
# 监控栈（prometheus/alertmanager/grafana/node-exporter/alert-handler）随部署启动。
# 它是**非致命**步骤：失败只告警，不触发核心栈回滚（监控不在对外服务关键路径上）。
CHECK_MONITORING="${CHECK_MONITORING:-true}"
# 旧项目镜像清理：默认全量删除（保留当前镜像与本次回滚标签）
KEEP_IMAGES=false
# 镜像层缓存策略：默认 `--no-cache` 全量重建（历史行为）。
# `--reuse-cache` 或 `DOCKER_BUILD_NO_CACHE=false` 时复用层缓存：源码/依赖未变时
# 构建层直接命中，不会重新编译 —— 这是内容寻址的，源码变化必然让对应层失效，
# 不会拿到陈旧二进制。显式开关是为了避免"为什么部署这么快、是不是没编译"的疑问。
REUSE_BUILD_CACHE=false
if [ "${DOCKER_BUILD_NO_CACHE:-true}" != "true" ]; then
    REUSE_BUILD_CACHE=true
fi
# apt 源镜像主机（传给 Dockerfile 的 MIRROR_URL；空则用默认 deb.debian.org）。
# 本机实测 deb.debian.org 的 IPv4 不可达时，全量重建会卡在 tools 阶段的 apt-get；
# 用 `--mirror-url mirrors.aliyun.com` 或 `MIRROR_URL=...` 即可绕过。
BUILD_MIRROR_URL="${MIRROR_URL:-}"
# cargo 源（sparse index 地址，不含 sparse+ 前缀）。默认 crates.io 官方源：仓库级
# .cargo/config.toml 自 2026-12-08 起不再重定向镜像（GitHub runner 拉取 rsproxy.cn 超时）。
# 中国大陆构建可传 `--cargo-registry https://rsproxy.cn/` 等镜像加速。
BUILD_CARGO_REGISTRY="${CARGO_REGISTRY:-}"
# 未知 WARNING 是否阻断部署：默认阻断（部署门禁要求"日志无未知告警"）
STRICT_WARNINGS="${STRICT_WARNINGS:-true}"
# 容器优雅停止（SIGTERM）等待秒数
STOP_TIMEOUT="${STOP_TIMEOUT:-30}"
# 表数漂移容忍阈值，与 schema_health_check 的 DB-02 检查保持一致(±10)
DB_DRIFT_TOLERANCE="${DB_DRIFT_TOLERANCE:-10}"
# 当前步骤与已完成步骤（用于失败上下文与回滚决策）
CURRENT_STEP=""
COMPLETED_STEPS=()
# ensure_ssl_certs 是否真的重新签发了证书。coturn 只在启动时把证书读进内存，
# 文件换了不会生效，所以要靠这个标记在 TURN 检查步骤里重建容器。
SSL_CERTS_REGENERATED=false

# Extension features — order matches Cargo.toml
ALL_EXTENSIONS=(
    friends
    voice-extended
    beacons
    voip-tracking
    widgets
    server-notifications
    burn-after-read
    privacy-ext
    external-services
)

EXTENSION_DESCRIPTIONS=(
    "好友系统 (好友请求、好友分组)"
    "语音消息扩展 (语音消息录制/播放)"
    "位置信标 (实时位置共享)"
    "VoIP 通话追踪 (通话会话、MatrixRTC)"
    "Widget 小组件"
    "服务器通知系统"
    "阅后即焚消息"
    "隐私扩展 (已读回执控制、在线状态隐藏)"
    "外部服务集成 (Webhook 通知)"
)

# Default product mode: preserve the private chat core while slimming optional
# modules from the default deployment shape.
CORE_PRIVATE_CHAT_EXTENSIONS="friends,burn-after-read"

# Will be set by parse_args or select_features
ENABLED_EXTENSIONS="${ENABLED_EXTENSIONS:-}"

cd "$DEPLOY_ROOT"

log_info() {
    echo -e "${BLUE}[INFO]${NC} $*"
}

log_success() {
    echo -e "${GREEN}[SUCCESS]${NC} $*"
}

log_warning() {
    echo -e "${YELLOW}[WARNING]${NC} $*"
}

log_error() {
    echo -e "${RED}[ERROR]${NC} $*" >&2
}

compose() {
    if command -v docker-compose >/dev/null 2>&1; then
        docker-compose "$@"
    else
        docker compose "$@"
    fi
}

# =============================================================================
# CLI argument parsing
# =============================================================================

parse_args() {
    while [ $# -gt 0 ]; do
        case "$1" in
            --all)
                ENABLED_EXTENSIONS="all"
                ;;
            --core-private-chat)
                ENABLED_EXTENSIONS="$CORE_PRIVATE_CHAT_EXTENSIONS"
                ;;
            --core-only)
                ENABLED_EXTENSIONS="none"
                ;;
            --features)
                shift
                ENABLED_EXTENSIONS="${1:?'--features 需要参数，如: friends,voice-extended'}"
                ;;
            --skip-build)
                SKIP_BUILD=true
                ;;
            --install-deps)
                INSTALL_DEPS=true
                ;;
            --no-turn)
                CHECK_TURN=false
                ;;
            --provision-secrets)
                PROVISION_SECRETS_ONLY=true
                ;;
            --no-monitoring)
                CHECK_MONITORING=false
                ;;
            --keep-images)
                KEEP_IMAGES=true
                ;;
            --fresh-build)
                REUSE_BUILD_CACHE=false
                ;;
            --reuse-cache)
                REUSE_BUILD_CACHE=true
                ;;
            --mirror-url)
                shift
                BUILD_MIRROR_URL="${1:?'--mirror-url 需要参数，如: mirrors.aliyun.com'}"
                ;;
            --cargo-registry)
                shift
                BUILD_CARGO_REGISTRY="${1:?'--cargo-registry 需要参数，如: https://index.crates.io/'}"
                ;;
            --no-strict-warnings)
                STRICT_WARNINGS=false
                ;;
            --strict-warnings)
                STRICT_WARNINGS=true
                ;;
            --no-rollback)
                ROLLBACK_ENABLED=false
                ;;
            --restore-db-on-rollback)
                RESTORE_DB_ON_ROLLBACK=true
                ;;
            --stop-timeout)
                shift
                STOP_TIMEOUT="${1:?'--stop-timeout 需要参数，如: 30'}"
                ;;
            --image)
                shift
                REMOTE_IMAGE="${1:?'--image 需要参数，如: docker.io/vmuser232922/mysynapse:latest'}"
                USE_REMOTE_IMAGE=true
                SKIP_BUILD=true
                ;;
            --help | -h)
                show_usage
                exit 0
                ;;
            *)
                log_error "未知参数: $1"
                show_usage
                exit 1
                ;;
        esac
        shift
    done
}

show_usage() {
    cat <<'EOF'
用法: deploy.sh [选项]

选项:
  --all             部署所有功能（包含全部扩展，跳过交互选择）
  --core-private-chat 部署核心私密聊天能力（friends + burn-after-read）
  --core-only       仅部署核心 Matrix 功能（不含任何扩展）
  --features LIST   部署指定扩展功能（逗号分隔）
  --skip-build      跳过 cargo build 和 Docker 镜像构建
  --install-deps    自动安装缺失的依赖 (macOS: brew / Linux: apt/yum)
  --no-turn         跳过本地 coturn TURN 服务检查与启动
  --no-monitoring   跳过监控栈启动（prometheus/alertmanager/grafana/node-exporter/alert-handler）
  --image REF       使用指定的远程镜像（自动 docker pull，跳过本地构建）
  --keep-images     保留历史项目镜像（默认删除所有旧项目镜像以释放空间）
  --fresh-build     强制全量重建镜像（--no-cache，默认行为；含 cargo build 在内所有层重跑）
  --reuse-cache     复用 Docker 层缓存（等价 DOCKER_BUILD_NO_CACHE=false）：源码/依赖
                    未变时构建层直接命中、不会重新编译，源码变化仍会自动失效
  --mirror-url HOST apt 源镜像主机（传给 Dockerfile 的 MIRROR_URL，默认 deb.debian.org；
                    deb.debian.org IPv4 不可达导致全量重建卡 apt 时用 mirrors.aliyun.com）
  --cargo-registry URL cargo sparse index 地址（默认 crates.io 官方；国内加速传
                    https://rsproxy.cn/ 等镜像）
  --no-strict-warnings 未知 WARNING 仅提示、不阻断部署（默认阻断）
  --strict-warnings 未知 WARNING 阻断部署（默认行为）
  --no-rollback     失败时不自动回滚（默认自动回滚）
  --restore-db-on-rollback
                    回滚时同时把数据库还原到部署前备份（默认**只回滚镜像**）。
                    仅在失败确由不可逆迁移（rename/drop）引起时才使用——否则会把
                    整个部署窗口内写入的消息/事件一起丢掉。
  --stop-timeout N  容器优雅停止(SIGTERM)等待秒数，默认 30
  --help            显示帮助信息

如果不指定功能参数，脚本将显示交互式功能选择菜单。
也可通过 .env 中的 ENABLED_EXTENSIONS 变量预设。

可用扩展功能:
  friends              好友系统
  voice-extended       语音消息扩展
  beacons              位置信标
  voip-tracking        VoIP 通话追踪
  widgets              Widget 小组件
  server-notifications 服务器通知
  burn-after-read      阅后即焚
  privacy-ext          隐私扩展
  external-services    外部服务集成

注意: --image / --skip-build 会复用已有镜像，此时上面的 feature 选择不生效。
EOF
}

# =============================================================================
# Interactive feature selection
# =============================================================================

# 归一 feature 选择值：把 `core-private-chat` 别名展开为 `friends,burn-after-read`。
# 两者当前构建产物等价——三层 crate 的 core-private-chat 都恰好等于
# friends + burn-after-read（根 Cargo.toml 额外挂的 synapse-web/core-private-chat
# 展开后无新增成员）。归一的意义有二：① 摘要与交互式菜单 [0] 显示一致，不会被
# 误标为"自定义"；② 将来 core-private-chat 增删成员时只需维护这一处映射。
normalize_extensions() {
    local value="$1"
    if [ "$value" = "core-private-chat" ]; then
        echo "$CORE_PRIVATE_CHAT_EXTENSIONS"
    else
        echo "$value"
    fi
}

# 校验以逗号分隔的 feature 名是否都在 ALL_EXTENSIONS 白名单内。
# 空值 / all / none 为合法哨兵值。未在白名单内即报错返回非零。
validate_extensions() {
    local value="$1"
    case "$value" in
        "" | all | none)
            return 0
            ;;
    esac

    local ext candidate known
    local IFS=','
    for ext in $value; do
        ext="$(echo "$ext" | tr -d '[:space:]')"
        [ -z "$ext" ] && continue
        known=false
        for candidate in "${ALL_EXTENSIONS[@]}"; do
            if [ "$ext" = "$candidate" ]; then
                known=true
                break
            fi
        done
        if [ "$known" != "true" ]; then
            log_error "未知扩展 feature: '$ext'"
            log_error "可用值: ${ALL_EXTENSIONS[*]}"
            return 1
        fi
    done
    return 0
}

select_features() {
    # 归一 + 白名单校验：.env 的 ENABLED_EXTENSIONS 与 --features 都汇聚到这里，
    # 必须在此之前完成，因为构建发生在停机之后（见 main 的步骤顺序），
    # 拼错的 feature 名会让部署"先停机再失败"。
    ENABLED_EXTENSIONS="$(normalize_extensions "$ENABLED_EXTENSIONS")"
    validate_extensions "$ENABLED_EXTENSIONS"

    # If already set (by CLI args or .env), skip interactive selection
    if [ -n "$ENABLED_EXTENSIONS" ]; then
        return
    fi

    echo ""
    echo -e "${BOLD}==========================================${NC}"
    echo -e "${BOLD}  功能选择${NC}"
    echo -e "${BOLD}==========================================${NC}"
    echo ""
    echo -e "  ${CYAN}[0]${NC} 核心私密聊天 (friends + burn-after-read，默认推荐)"
    echo -e "  ${CYAN}[1]${NC} 全部功能 (all-extensions)"
    echo -e "  ${CYAN}[2]${NC} 仅核心 Matrix 功能 (无扩展)"
    echo -e "  ${CYAN}[3]${NC} 自定义选择扩展功能"
    echo ""

    local choice
    read -rp "请选择部署模式 [0/1/2/3] (默认 0): " choice
    choice="${choice:-0}"

    case "$choice" in
        0)
            ENABLED_EXTENSIONS="$CORE_PRIVATE_CHAT_EXTENSIONS"
            log_info "已选择: 核心私密聊天"
            ;;
        1)
            ENABLED_EXTENSIONS="all"
            log_info "已选择: 全部功能"
            ;;
        2)
            ENABLED_EXTENSIONS="none"
            log_info "已选择: 仅核心 Matrix 功能"
            ;;
        3)
            select_individual_features
            ;;
        *)
            ENABLED_EXTENSIONS="$CORE_PRIVATE_CHAT_EXTENSIONS"
            log_warning "无效输入，默认使用核心私密聊天"
            ;;
    esac
}

select_individual_features() {
    local selected=()
    local i

    echo ""
    echo -e "${BOLD}可用扩展功能:${NC}"
    echo ""

    for i in "${!ALL_EXTENSIONS[@]}"; do
        local num=$((i + 1))
        printf "  ${CYAN}[%2d]${NC} %-24s %s\n" "$num" "${ALL_EXTENSIONS[$i]}" "${EXTENSION_DESCRIPTIONS[$i]}"
    done

    echo ""
    echo "输入功能编号（逗号或空格分隔），如: 1,2,7"
    echo "直接回车跳过所有扩展 (core-only)"
    echo ""
    read -rp "选择: " input

    if [ -z "$input" ]; then
        ENABLED_EXTENSIONS="none"
        log_info "未选择任何扩展，使用核心模式"
        return
    fi

    # Parse comma/space separated numbers
    local nums
    nums="$(echo "$input" | tr ',' ' ')"
    for num in $nums; do
        num="$(echo "$num" | tr -d '[:space:]')"
        if [ -z "$num" ]; then
            continue
        fi
        if ! [[ "$num" =~ ^[0-9]+$ ]]; then
            log_warning "忽略无效输入: $num"
            continue
        fi
        local idx=$((num - 1))
        if [ "$idx" -ge 0 ] && [ "$idx" -lt "${#ALL_EXTENSIONS[@]}" ]; then
            selected+=("${ALL_EXTENSIONS[$idx]}")
        else
            log_warning "忽略超范围编号: $num"
        fi
    done

    if [ ${#selected[@]} -eq 0 ]; then
        ENABLED_EXTENSIONS="none"
        log_info "未选择有效扩展，使用核心模式"
    else
        ENABLED_EXTENSIONS="$(
            IFS=,
            echo "${selected[*]}"
        )"
        log_info "已选择扩展: $ENABLED_EXTENSIONS"
    fi
}

show_feature_summary() {
    echo ""
    echo -e "${BOLD}部署功能配置:${NC}"
    if [ "$ENABLED_EXTENSIONS" = "all" ]; then
        echo -e "  模式: ${GREEN}全部功能${NC} (core + all extensions)"
    elif [ "$ENABLED_EXTENSIONS" = "$CORE_PRIVATE_CHAT_EXTENSIONS" ]; then
        echo -e "  模式: ${GREEN}核心私密聊天${NC} (friends + burn-after-read)"
    elif [ "$ENABLED_EXTENSIONS" = "none" ]; then
        echo -e "  模式: ${YELLOW}仅核心${NC} (pure Matrix homeserver)"
    else
        echo -e "  模式: ${CYAN}自定义${NC}"
        echo -e "  扩展: ${ENABLED_EXTENSIONS}"
    fi
    echo ""
}

setup_logging() {
    mkdir -p "$LOG_DIR"
    touch "$LOG_FILE"

    # Avoid bash process substitution so the script can run inside restricted sandboxes.
    LOG_PIPE="$LOG_DIR/.deploy_${TIMESTAMP}.pipe"
    rm -f "$LOG_PIPE"

    if mkfifo "$LOG_PIPE"; then
        exec 3>&1 4>&2
        tee -a "$LOG_FILE" <"$LOG_PIPE" >&3 2>&4 &
        LOG_TEE_PID="$!"
        exec >"$LOG_PIPE" 2>&1
    else
        echo "无法创建日志管道，回退为仅写入日志文件: $LOG_FILE"
        exec >>"$LOG_FILE" 2>&1
    fi
}

cleanup_logging() {
    if [ -n "$LOG_PIPE" ]; then
        exec 1>&3 2>&4 || true
        exec 3>&- 4>&- || true
        rm -f "$LOG_PIPE" || true
        if [ -n "$LOG_TEE_PID" ]; then
            wait "$LOG_TEE_PID" 2>/dev/null || true
        fi
    fi
}

on_error() {
    # 只处理主 shell 的失败。`set -E`（errtrace）会把 ERR trap 继承进命令替换
    # `$(...)` 与子 shell —— 这是 run_step 能在普通函数内捕获失败所必需的，但副作用
    # 是：子 shell 里"探测型"命令的正常非零返回（给可能不存在的路径套 `realpath`
    # 判存在性、用 `[[ "$arg" =~ ^- ]]` 判参数形状）也会触发本函数。子 shell 里
    # `exit 1` 只终止子 shell（主流程继续），却会在日志留下"部署失败"的假象。
    # 用 BASH_SUBSHELL>0 精确识别子 shell 并放行：主 shell 的真实失败仍照常报告/回滚。
    # 注：macOS 自带 bash 3.2 没有 BASHPID，故用从 3.0 起就存在的 BASH_SUBSHELL。
    if [ "${BASH_SUBSHELL:-0}" -gt 0 ]; then
        return 0
    fi
    local line_no="$1"
    local exit_code="${2:-1}"
    local failed_step="${CURRENT_STEP:-$DEPLOYMENT_PHASE}"
    local done_steps="无"
    if [ ${#COMPLETED_STEPS[@]} -gt 0 ]; then
        done_steps="${COMPLETED_STEPS[*]}"
    fi

    log_error "=========================================================="
    log_error "部署失败"
    log_error "  失败步骤 : ${failed_step}"
    log_error "  失败命令 : ${BASH_COMMAND:-<unknown>}"
    log_error "  脚本行号 : ${line_no}"
    log_error "  退出码   : ${exit_code}"
    log_error "  已完成步骤(共 ${#COMPLETED_STEPS[@]}): ${done_steps}"
    log_error "  完整日志 : ${LOG_FILE}"
    log_error "=========================================================="

    if [ "$ROLLBACK_ENABLED" = "true" ] && [ "$ROLLBACK_IN_PROGRESS" = "false" ]; then
        rollback_deployment || true
    else
        # 重跑命令按当前部署形态生成：硬编码 --all 会把 core-only / 自定义部署
        # 的用户在失败后静默放大成全扩展形态。
        local rerun_hint
        case "${ENABLED_EXTENSIONS:-}" in
            "")
                rerun_hint="./deploy.sh"
                ;;
            all)
                rerun_hint="./deploy.sh --all"
                ;;
            none)
                rerun_hint="./deploy.sh --core-only"
                ;;
            "$CORE_PRIVATE_CHAT_EXTENSIONS")
                rerun_hint="./deploy.sh --core-private-chat"
                ;;
            *)
                rerun_hint="./deploy.sh --features \"$ENABLED_EXTENSIONS\""
                ;;
        esac
        log_warning "未执行自动回滚（ROLLBACK_ENABLED=${ROLLBACK_ENABLED}）；排障指引:"
        log_warning "  1) 查看失败步骤日志: $LOG_FILE"
        log_warning "  2) 当前容器状态: docker compose ps"
        log_warning "  3) 重新部署: ${rerun_hint}"
    fi
    exit "$exit_code"
}

# 统一的步骤执行包装：记录步骤边界与进度，失败时由 ERR trap 统一报告与回滚。
# 关键约束：目标函数必须"直接调用"，绝不能放进 if/&&/|| 等条件表达式中——
# 一旦放进条件，`set -e` 会在被调用函数内部被整体禁用，函数内部的任意子命令
# 失败都将被静默忽略（部署脚本漏报失败的典型根因）。直接调用可确保任意子命令
# 失败立即触发 ERR trap -> on_error，并携带 CURRENT_STEP 上下文。
run_step() {
    local name="$1"
    shift
    CURRENT_STEP="$name"
    DEPLOYMENT_PHASE="$name"
    log_info "▶ 步骤: ${name}"

    local start_ts
    start_ts="$(date +%s)"

    "$@"

    COMPLETED_STEPS+=("$name")
    log_success "✔ 步骤完成: ${name} ($(($(date +%s) - start_ts))s)"
}

trap 'on_error "$LINENO" "$?"' ERR
trap cleanup_logging EXIT

show_banner() {
    echo ""
    echo "=========================================="
    echo "  synapse-rust Docker 重建部署脚本"
    echo "=========================================="
    echo "  日志文件: $LOG_FILE"
    echo ""
}

retry() {
    local attempts="$1"
    local delay="$2"
    shift 2

    local try=1
    until "$@"; do
        if [ "$try" -ge "$attempts" ]; then
            return 1
        fi
        log_warning "命令失败，${delay}s 后进行第 $((try + 1))/$attempts 次重试: $*"
        sleep "$delay"
        try=$((try + 1))
    done
}

require_command() {
    command -v "$1" >/dev/null 2>&1 || {
        log_error "缺少依赖命令: $1"
        exit 1
    }
}

load_env() {
    local cli_extensions="$ENABLED_EXTENSIONS"

    while IFS= read -r raw_line || [ -n "$raw_line" ]; do
        local line="$raw_line"
        line="${line%$'\r'}"

        case "$line" in
            '' | \#*)
                continue
                ;;
        esac

        local key="${line%%=*}"
        local value="${line#*=}"

        key="${key#"${key%%[![:space:]]*}"}"
        key="${key%"${key##*[![:space:]]}"}"
        value="${value#"${value%%[![:space:]]*}"}"
        value="${value%"${value##*[![:space:]]}"}"

        if [[ "$key" == export\ * ]]; then
            key="${key#export }"
            key="${key#"${key%%[![:space:]]*}"}"
        fi

        if [[ "$value" == \"*\" && "$value" == *\" ]]; then
            value="${value:1:${#value}-2}"
        elif [[ "$value" == \'*\' && "$value" == *\' ]]; then
            value="${value:1:${#value}-2}"
        fi

        if [[ "$key" == "SYNAPSE_IMAGE" ]]; then
            # 镜像 tag 由 derive_image_tag 现算；`.env` 里的手写值只会造成
            # "tag 里的 sha ≠ 实际构建的 commit"的失真，这里直接丢弃并提示。
            if [[ -n "$value" ]]; then
                log_warning ".env 中的 SYNAPSE_IMAGE=${value} 已忽略：镜像 tag 由 deploy.sh 按 <version>-<commit> 现算"
            fi
            continue
        fi

        export "$key=$value"
    done <.env

    ROLLBACK_ENABLED="${ROLLBACK_ON_FAILURE:-true}"
    # CLI args take precedence over .env value
    if [ -n "$cli_extensions" ]; then
        ENABLED_EXTENSIONS="$cli_extensions"
    fi
}

# 镜像 tag 的唯一真相源：Cargo.toml 版本 + 当前 git HEAD（工作区不干净时追加
# `-dirty`）。过去 tag 来自 `.env` 里手工维护的 `SYNAPSE_IMAGE`，改了代码不改
# `.env` 就会把新镜像贴上**旧 sha**，`docker images` 于是给出一个自信的错误答案。
# 现算之后，tag、`git rev-parse` 和 OCI label 的 `VCS_REF` 用的是同一个值。
derive_image_tag() {
    local version sha dirty=""
    version="$(awk -F'"' '/^version = /{print $2; exit}' "$PROJECT_ROOT/Cargo.toml" 2>/dev/null)"
    version="${version:-dev}"
    sha="$(git -C "$PROJECT_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
    if [ -n "$(git -C "$PROJECT_ROOT" status --porcelain 2>/dev/null)" ]; then
        dirty="-dirty"
        # 可重复性：`-dirty` 是真实信号（确有待提交改动），不是噪声。把对应文件打到
        # stderr（stdout 只能留 tag，否则会被调用方的 $(...) 捕获而污染镜像名），
        # 运维据此选择「提交后再发布」或显式接受这个不可精确复现的镜像。
        git -C "$PROJECT_ROOT" status --porcelain >&2
    fi
    echo "synapse-rust:${version}-${sha}${dirty}"
}

local_image_ref() {
    # `SYNAPSE_IMAGE` 只在远程镜像分支（`--image`）由 deploy.sh 自己导出；
    # `.env` 里的同名变量在 load_env 阶段会被剃掉（见下）。
    echo "${SYNAPSE_IMAGE:-$(derive_image_tag)}"
}

docker_feature_args() {
    if [ "$ENABLED_EXTENSIONS" = "all" ]; then
        echo "--features all-extensions"
    elif [ "$ENABLED_EXTENSIONS" = "none" ]; then
        echo "--no-default-features"
    elif [ "$ENABLED_EXTENSIONS" = "$CORE_PRIVATE_CHAT_EXTENSIONS" ]; then
        echo "--features core-private-chat --no-default-features"
    else
        echo "--features $ENABLED_EXTENSIONS --no-default-features"
    fi
}

# 从镜像 label `org.synapse-rust.cargo-features` 反查**这个镜像实际按哪套 feature 编译**，
# 再与本次的 ENABLED_EXTENSIONS 比对。
#
# 为什么需要：`--skip-build` / `--image` 两个分支直接复用已有镜像，此时 `.env` 的
# `ENABLED_EXTENSIONS` 只影响那行提示文字，不影响镜像里到底编进了什么 —— 于是会出现
# "配置写 friends,burn-after-read、镜像却是 all-extensions"，或反过来"配置要 widgets、
# 镜像里没有"（后者表现为路由 404 / M_UNRECOGNIZED，很难联想到是镜像建少了）。
#
# label 缺失（本次改动前构建的旧镜像）只告警、不阻断：无法判断不等于判断为错。
verify_image_features() {
    local image="$1"
    local label
    label="$(docker image inspect "$image" \
        --format '{{index .Config.Labels "org.synapse-rust.cargo-features"}}' 2>/dev/null || true)"

    if [ -z "$label" ] || [ "$label" = "<no value>" ]; then
        log_warning "镜像 ${image} 未声明 org.synapse-rust.cargo-features：无法校验 feature 一致性"
        log_warning "  该 label 由 docker/Dockerfile 的 tools stage 写入，重建镜像后生效"
        return 0
    fi

    # label 形态："--features all-extensions --no-default-features"
    local image_features="" tok prev=""
    for tok in $label; do
        if [ "$prev" = "--features" ]; then
            image_features="$tok"
            break
        fi
        prev="$tok"
    done

    if [ -z "$image_features" ]; then
        log_info "镜像 feature 集: 仅默认集（label=${label}）"
        return 0
    fi

    # 聚合 feature 展开成成员集，才能和 ENABLED_EXTENSIONS 逐项比。
    local image_set="$image_features"
    if [ "$image_set" = "all-extensions" ]; then
        image_set="$(
            IFS=,
            echo "${ALL_EXTENSIONS[*]}"
        )"
    elif [ "$image_set" = "core-private-chat" ]; then
        image_set="$CORE_PRIVATE_CHAT_EXTENSIONS"
    fi

    local requested
    requested="$(normalize_extensions "${ENABLED_EXTENSIONS:-none}")"
    case "$requested" in
        "" | none)
            log_info "镜像 feature 集: ${image_features}（本次未请求扩展）"
            return 0
            ;;
        all)
            requested="$(
                IFS=,
                echo "${ALL_EXTENSIONS[*]}"
            )"
            ;;
    esac

    local missing="" extra="" ext
    while IFS= read -r ext; do
        [ -n "$ext" ] || continue
        case ",${image_set}," in
            *",${ext},"*) ;;
            *) missing="${missing:+$missing,}${ext}" ;;
        esac
    done < <(printf '%s\n' "$requested" | tr ',' '\n')

    while IFS= read -r ext; do
        [ -n "$ext" ] || continue
        case ",${requested}," in
            *",${ext},"*) ;;
            *) extra="${extra:+$extra,}${ext}" ;;
        esac
    done < <(printf '%s\n' "$image_set" | tr ',' '\n')

    if [ -n "$missing" ]; then
        log_warning "镜像 ${image} 实际 feature 集 (${image_features}) 不含本次请求的: ${missing}"
        log_warning "  这些能力会返回 404 / M_UNRECOGNIZED —— ENABLED_EXTENSIONS 与镜像不一致"
        log_warning "  要么去掉 ENABLED_EXTENSIONS 里上述项，要么重建镜像（去掉 --skip-build / --image）"
        return 0
    fi

    if [ -n "$extra" ]; then
        log_warning "镜像 ${image} 比本次请求多出: ${extra}"
        log_warning "  属超集：多出的能力仍会响应，不影响本次请求的正确性"
    else
        log_success "镜像 feature 集与 ENABLED_EXTENSIONS 一致: ${requested}"
    fi
}

is_placeholder() {
    local value="${1:-}"
    # 与 generate-secrets.sh 的 placeholder_or_empty 保持同一组形态：.env.example
    # 用的是 CHANGE_ME，漏掉它会把未填的占位符当成合法值放行。
    [ -z "$value" ] || [[ "$value" == __REQUIRED_* ]] || [[ "$value" == *"your-"* ]] || [[ "$value" == *"change-me"* ]] || [[ "$value" == *"CHANGE_ME"* ]]
}

check_dependencies() {
    DEPLOYMENT_PHASE="dependency-check"
    log_info "检查依赖..."

    require_command docker
    require_command curl
    require_command tar
    require_command awk
    require_command grep
    require_command openssl

    if ! command -v docker-compose >/dev/null 2>&1 && ! docker compose version >/dev/null 2>&1; then
        log_error "缺少 Docker Compose"
        exit 1
    fi

    docker info >/dev/null
    log_success "依赖检查通过"
}

# =============================================================================
# 依赖自动安装 (--install-deps)
# =============================================================================
install_missing_deps() {
    DEPLOYMENT_PHASE="dependency-install"
    log_info "检查并安装缺失依赖..."

    local missing=()
    command -v docker >/dev/null 2>&1 || missing+=(docker)
    command -v curl >/dev/null 2>&1 || missing+=(curl)
    command -v openssl >/dev/null 2>&1 || missing+=(openssl)
    command -v mkcert >/dev/null 2>&1 || missing+=(mkcert)
    if ! command -v docker-compose >/dev/null 2>&1 && ! docker compose version >/dev/null 2>&1; then
        missing+=(docker-compose)
    fi

    if [ ${#missing[@]} -eq 0 ]; then
        log_success "所有依赖已就绪"
        return
    fi

    log_warning "缺少依赖: ${missing[*]}"

    if [ "$(uname -s)" = "Darwin" ]; then
        if command -v brew >/dev/null 2>&1; then
            log_info "使用 Homebrew 安装: ${missing[*]}"
            brew install "${missing[@]}"
        else
            log_error "未找到 Homebrew，请先安装: https://brew.sh"
            exit 1
        fi
    elif command -v apt-get >/dev/null 2>&1; then
        log_info "使用 apt 安装: ${missing[*]}"
        sudo apt-get update
        sudo apt-get install -y "${missing[@]//docker-compose/docker-compose-v2}"
    elif command -v yum >/dev/null 2>&1; then
        log_info "使用 yum 安装: ${missing[*]}"
        sudo yum install -y "${missing[@]}"
    else
        log_error "无法自动安装依赖，请手动安装: ${missing[*]}"
        exit 1
    fi

    require_command docker
    command -v docker-compose >/dev/null 2>&1 || docker compose version >/dev/null 2>&1 || {
        log_error "Docker Compose 安装失败"
        exit 1
    }
    log_success "依赖安装完成"
}

# =============================================================================
# LAN_IP 漂移校验
# =============================================================================
# 宿主 LAN IP 是 DHCP 租约，一变就有三处同时失效，且现象各不相同：
#   ① `.env` 的 LAN_IP —— nginx 把端口发布到那个已不存在的地址 ⇒ 真机连不上
#      （表现为 TLS 握手 EOF，最容易被误判成"后端挂了"）；
#   ② `.env` 的 TURN_HOST —— turn_uris 把客户端指向旧 IP ⇒ 中继不可用；
#   ③ 证书 SAN 里的旧 IP —— turns: 主机名校验失败。
# ②③ 都以 ① 为前提，所以这里以"当前默认路由网卡的地址"为基准比对一次，
# 把修复动作直接列出来，不自动改写 `.env`（用户配置不该被脚本静默改动）。
detect_lan_ip() {
    local iface ip
    if command -v route >/dev/null 2>&1; then
        iface="$(route -n get default 2>/dev/null | awk '/interface:/{print $2}')"
        if [ -n "$iface" ]; then
            ip="$(ipconfig getifaddr "$iface" 2>/dev/null || true)"
            if [ -n "$ip" ]; then
                printf '%s\n' "$ip"
                return 0
            fi
        fi
    fi
    # Linux 回退（部署脚本也允许在 Linux 上跑）
    ip route get 1.1.1.1 2>/dev/null |
        awk '{for (i = 1; i <= NF; i++) if ($i == "src") { print $(i + 1); exit }}'
}

verify_lan_ip_consistency() {
    DEPLOYMENT_PHASE="lan-ip-check"
    local actual
    actual="$(detect_lan_ip || true)"

    if [ -z "${LAN_IP:-}" ]; then
        log_warning "未设置 LAN_IP：nginx 将绑 0.0.0.0，而 OrbStack 2.2.5 对 0.0.0.0 发布端口只转发回环流量，真机连不上"
        [ -n "$actual" ] && log_warning "当前宿主 LAN IP 检测为 ${actual}，建议在 .env 写入 LAN_IP=${actual} 与 TURN_HOST=${actual}"
        return 0
    fi

    if [ -z "$actual" ]; then
        log_warning "无法自动探测宿主 LAN IP，跳过漂移校验（当前配置 LAN_IP=${LAN_IP}）"
        return 0
    fi

    if [ "$actual" != "$LAN_IP" ]; then
        log_warning "LAN_IP 漂移：.env 写的是 ${LAN_IP}，当前默认路由网卡地址是 ${actual}"
        log_warning "  按下面三处改完再重跑本脚本（证书会按新 IP 重签）："
        log_warning "    1) .env: LAN_IP=${actual} 且 TURN_HOST=${actual}"
        log_warning "    2) coturn/.env: TURN_EXTERNAL_IP=${actual}（双地址写法为 ${actual}/${actual}）后 docker compose up -d"
        log_warning "    3) 两端手机改用 http://${actual}:8788/ 重新做中继验证"
        return 0
    fi

    log_success "LAN_IP 校验通过: ${actual}"

    if [ -n "${TURN_HOST:-}" ] && [ "$TURN_HOST" != "$LAN_IP" ]; then
        log_warning "TURN_HOST=${TURN_HOST} 与 LAN_IP=${LAN_IP} 不一致：turn_uris 会把客户端指向 ${TURN_HOST}，而端口与证书在 ${LAN_IP}"
    fi

    # coturn 是独立 compose 项目，`.env` 不同步时 homeserver 一切正常、只有中继不通。
    local coturn_env="$PROJECT_ROOT/../coturn/.env"
    if [ -f "$coturn_env" ]; then
        local turn_ext_ip
        turn_ext_ip="$(awk -F= '/^TURN_EXTERNAL_IP=/{sub(/^TURN_EXTERNAL_IP=/, ""); print; exit}' "$coturn_env" | tr -d '"'"'"'[:space:]')"
        if [ -n "$turn_ext_ip" ] && [ "$turn_ext_ip" != "$LAN_IP" ] && [ "${turn_ext_ip%%/*}" != "$LAN_IP" ]; then
            log_warning "coturn TURN_EXTERNAL_IP=${turn_ext_ip} 与 LAN_IP=${LAN_IP} 不一致：中继的候选地址会指向错的主机"
        fi
    fi
}

# =============================================================================
# SSL 证书检查与自动生成 (matrix.top)
# 优先使用 mkcert（生成受本机信任的 CA 证书），回退到 openssl 生成本地 CA 链：
#   Root CA (ca.crt) -> Server CA (server-ca.crt) -> 叶证书 (server.crt)
# nginx 下发 fullchain.pem（叶证书 + Server CA），根 CA ca.crt 分发给客户端导入。
# 注意：不要再用 openssl req -x509 直接把自签根当服务器证书，否则
# rustls/webpki 客户端会报 CaUsedAsEndEntity（自签证书 CA:TRUE 不能作为终端实体）。
# =============================================================================
sync_nginx_cert_aliases() {
    local ssl_dir="$1" cert_file="$2" key_file="$3"
    mkdir -p "$ssl_dir"
    if [ ! -f "$ssl_dir/fullchain.pem" ] || [ "$cert_file" -nt "$ssl_dir/fullchain.pem" ]; then
        cp -f "$cert_file" "$ssl_dir/fullchain.pem"
    fi
    chmod 644 "$ssl_dir/fullchain.pem"
    if [ ! -f "$ssl_dir/server.key" ] || [ "$key_file" -nt "$ssl_dir/server.key" ]; then
        cp -f "$key_file" "$ssl_dir/server.key"
    fi
    chmod 600 "$ssl_dir/server.key"
}

generate_openssl_ca_chain() {
    local ssl_dir="$1" cert_file="$2" key_file="$3" server_name="$4" lan_ip="$5"
    local tmpdir
    tmpdir="$(mktemp -d 2>/dev/null || mktemp -d -t synapse-ssl)" || return 1

    # 从 PUBLIC_BASEURL 提取公网主机/IP，写入 SAN（NPS 公网 IP HTTPS 访问需要）
    local public_host=""
    if [ -n "${PUBLIC_BASEURL:-}" ]; then
        public_host="${PUBLIC_BASEURL#*://}"
        public_host="${public_host%%/*}"
        public_host="${public_host%%:*}"
    fi

    local san="DNS:${server_name},DNS:localhost,IP:127.0.0.1"
    [ -n "$lan_ip" ] && san="${san},IP:${lan_ip}"
    if [ -n "$public_host" ] && [ "$public_host" != "$server_name" ] && [ "$public_host" != "$lan_ip" ]; then
        case "$public_host" in
            *[!0-9.]*) san="${san},DNS:${public_host}" ;;
            *) san="${san},IP:${public_host}" ;;
        esac
    fi

    printf '%s\n' \
        'basicConstraints=critical,CA:TRUE,pathlen:0' \
        'keyUsage=critical,keyCertSign,cRLSign' \
        'subjectKeyIdentifier=hash' \
        'authorityKeyIdentifier=keyid:always' > "$tmpdir/server-ca.ext"
    printf '%s\n' \
        'basicConstraints=critical,CA:FALSE' \
        'keyUsage=critical,digitalSignature,keyEncipherment' \
        'extendedKeyUsage=serverAuth' \
        "subjectAltName=${san}" \
        'subjectKeyIdentifier=hash' \
        'authorityKeyIdentifier=keyid:always' > "$tmpdir/server.ext"

    if ! (
        set -e
        openssl genrsa -out "$ssl_dir/ca.key" 2048 >/dev/null 2>&1
        openssl req -x509 -new -nodes -key "$ssl_dir/ca.key" -sha256 -days 3650 \
            -subj "/CN=synapse-rust Local Root CA/O=synapse-rust" \
            -addext "basicConstraints=critical,CA:TRUE,pathlen:1" \
            -addext "keyUsage=critical,keyCertSign,cRLSign" \
            -addext "subjectKeyIdentifier=hash" \
            -addext "authorityKeyIdentifier=keyid:always" \
            -out "$ssl_dir/ca.crt" >/dev/null 2>&1
        openssl genrsa -out "$ssl_dir/server-ca.key" 2048 >/dev/null 2>&1
        openssl req -new -key "$ssl_dir/server-ca.key" -subj "/CN=synapse-rust Server CA/O=synapse-rust" \
            -out "$tmpdir/server-ca.csr" >/dev/null 2>&1
        openssl x509 -req -in "$tmpdir/server-ca.csr" -CA "$ssl_dir/ca.crt" -CAkey "$ssl_dir/ca.key" \
            -CAcreateserial -out "$ssl_dir/server-ca.crt" -days 3650 -sha256 \
            -extfile "$tmpdir/server-ca.ext" >/dev/null 2>&1
        openssl genrsa -out "$ssl_dir/server.key" 2048 >/dev/null 2>&1
        openssl req -new -key "$ssl_dir/server.key" -subj "/CN=${server_name}" \
            -out "$tmpdir/server.csr" >/dev/null 2>&1
        openssl x509 -req -in "$tmpdir/server.csr" -CA "$ssl_dir/server-ca.crt" -CAkey "$ssl_dir/server-ca.key" \
            -CAcreateserial -out "$ssl_dir/server.crt" -days 825 -sha256 \
            -extfile "$tmpdir/server.ext" >/dev/null 2>&1
        cat "$ssl_dir/server.crt" "$ssl_dir/server-ca.crt" > "$ssl_dir/fullchain.pem"
        cp -f "$ssl_dir/fullchain.pem" "$cert_file"
        cp -f "$ssl_dir/server.key" "$key_file"
    ); then
        [ -n "$tmpdir" ] && [ "$tmpdir" != "/" ] && rm -rf -- "$tmpdir"
        return 1
    fi

    [ -n "$tmpdir" ] && [ "$tmpdir" != "/" ] && rm -rf -- "$tmpdir"
    chmod 644 "$ssl_dir/ca.crt" "$ssl_dir/server-ca.crt" "$ssl_dir/server.crt" "$ssl_dir/fullchain.pem" "$cert_file"
    chmod 600 "$ssl_dir/ca.key" "$ssl_dir/server-ca.key" "$ssl_dir/server.key" "$key_file"
    return 0
}

ensure_ssl_certs() {
    DEPLOYMENT_PHASE="ssl-certs"
    log_info "检查 SSL 证书..."

    local cert_file="ssl/${SSL_CERT:-cert.pem}"
    local key_file="ssl/${SSL_KEY:-key.pem}"
    local server_name="${SERVER_NAME:-matrix.top}"

    # TURN 客户端拿到的是 IP（.env 的 TURN_HOST），所以证书必须带该 IP 的 SAN，
    # 否则 turns: 在客户端做主机名校验时必然失败。取默认路由网卡的地址：
    # macOS 上 Wi-Fi/有线可能落在 en0 或 en1，不能写死。可用 LAN_IP 覆盖。
    local lan_ip="${LAN_IP:-}"
    if [ -z "$lan_ip" ]; then
        local default_iface
        default_iface="$(route -n get default 2>/dev/null | awk '/interface:/{print $2}')"
        [ -n "$default_iface" ] && lan_ip="$(ipconfig getifaddr "$default_iface" 2>/dev/null)"
    fi

    cert_valid_for_server() {
        local san
        san="$(openssl x509 -in "$cert_file" -noout -text 2>/dev/null |
            grep -A2 "Subject Alternative Name")"
        [ -n "$san" ] || return 1
        printf '%s\n' "$san" | grep -q "$server_name" || return 1
        if [ -n "$lan_ip" ]; then
            printf '%s\n' "$san" | grep -q "$lan_ip" || return 1
        fi
        # 过期/临期（7 天内）同样算不可用：SAN 全对、握手却失败，现场表现就是
        # "证书看着没问题，但 turns 连不上"，比直接重签更难排查。
        openssl x509 -in "$cert_file" -noout -checkend 604800 >/dev/null 2>&1 || return 1
        return 0
    }

    cert_is_self_signed() {
        local issuer subject
        issuer="$(openssl x509 -in "$cert_file" -noout -issuer 2>/dev/null)"
        subject="$(openssl x509 -in "$cert_file" -noout -subject 2>/dev/null)"
        [ -n "$issuer" ] && [ "$issuer" = "$subject" ]
    }

    if [ -f "$cert_file" ] && [ -f "$key_file" ] && cert_valid_for_server; then
        if command -v mkcert >/dev/null 2>&1 && cert_is_self_signed; then
            log_warning "检测到自签名证书（浏览器不信任），将用 mkcert 重新签发..."
        else
            sync_nginx_cert_aliases "ssl" "$cert_file" "$key_file"
            log_success "SSL 证书已存在且匹配域名 $server_name${lan_ip:+ / IP $lan_ip}"
            return
        fi
    fi

    if [ -f "$cert_file" ] || [ -f "$key_file" ]; then
        log_warning "SSL 证书缺失或不匹配域名 ${server_name}${lan_ip:+ / IP $lan_ip}，重新生成..."
    fi
    mkdir -p ssl

    if command -v mkcert >/dev/null 2>&1; then
        local cert_hosts=("$server_name" localhost 127.0.0.1)
        [ -n "$lan_ip" ] && cert_hosts+=("$lan_ip")
        log_info "使用 mkcert 生成证书 (${cert_hosts[*]})..."
        # mkcert 首次使用需安装本地 CA 到系统信任库
        if [ ! -f "$(mkcert -CAROOT 2>/dev/null)/rootCA.pem" ]; then
            mkcert -install >/dev/null 2>&1 ||
                log_warning "mkcert CA 安装失败，证书将不被系统浏览器信任（curl -k 仍可访问）"
        fi
        mkcert -cert-file "$cert_file" -key-file "$key_file" "${cert_hosts[@]}"
    else
        log_warning "未找到 mkcert，使用 openssl 生成本地 CA + 服务器证书链..."
        if ! generate_openssl_ca_chain "ssl" "$cert_file" "$key_file" "$server_name" "$lan_ip"; then
            log_error "SSL 证书链生成失败: $cert_file / $key_file"
            exit 1
        fi
    fi

    [ -f "$cert_file" ] && [ -f "$key_file" ] || {
        log_error "SSL 证书生成失败: $cert_file / $key_file"
        exit 1
    }
    chmod 600 "$key_file"
    sync_nginx_cert_aliases "ssl" "$cert_file" "$key_file"
    SSL_CERTS_REGENERATED=true
    log_success "SSL 证书已生成: $cert_file / $key_file（nginx 使用 fullchain.pem / server.key）"
}

# =============================================================================
# mTLS 客户端 CA 与测试客户端证书（不入库；供 nginx ssl_client_certificate 使用）
# =============================================================================
require_explicit_secret_provision() {
    local target="$1"
    if [ "${PROVISION_SECRETS_ONLY:-false}" = "true" ]; then
        return 0
    fi
    log_error "缺少固定密钥/证书: ${target}"
    log_error "常规部署不会自动随机生成密钥，请先显式执行一次性预置："
    log_error "  ./deploy.sh --provision-secrets"
    return 1
}

ensure_mtls_client_certs() {
    DEPLOYMENT_PHASE="mtls-client-certs"
    local ssl_dir="$DEPLOY_ROOT/ssl"
    local mtls_script="$PROJECT_ROOT/scripts/ops/client_mtls_cert.sh"
    local client_cert="${ssl_dir}/client-tjg.pem"
    local client_key="${ssl_dir}/client-tjg.key"
    local ca_cert="${ssl_dir}/client-ca.pem"
    local crl_file="${ssl_dir}/client-ca.crl"
    mkdir -p "$ssl_dir"
    if [ ! -f "$mtls_script" ]; then
        log_error "缺少 mTLS 证书管理脚本: $mtls_script"
        return 1
    fi
    if [ ! -s "$client_cert" ] || [ ! -s "$client_key" ] || [ ! -s "$ca_cert" ] || [ ! -s "$crl_file" ]; then
        require_explicit_secret_provision "mTLS 客户端 CA / CRL / client-tjg 证书与私钥（${ssl_dir}）" || return 1
        if ! MTLS_SSL_DIR="$ssl_dir" bash "$mtls_script" issue client-tjg 3650; then
            log_error "初始化 mTLS CA / CRL 或签发客户端证书失败"
            return 1
        fi
    fi
    # 既有文件只做校验，不重签、不刷新，避免每次部署改变客户端证书指纹/CRL。
    if ! openssl verify -crl_check -CAfile "$ca_cert" -CRLfile "$crl_file" "$client_cert" >/dev/null 2>&1; then
        log_error "mTLS 客户端证书校验失败（CA/CRL 可能过期或证书已吊销）: ${client_cert}"
        log_error "请显式执行证书轮换/CRL 刷新，而不是由部署脚本自动重签：$mtls_script"
        return 1
    fi
    if ! openssl x509 -in "$client_cert" -noout -checkend 86400 >/dev/null 2>&1; then
        log_error "mTLS 客户端证书 24 小时内过期或已过期: ${client_cert}"
        return 1
    fi
    if ! openssl x509 -in "$client_cert" -noout -checkend 2592000 >/dev/null 2>&1; then
        log_warning "mTLS 客户端证书将在 30 天内过期，请按轮换 Runbook 更新客户端凭证包: ${client_cert}"
    fi
    local current_mode
    current_mode="$(stat -c '%a' "$client_key" 2>/dev/null || stat -f '%Lp' "$client_key" 2>/dev/null || echo '')"
    if [ -n "$current_mode" ] && [ "$current_mode" != "600" ]; then
        chmod 600 "$client_key"
        log_warning "已将 client-tjg.key 权限由 ${current_mode} 收紧为 600"
    fi
    local fingerprint
    fingerprint="$(openssl x509 -in "$client_cert" -noout -fingerprint -sha256 2>/dev/null | cut -d= -f2)"
    log_success "mTLS 客户端 CA、CRL 与客户端证书已就绪（client cert SHA-256: ${fingerprint:-unknown}）"
}

# =============================================================================
# /app/data 密钥供给 (megolm.key)
# =============================================================================
# SYNAPSE__SERVER__MEGOLM_ENCRYPTION_KEY_PATH 指向 /app/data/megolm.key，
# 它是服务端 megolm 会话的静态加密密钥。`resolve_at_rest_key` 是 fail-closed 的：
# 路径被配置而文件缺失 / 非法 base64 / 解码后不是 32 字节，服务直接拒绝启动。
#
# 而应用自身**不会**生成首把密钥（`resolve_at_rest_key` 是 fail-closed 的，路径配了
# 但文件缺失就拒绝启动），供给只能发生在部署脚本侧。2026-09-21 实测：干净命名卷首次
# 部署时 synapse-app 启动即 panic（`Failed to read key file /app/data/megolm.key`），
# 崩溃循环 exit 133。
#
# 本步骤保证：
#   1. 宿主机 $SYNAPSE_DATA_DIR/megolm.key 存在且可用（缺失则生成）；
#   2. **绝不覆盖**已存在的合法密钥（覆盖等于让已入库的密文永久不可解）；
#   3. 现存的密钥若不可用则 fail-closed 报错，而不是悄悄换一把新的。
SYNAPSE_DATA_DIR="${SYNAPSE_DATA_DIR:-synapse-data}"

ensure_app_data_keys() {
    DEPLOYMENT_PHASE="app-data-keys"
    log_info "检查 /app/data 密钥（megolm.key）..."

    local data_dir="$SYNAPSE_DATA_DIR"
    local key_file="${data_dir}/megolm.key"

    # 遗留命名卷守卫：改绑宿主机目录后，旧命名卷里的 megolm.key 会被"看不见"。
    # 静默生成新钥 → 旧密文永久不可解，所以这里 fail-closed，并给出搬运命令。
    local legacy_volume="${COMPOSE_PROJECT_NAME:-synapse}_synapse_data"
    if docker volume inspect "$legacy_volume" >/dev/null 2>&1; then
        log_error "检测到遗留命名卷 $legacy_volume —— 它可能仍保存着现役 megolm.key。"
        log_error "直接改绑宿主机目录会静默换钥，导致已入库的 megolm 密文无法解密。"
        log_error "请先确认并搬运密钥（假定卷内有 megolm.key），然后删除该卷："
        log_error "  docker run --rm -v $legacy_volume:/src -v \"\$PWD/${data_dir}:/dst\" alpine \\"
        log_error "    sh -c 'cp -n /src/megolm.key /dst/megolm.key'"
        log_error "  docker volume rm $legacy_volume"
        return 1
    fi

    mkdir -p "$data_dir"
    ensure_auth_token_signing_key "$data_dir" || return 1
    ensure_attestation_verifier_token "$data_dir" || return 1
    # production 模式再次校验共享 Bearer Token 文件（含本次新生成的文件）确实可读非空
    if ! bash "$PROJECT_ROOT/docker/scripts/check_client_access_runtime_env.sh" --token-file "${data_dir}/attestation_verifier_token"; then
        return 1
    fi
    ensure_auth_symmetric_secret "$data_dir" "auth_email_token_hmac_2026_12.secret" "email_token_hmac" || return 1
    ensure_auth_symmetric_secret "$data_dir" "auth_password_pepper_2026_12.secret" "password_pepper" || return 1

    if [ -s "$key_file" ]; then
        # 已在位：只做完整性校验，绝不重写。
        local decoded_bytes
        decoded_bytes="$(openssl base64 -d -in "$key_file" 2>/dev/null | wc -c | tr -d '[:space:]')"
        if [ "$decoded_bytes" != "32" ]; then
            log_error "现有密钥不可用: ${key_file}（base64 解码后 ${decoded_bytes:-0} 字节，需为 32）"
            log_error "服务会因 fail-closed 拒绝启动。请从备份恢复正确密钥；"
            log_error "若确认这把钥从未被使用过，可删除该文件后重跑本步骤以重新生成。"
            return 1
        fi
        log_success "megolm.key 已存在且合法（解码 32 字节）"
        # 顺手收紧权限：历史遗留的密钥是 0644（宿主机任何本地用户可读）。与
        # ensure_ssl_certs 对 TLS 私钥的处理保持一致，统一 0600。
        local current_mode
        current_mode="$(stat -c '%a' "$key_file" 2>/dev/null || stat -f '%Lp' "$key_file" 2>/dev/null || echo '')"
        if [ -n "$current_mode" ] && [ "$current_mode" != "600" ]; then
            chmod 600 "$key_file"
            log_warning "已将 megolm.key 权限由 ${current_mode} 收紧为 600"
        fi
        return
    fi

    if [ -e "$key_file" ]; then
        log_warning "megolm.key 存在但为空，视为未供给..."
    fi
    require_explicit_secret_provision "megolm.key（${key_file}）" || return 1
    log_info "生成新的 megolm 静态加密密钥..."
    # `openssl rand -base64 32` 恰好给出 base64(32 字节)。先写临时文件再原子改名，
    # 避免中途失败留下半截文件 —— 半截文件同样会让服务 fail-closed。
    local tmp_file="${key_file}.tmp.$$"
    if ! (umask 077 && openssl rand -base64 32 >"$tmp_file" && [ -s "$tmp_file" ]); then
        log_error "生成 megolm.key 失败"
        rm -f "$tmp_file"
        return 1
    fi
    mv -f "$tmp_file" "$key_file"
    chmod 600 "$key_file"
    log_success "已生成 megolm.key: ${key_file}（权限 0600）"
}

ensure_auth_token_signing_key() {
    local data_dir="$1"
    local key_file="${data_dir}/auth_token_signing_2026_12.pem"

    if [ -s "$key_file" ]; then
        if ! grep -q "BEGIN PRIVATE KEY" "$key_file" 2>/dev/null; then
            log_error "现有 token 签名私钥格式不正确: ${key_file}（需为 PKCS#8 PEM）"
            return 1
        fi
        local current_mode
        current_mode="$(stat -c '%a' "$key_file" 2>/dev/null || stat -f '%Lp' "$key_file" 2>/dev/null || echo '')"
        if [ -n "$current_mode" ] && [ "$current_mode" != "600" ]; then
            chmod 600 "$key_file"
            log_warning "已将 auth_token_signing_2026_12.pem 权限由 ${current_mode} 收紧为 600"
        fi
        log_success "token 签名私钥已存在（kid=2026-12，ES256）"
        return 0
    fi

    if [ -e "$key_file" ]; then
        log_warning "token 签名私钥存在但为空，视为未供给..."
    fi
    require_explicit_secret_provision "auth_secrets.token_signing 私钥（${key_file}）" || return 1
    log_info "生成 auth_secrets.token_signing 私钥（ES256 / P-256，kid=2026-12）..."
    local tmp_file="${key_file}.tmp.$$"
    if ! (umask 077 && openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$tmp_file" 2>/dev/null && [ -s "$tmp_file" ]); then
        log_error "生成 token 签名私钥失败: ${key_file}"
        rm -f "$tmp_file"
        return 1
    fi
    mv -f "$tmp_file" "$key_file"
    chmod 600 "$key_file"
    log_success "已生成 token 签名私钥: ${key_file}（权限 0600）；请做好备份，丢失会导致全量会话无法验签"
}

ensure_auth_symmetric_secret() {
    local data_dir="$1"
    local file_name="$2"
    local purpose="$3"
    local secret_file="${data_dir}/${file_name}"

    if [ -s "$secret_file" ]; then
        local secret_len
        secret_len="$(tr -d '[:space:]' <"$secret_file" | wc -c | tr -d '[:space:]')"
        if [ "$secret_len" -lt 32 ]; then
            log_error "现有 ${purpose} 密钥过短: ${secret_file}（至少 32 字节）"
            return 1
        fi
        local current_mode
        current_mode="$(stat -c '%a' "$secret_file" 2>/dev/null || stat -f '%Lp' "$secret_file" 2>/dev/null || echo '')"
        if [ -n "$current_mode" ] && [ "$current_mode" != "600" ]; then
            chmod 600 "$secret_file"
            log_warning "已将 ${file_name} 权限由 ${current_mode} 收紧为 600"
        fi
        log_success "auth_secrets.${purpose} 密钥已存在（kid=2026-12）"
        return 0
    fi

    require_explicit_secret_provision "auth_secrets.${purpose} 密钥（${secret_file}）" || return 1
    log_info "生成 auth_secrets.${purpose} 密钥（kid=2026-12，32 字节随机）..."
    local tmp_file="${secret_file}.tmp.$$"
    if ! (umask 077 && openssl rand -base64 32 >"$tmp_file" && [ -s "$tmp_file" ]); then
        log_error "生成 auth_secrets.${purpose} 密钥失败: ${secret_file}"
        rm -f "$tmp_file"
        return 1
    fi
    mv -f "$tmp_file" "$secret_file"
    chmod 600 "$secret_file"
    log_success "已生成 auth_secrets.${purpose} 密钥: ${secret_file}（权限 0600）"
}

ensure_attestation_verifier_token() {
    local data_dir="$1"
    local token_file="${data_dir}/attestation_verifier_token"
    if [ -s "$token_file" ]; then
        local current_mode
        current_mode="$(stat -c '%a' "$token_file" 2>/dev/null || stat -f '%Lp' "$token_file" 2>/dev/null || echo '')"
        if [ -n "$current_mode" ] && [ "$current_mode" != "600" ]; then
            chmod 600 "$token_file"
            log_warning "已将 attestation_verifier_token 权限由 ${current_mode} 收紧为 600"
        fi
        return 0
    fi
    require_explicit_secret_provision "attestation_verifier_token（${token_file}）" || return 1
    log_info "生成应用证明验证器 Bearer Token（0600，不入库）..."
    local tmp_file="${token_file}.tmp.$$"
    if ! (umask 077 && openssl rand -hex 32 >"$tmp_file" && [ -s "$tmp_file" ]); then
        log_error "生成 attestation_verifier_token 失败"
        rm -f "$tmp_file"
        return 1
    fi
    mv -f "$tmp_file" "$token_file"
    chmod 600 "$token_file"
    log_success "已生成 attestation_verifier_token: ${token_file}（权限 0600）"
}

sync_runtime_secret_files() {
    local script="$PROJECT_ROOT/scripts/ops/provision_secrets.sh"
    if [ ! -f "$script" ]; then
        log_error "缺少固定密钥预置脚本: ${script}"
        return 1
    fi
    if [ -n "${SECRETS_SOURCE_DIR:-}" ]; then
        bash "$script" --env "${DEPLOY_ENV:-dev-local}" --source "$SECRETS_SOURCE_DIR" || return 1
    else
        bash "$script" --env "${DEPLOY_ENV:-dev-local}" --from-env || return 1
    fi
}

verify_runtime_secret_files() {
    local dir
    if [ -n "${TJG_SECRETS_DIR:-}" ]; then
        case "$TJG_SECRETS_DIR" in
            /*) dir="$TJG_SECRETS_DIR" ;;
            *) dir="$DEPLOY_ROOT/$TJG_SECRETS_DIR" ;;
        esac
    else
        dir="$DEPLOY_ROOT/secrets"
    fi
    local name
    for name in smtp_password turn_shared_secret admin_shared_secret registration_shared_secret admin_mfa_shared_secret; do
        if [ ! -s "$dir/$name" ]; then
            log_error "缺少固定运行密钥文件: ${dir}/${name}"
            log_error "请先显式执行一次性预置： ./deploy.sh --provision-secrets（或由密钥库导入 ${TJG_SECRETS_DIR:-$DEPLOY_ROOT/secrets}）"
            return 1
        fi
        if [ "$(uname -s)" = "Linux" ] || [ "$(uname -s)" = "Darwin" ]; then
            local mode
            mode="$(stat -c '%a' "$dir/$name" 2>/dev/null || stat -f '%Lp' "$dir/$name" 2>/dev/null || echo '')"
            if [ -n "$mode" ] && [[ "$mode" =~ ^[0-7]+$ ]] && [ "$((8#$mode & 077))" -ne 0 ]; then
                log_error "固定运行密钥文件权限过宽（${dir}/${name} 当前 ${mode}，要求 600）"
                return 1
            fi
        fi
    done
    local verifier="$PROJECT_ROOT/scripts/ops/verify_secrets.py"
    if [ -f "$verifier" ]; then
        local coturn_conf="${COTURN_DIR:-$PROJECT_ROOT/../coturn}/turnserver.conf"
        python3 "$verifier" --secrets-dir "$dir" --data-dir "$DEPLOY_ROOT/synapse-data" \
            --ssl-dir "$DEPLOY_ROOT/ssl" \
            --prometheus-auth-dir "$DEPLOY_ROOT/prometheus/auth" \
            --coturn-conf "$coturn_conf" || return 1
    fi
    return 0
}

ensure_prometheus_tokens() {
    DEPLOYMENT_PHASE="prometheus-tokens"
    log_info "检查 Prometheus 抓取凭证（app-token / worker-token）..."
    mkdir -p "$DEPLOY_ROOT/prometheus/auth"
    local name token_file
    for name in app-token worker-token; do
        token_file="$DEPLOY_ROOT/prometheus/auth/$name"
        if [ -s "$token_file" ]; then
            log_success "$name 已存在"
            continue
        fi
        # 必须先生成再启动容器 —— 源文件不存在时 Docker 会建一个**目录**再挂载，
        # 容器内读取 token 失败，/metrics 将按 fail-closed 一直 401。
        require_explicit_secret_provision "Prometheus 抓取凭证（${token_file}）" || return 1
        if openssl rand -hex 32 >"$token_file" 2>/dev/null; then
            chmod 600 "$token_file" 2>/dev/null || true
            log_info "已生成 prometheus $name"
        else
            log_warning "无法生成 $name（openssl 不可用），对应指标抓取将不可用"
            rm -f "$token_file" 2>/dev/null || true
        fi
    done
}

# =============================================================================
# /etc/hosts 域名映射检查 (matrix.top -> ${LAN_IP:-127.0.0.1})
# =============================================================================
ensure_hosts_entry() {
    DEPLOYMENT_PHASE="hosts-check"
    log_info "检查 /etc/hosts 域名映射..."
    local server_name="${SERVER_NAME:-matrix.top}"

    # nginx 端口发布在 `${LAN_IP:-0.0.0.0}:...`（见 docker-compose.yml）：设了
    # LAN_IP 时回环地址上没有监听，/etc/hosts 必须指向 LAN_IP；只有未设 LAN_IP
    # （或显式为 0.0.0.0）时解析到 127.0.0.1 才可用。2026-11-23 起本机把
    # matrix.top 改指向 LAN_IP 供局域网设备访问，旧检查只认 127.0.0.1 会误报。
    local expected_ip="${LAN_IP:-127.0.0.1}"
    case "$expected_ip" in
        0.0.0.0 | "") expected_ip="127.0.0.1" ;;
    esac

    # 逐字段判断：先去掉行内注释，再要求该行第一个字段是期望 IP 且**任一后续
    # 字段**等于域名。刻意不用
    #   grep -Eq "(^|[[:space:]])127\.0\.0\.1([[:space:]]+.*)?${server_name}\b"
    # 这种写法：BSD grep 走最左最长匹配，会把 `([[:space:]]+.*)?` 一路吃到行尾，
    # 之后再要求匹配域名就永远失败 —— 于是对**正确**的 hosts（形如
    # `127.0.0.1 matrix.top element.test`，域名不在首位）误报「缺少域名映射」，
    # 还会诱导运维再追加一条重复记录（2026-09-21 在本机 /etc/hosts 上实测：
    # 旧正则不匹配、新写法匹配）。字段比较同时天然避开注释行与 IPv6 行。
    if awk -v host="$server_name" -v ip="$expected_ip" '
        { sub(/#.*/, "") }
        $1 == ip {
            for (i = 2; i <= NF; i++) if ($i == host) { found = 1 }
        }
        END { exit(found ? 0 : 1) }
    ' /etc/hosts 2>/dev/null; then
        log_success "/etc/hosts 已包含: $expected_ip $server_name"
        return
    fi

    log_warning "/etc/hosts 缺少域名映射: $expected_ip $server_name"
    if [ "$(id -u)" = "0" ]; then
        echo "$expected_ip $server_name" >>/etc/hosts
        log_success "已自动添加 /etc/hosts 条目"
    else
        log_warning "请手动执行以下命令（HTTPS 域名解析必需）:"
        log_warning "  sudo sh -c 'echo \"$expected_ip $server_name\" >> /etc/hosts'"
    fi
}

# =============================================================================
# 本地 coturn TURN 服务检查与启动
# 连接 /Users/ljf/Desktop/hu_ts/coturn 的本地 coturn（容器化），确保:
#   1. coturn 容器运行中（未运行则自动 docker compose up -d 启动）
#   2. TURN 共享密钥与 homeserver 配置一致
# =============================================================================
COTURN_DIR="${COTURN_DIR:-/Users/ljf/Desktop/hu_ts/coturn}"
# coturn 是独立于核心栈的 compose 项目，必须用显式项目名启动。
# load_env() 会 export .env 里的 COMPOSE_PROJECT_NAME=synapse，子 shell 会继承它，
# 使 coturn 的 compose 项目名变成 synapse；而 coturn/docker-compose.yml 硬编码了
# `container_name: coturn`（全局唯一名），与手动 `cd coturn && docker compose up -d`
# （项目名=目录名 coturn）创建的容器冲突：Conflict. The container name "/coturn" is already in use。
# `-p` 优先级最高，可覆盖继承来的 COMPOSE_PROJECT_NAME，使两条路径归入同一项目。
COTURN_PROJECT="${COTURN_PROJECT:-coturn}"

# coturn 通过 Docker secret 读取 /run/secrets/turn_shared_secret；把密钥目录
# 解析为绝对路径传给独立 compose 项目，避免相对路径按 coturn 目录解析错位。
coturn_compose() {
    local secrets_dir="${TJG_SECRETS_DIR:-$DEPLOY_ROOT/secrets}"
    case "$secrets_dir" in
        /*) ;;
        *) secrets_dir="$DEPLOY_ROOT/$secrets_dir" ;;
    esac
    (cd "$COTURN_DIR" && TJG_SECRETS_DIR="$secrets_dir" docker compose -p "$COTURN_PROJECT" "$@")
}

# coturn 只在启动时把证书读进内存，之后替换文件不会生效。单文件 bind mount 绑的是
# inode，而 mkcert 重签是**原地截断写**（inode 不变）——宿主文件内容会更新，容器里
# 看到的也是新内容，但进程内存里的仍是旧证书。所以证书一旦变更就必须重建容器，
# 否则 turns:(5349) 一直送旧证书，客户端表现为指纹/主机名不符，而 turn:(UDP 3478)
# 完全正常，故障极难定位。
coturn_cert_is_stale() {
    local host_fp served_fp
    [ -f "ssl/${SSL_CERT:-cert.pem}" ] || return 1
    host_fp="$(openssl x509 -in "ssl/${SSL_CERT:-cert.pem}" -noout -fingerprint -sha256 2>/dev/null |
        sed 's/^.*=//' || true)"
    [ -n "$host_fp" ] || return 1
    served_fp="$(echo | openssl s_client -connect "127.0.0.1:${TURNS_PORT:-5349}" \
        -servername "${SERVER_NAME:-matrix.top}" 2>/dev/null |
        openssl x509 -noout -fingerprint -sha256 2>/dev/null | sed 's/^.*=//' || true)"
    # 取不到服务端证书（端口未起/被防火墙拦）时不做判断，交给后续连通性检查。
    [ -n "$served_fp" ] && [ "$host_fp" != "$served_fp" ]
}

check_local_turn() {
    DEPLOYMENT_PHASE="turn-check"
    if [ "$CHECK_TURN" != "true" ]; then
        log_info "跳过 TURN 检查 (--no-turn)"
        return
    fi
    log_info "检查本地 coturn TURN 服务..."

    local turn_ok=false
    local turn_host="${TURN_HOST:-127.0.0.1}"
    local turn_port="${TURN_PORT:-3478}"

    # 1) 检查 coturn 容器
    if docker ps --format '{{.Names}}' 2>/dev/null | grep -qx 'coturn'; then
        turn_ok=true
        # 证书刚重签过、或 5349 实际送出的指纹与 ssl/cert.pem 不一致 → 重建容器
        if [ "$SSL_CERTS_REGENERATED" = "true" ] || coturn_cert_is_stale; then
            log_warning "证书已变更，但 coturn 启动时已把旧证书载入内存，重建容器..."
            if coturn_compose up -d --force-recreate coturn; then
                sleep 2
                if coturn_cert_is_stale; then
                    log_warning "重建后 5349 仍在送与 ssl/cert.pem 不一致的证书，请检查 compose 挂载路径"
                else
                    log_success "coturn 已重建并加载新证书"
                fi
            else
                log_warning "coturn 重建失败，TURNS(5349) 可能仍在使用旧证书"
                log_warning "  手动: cd $COTURN_DIR && docker compose -p $COTURN_PROJECT up -d --force-recreate coturn"
            fi
        else
            log_success "coturn 容器运行中（TURNS 证书与 ssl/cert.pem 一致）"
        fi
    fi

    # 2) 检查端口连通性（容器未命名 coturn 时的兜底）
    if ! $turn_ok; then
        if nc -z -w 2 "$turn_host" "$turn_port" >/dev/null 2>&1; then
            turn_ok=true
            log_success "coturn 端口可达: ${turn_host}:${turn_port}"
        fi
    fi

    # 3) 未运行则自动启动
    if ! $turn_ok; then
        if [ -d "$COTURN_DIR" ] && [ -f "$COTURN_DIR/docker-compose.yml" ]; then
            log_warning "coturn 未运行，尝试启动 ($COTURN_DIR)..."
            if coturn_compose up -d; then
                sleep 3
                if nc -z -w 2 "$turn_host" "$turn_port" >/dev/null 2>&1 ||
                    docker ps --format '{{.Names}}' 2>/dev/null | grep -qx 'coturn'; then
                    turn_ok=true
                    log_success "coturn 已启动"
                else
                    log_error "coturn 启动后端口仍不可达: ${turn_host}:${turn_port}"
                    log_error "请检查: cd $COTURN_DIR && docker compose -p $COTURN_PROJECT logs coturn"
                fi
            else
                log_error "coturn 启动失败，请手动检查: cd $COTURN_DIR && docker compose -p $COTURN_PROJECT up -d"
            fi
        else
            log_warning "未找到 coturn 配置目录: $COTURN_DIR (可用 --no-turn 跳过)"
        fi
    fi

    # 4) 校验共享密钥一致性
    if $turn_ok; then
        local coturn_secret=""
        if docker ps --format '{{.Names}}' 2>/dev/null | grep -qx 'coturn'; then
            # 新布局：入口从 /run/secrets 渲染到 /tmp/turnserver.conf；旧容器回退读模板。
            coturn_secret="$(
                docker exec coturn sh -c '
                    if [ -r /run/secrets/turn_shared_secret ]; then
                        tr -d "\r\n" < /run/secrets/turn_shared_secret
                    elif [ -r /tmp/turnserver.conf ]; then
                        grep -h "^[[:space:]]*static-auth-secret=" /tmp/turnserver.conf 2>/dev/null |
                            head -1 | awk -F= "{gsub(/[ \t\r]/,\"\",\$2); print \$2}"
                    else
                        grep -h "^[[:space:]]*static-auth-secret=" /etc/coturn/turnserver.conf 2>/dev/null |
                            head -1 | awk -F= "{gsub(/[ \t\r]/,\"\",\$2); print \$2}"
                    fi
                ' 2>/dev/null || true
            )"
        fi
        if [ -z "$coturn_secret" ] && [ -f "$COTURN_DIR/turnserver.conf" ]; then
            coturn_secret="$(
                grep -h "^[[:space:]]*static-auth-secret=" "$COTURN_DIR/turnserver.conf" 2>/dev/null |
                    head -1 | awk -F= '{gsub(/[ \t\r]/,"",$2); print $2}'
            )"
        fi

        local synapses_dir="${TJG_SECRETS_DIR:-$DEPLOY_ROOT/secrets}"
        case "$synapses_dir" in
            /*) ;;
            *) synapses_dir="$DEPLOY_ROOT/$synapses_dir" ;;
        esac
        local synapse_secret=""
        if [ -s "$synapses_dir/turn_shared_secret" ]; then
            synapse_secret="$(tr -d '\r\n' <"$synapses_dir/turn_shared_secret")"
        else
            synapse_secret="${TURN_SHARED_SECRET:-}"
        fi
        if [ -z "$synapse_secret" ] || [[ "$synapse_secret" == *"CHANGE_ME"* ]] || [[ "$synapse_secret" == __REQUIRED_* ]]; then
            log_error "TURN 共享密钥未设置或仍为占位符，拒绝使用弱默认密钥"
            log_error "请通过 scripts/ops/provision_secrets.sh 导入固定密钥，并同步 coturn 的 /run/secrets/turn_shared_secret"
            return 1
        elif [ -z "$coturn_secret" ]; then
            log_error "coturn 未挂载或未读取 /run/secrets/turn_shared_secret（拒绝跳过一致性校验）"
            log_error "请确认 coturn compose 已挂载该 secret 并通过 turnserver-entrypoint.sh 启动"
            return 1
        elif [ "$coturn_secret" != "$synapse_secret" ]; then
            log_error "TURN 共享密钥不一致（值已脱敏）；请同步 coturn 与固定密钥源后重新预置/部署"
            return 1
        else
            log_success "TURN 共享密钥一致"
        fi
    else
        log_warning "coturn 不可用，VoIP 通话功能将不可用（不影响其他服务）"
    fi
}

# =============================================================================
# 监控栈启动（prometheus / alertmanager / grafana / node-exporter / alert-handler）
# =============================================================================
# 监控栈通过独立的 `docker-compose.monitoring.yml` 编排（此前是裸 `docker run`
# 手工起的，配置能改、栈无法重建）。监控容器之间走自有网络，只有 prometheus /
# postgres-exporter 额外接入核心栈网络，因此仍需在核心栈起来之后再启动。
#
# **非致命**：监控不在对外服务关键路径上，任一环节失败只告警、返回 0，
# 不触发核心栈回滚。用 `--no-monitoring` 可整体跳过。
MONITORING_COMPOSE_FILE="docker-compose.monitoring.yml"
MONITORING_PROJECT="synapse-monitoring"

# 拆除核心栈之前先停监控栈。
#
# 为什么必须先停：prometheus 与 postgres-exporter 需要访问业务容器，因此仍
# 接入 `synapse_network`；只要它们在跑，核心栈的 `compose down` 就无法回收
# 该网络（network has active endpoints），`remove_existing_deployment` 只能
# 打一条"仍被占用"的告警了事（问题清单 §2.7）。停掉监控栈即断开全部
# attachment，网络才能被真正删除。`down` 不会删 external 网络本身，安全。
#
# **非致命**：这里失败只告警；随后的网络清理会再次检查占用情况。
stop_monitoring() {
    DEPLOYMENT_PHASE="stop-monitoring"
    if [ ! -f "$DEPLOY_ROOT/$MONITORING_COMPOSE_FILE" ]; then
        return 0
    fi
    if ! compose -p "$MONITORING_PROJECT" -f "$MONITORING_COMPOSE_FILE" ps -q 2>/dev/null | grep -q .; then
        log_info "监控栈未在运行，跳过停止"
        return 0
    fi
    log_info "停止监控栈以释放业务网络 (project=$MONITORING_PROJECT)..."
    if compose -p "$MONITORING_PROJECT" -f "$MONITORING_COMPOSE_FILE" down --remove-orphans >/dev/null 2>&1; then
        log_success "监控栈已停止，业务网络已释放"
    else
        log_warning "监控栈停止失败（不影响核心栈）；网络可能仍被占用"
    fi
    return 0
}

start_monitoring() {
    DEPLOYMENT_PHASE="monitoring"
    if [ "$CHECK_MONITORING" != "true" ]; then
        log_info "跳过监控栈启动 (--no-monitoring)"
        return 0
    fi
    if [ ! -f "$DEPLOY_ROOT/$MONITORING_COMPOSE_FILE" ]; then
        log_warning "未找到 ${MONITORING_COMPOSE_FILE}，跳过监控栈"
        return 0
    fi

    # 网络由核心栈创建；没有它监控栈抓不到 synapse-app:9090。
    # 名字必须与两份 compose 里的 `name:` 一致 —— 那里刻意用 ${SYNAPSE_NETWORK_NAME}
    # 而非 ${COMPOSE_PROJECT_NAME}，因为监控栈是以 `-p synapse-monitoring` 启动的，
    # `-p` 会覆盖 COMPOSE_PROJECT_NAME，导致监控栈去引用一个不存在的网络。
    local net="${SYNAPSE_NETWORK_NAME:-synapse_network}"
    if ! docker network inspect "$net" >/dev/null 2>&1; then
        log_warning "网络 $net 不存在（核心栈未启动？），跳过监控栈"
        return 0
    fi

    # 抓取凭证（app-token / worker-token）已由 ensure_prometheus_tokens 在启动核心栈前生成；
    # 这里只做缺失检查（prometheus 挂载目录而非文件时读不到 token）。
    local token_name
    for token_name in app-token worker-token; do
        if [ ! -s "$DEPLOY_ROOT/prometheus/auth/$token_name" ]; then
            log_warning "缺少 prometheus/auth/$token_name，对应的 /metrics 抓取会失败（请先在宿主机生成）"
        fi
    done

    log_info "启动监控栈 (project=$MONITORING_PROJECT)..."
    # --force-recreate：核心栈重建时会连带重建共享网络（remove_existing_deployment），
    # 而监控栈是独立 project、其容器仍绑定已失效的旧网络 ID。此时若复用旧容器，
    # `up` 会因 "failed to set up container networking: network ... not found" 失败
    # （2026-10-10 实测）。强制重建可保证监控容器始终挂到当前网络。
    if compose -p "$MONITORING_PROJECT" -f "$MONITORING_COMPOSE_FILE" up -d --remove-orphans --force-recreate >/dev/null 2>&1; then
        log_success "监控栈已启动: prometheus / alertmanager / grafana / node-exporter / alert-handler"
    else
        log_warning "监控栈启动失败（不影响核心服务）。手动排查:"
        log_warning "  cd $DEPLOY_ROOT && docker compose -p $MONITORING_PROJECT -f $MONITORING_COMPOSE_FILE up -d --force-recreate"
    fi
    return 0
}

# =============================================================================
# HTTPS 端点验证 (https://matrix.top)
# =============================================================================
verify_https_endpoints() {
    DEPLOYMENT_PHASE="verify-https"
    log_info "验证 HTTPS 端点 (${SERVER_NAME:-matrix.top})..."

    local https_port="${HTTPS_PORT:-443}"
    local server_name="${SERVER_NAME:-matrix.top}"
    local base="https://${server_name}"
    [ "$https_port" != "443" ] && base="$base:$https_port"

    # 与 verify_health_endpoints 同理：nginx 的宿主端口绑在 `${LAN_IP:-0.0.0.0}`
    # （见 docker-compose.yml），设了 LAN_IP 时回环地址上没有监听，而 /etc/hosts
    # 通常把 matrix.top 指到 127.0.0.1 —— 直连会得到
    # `curl: (35) LibreSSL SSL_connect: SSL_ERROR_SYSCALL`（连接被重置）。
    # 用 `--resolve` 把 TCP 目标换成 LAN_IP，SNI/Host 仍是 matrix.top，
    # 这样校验的才是"局域网设备真正访问的那条路径"。
    local resolve_opts=()
    case "${LAN_IP:-0.0.0.0}" in
        0.0.0.0 | "") ;;
        *) resolve_opts=(--resolve "${server_name}:${https_port}:${LAN_IP}") ;;
    esac

    # 超时是硬性要求：nginx 可能接受 TCP 却不返回响应，没有 --max-time 会让
    # 整个部署永久挂起（run_step 本身没有超时包装）。
    curl -kfsS --connect-timeout 3 --max-time 10 ${resolve_opts[@]+"${resolve_opts[@]}"} "$base/health" >/dev/null ||
        {
            log_error "HTTPS 健康检查失败: $base/health"
            return 1
        }
    curl -kfsS --connect-timeout 3 --max-time 10 ${resolve_opts[@]+"${resolve_opts[@]}"} "$base/_matrix/client/versions" >/dev/null ||
        {
            log_error "HTTPS API 检查失败: $base/_matrix/client/versions"
            return 1
        }
    curl -kfsS --connect-timeout 3 --max-time 10 ${resolve_opts[@]+"${resolve_opts[@]}"} "$base/.well-known/matrix/server" >/dev/null ||
        { log_warning "HTTPS .well-known/matrix/server 检查失败（不影响核心功能）"; }

    log_success "HTTPS 验证通过: $base"
}

# ── .env 权限收紧（P1-5） ─────────────────────────────────────────────────────
#
# `.env` 里是 POSTGRES_PASSWORD / SECRET_KEY / ADMIN_SHARED_SECRET 等**全部密钥**，
# 而 `cp .env.example .env` 与手工创建都受 umask 影响（实测本机为 0644），
# 即"同机任何用户都能读到全部密钥"。
#
# 这里不把"曾经 chmod 过"当作已兑现：收紧后**重新读一次权限位**，只要仍含
# group/other 位就拒绝继续部署（fail-closed）。属主不是当前用户时 chmod 会失败，
# 那种情况必须人工处理，而不是带着 0644 继续跑。
#
# `../.env`（docker/docker-compose.yml 用的那份）同样含密钥，一并收紧。
env_file_mode() {
    stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1" 2>/dev/null
}

harden_env_permissions() {
    local file mode tightened
    for file in .env ../.env; do
        [ -f "$file" ] || continue
        mode="$(env_file_mode "$file")"
        # 读不到权限位 ⇒ **拒绝继续**，不能 `continue` 跳过。
        # 两种 `stat` 形态都失败时（例如目录不可搜索、`stat` 被裁剪掉），"跳过这个文件"
        # 等于"把含全部密钥的 .env 当成已检查通过" —— 那是 fail-open，与本函数
        # 上面那句"只要仍含 group/other 位就拒绝部署"直接矛盾。
        # ⚠️ 2026-10-30 修：原先这里写的是 `[ -n "$mode" ] || continue`，
        #    注释声称 fail-closed，实际在 stat 失败时静默放行。
        if [ -z "$mode" ]; then
            log_error "$file 存在但读不到权限位（stat 失败），无法确认密钥是否对同机其他用户可见"
            log_error "  拒绝继续部署（fail-closed）。请确认该文件可 stat，例如: ls -l $file"
            exit 1
        fi
        case "$mode" in
            600 | 400) continue ;;
        esac
        chmod 600 "$file" 2>/dev/null || true
        tightened="$(env_file_mode "$file")"
        case "$tightened" in
            600 | 400) ;;
            *)
                log_error "$file 权限为 ${tightened:-未知}（含 group/other 可读位），密钥对同机其他用户可见"
                log_error "  自动收紧失败（通常是属主不是当前用户），拒绝继续部署"
                log_error "  处理: sudo chown \$(id -un) $file && chmod 600 $file"
                exit 1
                ;;
        esac
        log_warning "$file 权限 ${mode} -> ${tightened}（含密钥，同机其他用户不应可读）"
    done
}

check_env_file() {
    DEPLOYMENT_PHASE="environment-check"
    log_info "检查环境变量配置..."

    if [ ! -f ".env" ]; then
        if [ "$PROVISION_SECRETS_ONLY" = "true" ]; then
            cp .env.example .env
            log_warning "已从 .env.example 创建 .env（显式预置模式）"
        else
            log_error "缺少 docker/deploy/.env；常规部署不再自动复制模板或生成随机密钥。"
            log_error "请先显式执行一次性预置： ./deploy.sh --provision-secrets"
            exit 1
        fi
    fi

    harden_env_permissions

    # 仅显式 --provision-secrets 允许为缺失项生成固定值；常规部署只校验，
    # 绝不重建/清缓存/换机时静默生成新密钥导致全端失配。
    if [ "$PROVISION_SECRETS_ONLY" = "true" ]; then
        chmod +x scripts/generate-secrets.sh
        ./scripts/generate-secrets.sh missing >/dev/null
    fi

    # 口令强度闸门。
    #
    # 判据复用 generate-secrets.sh 的 `check-password`（口令强度的单一实现），
    # 不在这里另抄一份弱口令名单 —— 两份名单必然漂移。
    if ! ./scripts/generate-secrets.sh check-password postgres >/dev/null 2>&1; then
        log_error "POSTGRES_PASSWORD 属于弱口令，拒绝部署。"
        log_error "  请通过显式密钥预置/轮换写入固定强口令： ./deploy.sh --provision-secrets"
        log_error "  或显式放行（不推荐）： ALLOW_WEAK_DB_PASSWORD=1 ./deploy.sh <命令>"
        exit 1
    fi

    load_env

    # 部署强制 app_only + mTLS required：与容器 entrypoint 共用同一校验脚本。
    # 通过 compose 同款默认值补齐未显式写入 .env 的项；若 .env 显式写了放宽值则
    # 这里会收到该值并直接拒绝，不允许 matrix_open/audit/optional/off。
    if ! env \
        SYNAPSE_DEPLOYMENT_LOCKDOWN=1 \
        CLIENT_ACCESS_MODE="${CLIENT_ACCESS_MODE:-app_only}" \
        CLIENT_ACCESS_MTLS_MODE="${CLIENT_ACCESS_MTLS_MODE:-required}" \
        bash "$PROJECT_ROOT/docker/scripts/check_client_access_runtime_env.sh"; then
        log_error "客户端访问运行模式配置无效，拒绝部署。"
        log_error "  项目不支持 Web 客户端，部署必须保持 CLIENT_ACCESS_MODE=app_only 与 CLIENT_ACCESS_MTLS_MODE=required。"
        exit 1
    fi
    case "$(printf '%s' "${CLIENT_ACCESS_ATTESTATION_VERIFIER_MODE:-${ATTESTATION_VERIFIER_MODE:-development}}" | tr '[:upper:]' '[:lower:]' | tr -d '[:space:]')" in
        production | prod)
            log_info "应用证明验证器模式: production（ATTESTATION_VERIFIER_EMBEDDED=false，独立 verifier: ${ATTESTATION_VERIFICATION_URL}）"
            ;;
        *)
            log_info "应用证明验证器模式: development（参考/测试契约 stub；生产切换见 docker/deploy/attestation-verifier.production.env.example）"
            ;;
    esac

    local required_vars=(
        SERVER_NAME
        PUBLIC_BASEURL
        POSTGRES_PASSWORD
        REDIS_PASSWORD
        ADMIN_SHARED_SECRET
        REGISTRATION_SHARED_SECRET
        SECRET_KEY
        MACAROON_SECRET
        FORM_SECRET
        # 空值不被接受：它会让 HKDF 用零熵输入派生密钥，联邦签名私钥会以
        # 看似加密、实则无保密性的形式入库（详见 docker-compose.yml 同处注释）。
        FEDERATION_MASTER_KEY
        # 以下两项在 docker-compose.yml 里以 `:?` 强制非空；列在这里是为了在
        # 生成密钥阶段就给出可读报错，而不是留给稍后的 `compose config` 抛原始错误。
        TOKEN_HASH_SECRET
        WORKER_REPLICATION_SECRET
        # 联邦签名种子：必须是 base64 编码的 32 字节（`openssl rand -base64 32`）。
        # 服务启动时会把它当作 ed25519 种子加载（并校验与 server.signing_key_path
        # 指向的密钥一致），占位符会让容器反复重启而不是静默用一把假密钥签名。
        FEDERATION_SIGNING_KEY
    )
    local missing_vars=()
    local var

    for var in "${required_vars[@]}"; do
        if is_placeholder "${!var:-}"; then
            missing_vars+=("$var")
        fi
    done

    if [ ${#missing_vars[@]} -ne 0 ]; then
        log_error "以下环境变量需要配置: ${missing_vars[*]}"
        exit 1
    fi

    if [ "${ENABLE_SSL:-false}" = "true" ]; then
        [ -f "ssl/${SSL_CERT:-cert.pem}" ] || {
            log_error "启用 SSL 时必须提供证书: ssl/${SSL_CERT:-cert.pem}"
            exit 1
        }
        [ -f "ssl/${SSL_KEY:-key.pem}" ] || {
            log_error "启用 SSL 时必须提供私钥: ssl/${SSL_KEY:-key.pem}"
            exit 1
        }
    fi

    compose config >/dev/null
    log_success "环境变量配置检查通过"
}

create_directories() {
    DEPLOYMENT_PHASE="directory-setup"
    log_info "创建必要目录..."
    # 注意：不要 mkdir config —— 配置的唯一真相源是 $PROJECT_ROOT/docker/config/，
    # 在 deploy 目录下创建空的 config/ 会形成"看似有副本"的假象，并让 compose
    # 挂载到空目录（镜像内 /app/config 本身为空，服务会因缺配置启动失败）。
    # 不建 wal_archive：WAL 归档已关闭（archive_mode=off，2026-10-30），
    # 目录不再被任何挂载使用。
    mkdir -p ssl media logs backups
    # $SYNAPSE_DATA_DIR 是 /app/data 的宿主机落点（见 docker-compose.yml 的 volumes
    # 注释）。必须在 `compose up` 之前存在，否则 Docker 会代为创建；那样在 Linux
    # 上目录属主是 root，而容器以 uid 1000 运行，后续写 signing.key 可能失败。
    mkdir -p "$SYNAPSE_DATA_DIR"
    # P3-fix: migrations are no longer a hand-synced copy under docker/deploy/.
    # The migrator mounts the canonical $PROJECT_ROOT/migrations directly, so that
    # is what must exist (and contain a baseline) before we start containers.
    [ -d "$PROJECT_ROOT/migrations" ] || {
        log_error "canonical migrations 目录不存在: $PROJECT_ROOT/migrations"
        exit 1
    }
    ls "$PROJECT_ROOT"/migrations/00000000_unified_schema_v*.sql >/dev/null 2>&1 || {
        log_error "canonical migrations 目录缺少统一基线脚本 (00000000_unified_schema_v*.sql)"
        exit 1
    }
    # 配置同 migrations 一样只有一份：$PROJECT_ROOT/docker/config/。
    # compose 以 `../config` 挂载它，docker/Dockerfile 也从同一路径打进镜像。
    for cfg in homeserver.yaml rate_limit.yaml postgres.conf; do
        [ -f "$PROJECT_ROOT/docker/config/$cfg" ] || {
            log_error "缺少配置文件: $PROJECT_ROOT/docker/config/$cfg"
            exit 1
        }
    done
    log_success "目录与配置文件检查完成"
}

backup_current_state() {
    DEPLOYMENT_PHASE="backup"
    log_info "为回滚创建备份..."

    local current_image
    current_image="$(local_image_ref)"

    # 回滚源选择：优先使用镜像标签；若标签不存在（上一次部署已删除本地标签）但旧
    # 容器仍在运行，则回退到旧容器实际使用的镜像 ID。否则本次部署将失去可用的
    # 回滚目标，失败时只能"无回滚"，可靠性无法保证。
    local rollback_source=""
    if docker image inspect "$current_image" >/dev/null 2>&1; then
        rollback_source="$current_image"
    elif docker inspect synapse-app >/dev/null 2>&1; then
        rollback_source="$(docker inspect synapse-app --format '{{.Image}}' 2>/dev/null || true)"
        if [ -n "$rollback_source" ]; then
            log_warning "本地标签 $current_image 不存在，改用运行中 synapse-app 容器的镜像作为回滚源"
        fi
    fi

    if [ -n "$rollback_source" ]; then
        # 清理本项目的历史 rollback 标签：每次部署仅保留即将创建的最新一个，
        # 避免 rollback-* 镜像无限累积（每个约 200MB）。只匹配当前镜像所属仓库
        # （`${current_image%:*}`），不能全局 grep ':rollback-' —— 那会误删本机
        # 其他项目/其他 checkout 的回滚镜像。
        local old_rollback
        while IFS= read -r old_rollback; do
            case "$old_rollback" in
                "${current_image%:*}:rollback-"*)
                    docker rmi -f "$old_rollback" >/dev/null 2>&1 || true
                    ;;
            esac
        done < <(docker images --format '{{.Repository}}:{{.Tag}}' 2>/dev/null || true)
        ROLLBACK_IMAGE_TAG="${current_image%:*}:rollback-${TIMESTAMP}"
        if docker tag "$rollback_source" "$ROLLBACK_IMAGE_TAG"; then
            log_info "已保存旧镜像标签: $ROLLBACK_IMAGE_TAG"
        else
            ROLLBACK_IMAGE_TAG=""
            log_warning "创建回滚镜像标签失败，本次部署将无镜像回滚目标"
        fi
    else
        log_info "无可用的旧镜像作为回滚目标（疑似首次部署）"
    fi

    if compose ps --status running 2>/dev/null | grep -Eq 'postgres|redis|synapse|nginx'; then
        chmod +x scripts/backup.sh
        local backup_output
        backup_output="$(./scripts/backup.sh)"
        echo "$backup_output"
        ROLLBACK_BACKUP="$(echo "$backup_output" | awk -F': ' '/备份文件:/ {print $2}' | tail -n 1)"
        if [ -n "$ROLLBACK_BACKUP" ] && [ -f "$ROLLBACK_BACKUP" ]; then
            log_success "已创建回滚备份: $ROLLBACK_BACKUP"
            log_info "  注意：回滚默认**不会**还原该备份（只回滚镜像）；需要时用 --restore-db-on-rollback"
        fi
    else
        log_info "未检测到运行中的旧部署，跳过数据备份"
    fi
}

clear_project_caches() {
    DEPLOYMENT_PHASE="cache-clean"
    if [ "$SKIP_BUILD" = "true" ]; then
        log_info "跳过缓存清理 (--skip-build)"
        return 0
    fi
    log_info "彻底清理项目缓存（编译缓存 / 临时文件 / Docker 构建缓存）..."

    # 1) Rust 编译缓存
    #
    # **不再 `cargo clean` / `rm -rf target/`**（BACKEND_OPEN_ISSUES_HANDOFF_2026-10-18.md §1.4）：
    # 默认部署走 Docker 构建（SKIP_HOST_BUILD=true），主机 target 与本次部署无关，
    # 而 `target/` 是同一 worktree 里开发构建共享的 —— 清掉它会让下一次
    # `cargo build/check/test` 全量重来（本项目全量编译以小时计）。
    # 因此部署只认**自己的** target 目录；需要清理时显式开开关。
    DEPLOY_CARGO_TARGET_DIR="${DEPLOY_CARGO_TARGET_DIR:-$PROJECT_ROOT/target/deploy}"
    if [ "${DEPLOY_CLEAN_CARGO_TARGET:-false}" = "true" ]; then
        if command -v cargo >/dev/null 2>&1; then
            (cd "$PROJECT_ROOT" && CARGO_TARGET_DIR="$DEPLOY_CARGO_TARGET_DIR" cargo clean) ||
                log_warning "cargo clean 返回非零，继续兜底清理"
        else
            log_warning "未找到 cargo，跳过 cargo clean"
        fi
        rm -rf "$DEPLOY_CARGO_TARGET_DIR"
        log_info "已清理部署专用 target: $DEPLOY_CARGO_TARGET_DIR"
    else
        log_info "保留 Rust 编译缓存（共享 target 不被部署清理；如需清理：DEPLOY_CLEAN_CARGO_TARGET=true）"
    fi

    # 2) 部署临时文件：日志管道 + 历史部署日志只保留最近 10 份
    find "$LOG_DIR" -maxdepth 1 -name '.deploy_*.pipe' -delete 2>/dev/null || true
    local old_logs
    old_logs="$(ls -1t "$LOG_DIR"/deploy_*.log 2>/dev/null | tail -n +11 || true)"
    if [ -n "$old_logs" ]; then
        # shellcheck disable=SC2086
        echo "$old_logs" | xargs -r rm -f
        log_info "已清理历史部署日志: $(echo "$old_logs" | wc -l | tr -d ' ') 份"
    fi

    # 3) 系统临时目录中本项目产生的临时文件
    find "${TMPDIR:-/tmp}" -maxdepth 1 -name 'synapse-rust-*' -exec rm -rf {} + 2>/dev/null || true
    find "${TMPDIR:-/tmp}" -maxdepth 1 -name 'deploy_*.pipe' -delete 2>/dev/null || true

    # 4) Docker 构建缓存与悬空镜像
    # 注意：不清理 npm/yarn/pnpm 全局缓存——本项目为 Rust 后端，这些 JS 包管理器
    # 缓存与构建无关，且 `pnpm store prune` 会触发环境 safe-delete hook
    # （删除 ~/.cache 下大量文件），故明确移除，仅清理项目级与 Docker 缓存。
    # [O2-2] 改为有界清理：只清 7 天前的缓存，不清除其他项目的构建缓存
    docker builder prune --filter 'until=168h' -f >/dev/null 2>&1 || true
    docker buildx prune --filter 'until=168h' -f >/dev/null 2>&1 || true

    log_success "缓存清理完成"
}

rebuild_project() {
    DEPLOYMENT_PHASE="project-build"
    if [ "$SKIP_BUILD" = "true" ]; then
        log_info "跳过项目编译 (--skip-build)"
        return
    fi
    # Docker 构建已在 builder 阶段完成 cargo build --release，主机编译为冗余步骤。
    # 设置 SKIP_HOST_BUILD=true（默认）可跳过主机编译，节省 15-30 分钟。
    # 如需在 Docker 构建前做编译预检，设置 SKIP_HOST_BUILD=false。
    if [ "${SKIP_HOST_BUILD:-true}" = "true" ]; then
        log_info "跳过主机编译 (Docker 构建阶段已含编译，SKIP_HOST_BUILD=true)"
        return
    fi
    log_info "重新编译项目 (主机预检)..."
    # 主机预检产物写到部署专用 target，避免污染/复用开发共享的 `target/`
    # （见 clear_project_caches 的说明）。
    export CARGO_TARGET_DIR="${DEPLOY_CARGO_TARGET_DIR:-$PROJECT_ROOT/target/deploy}"
    if [ "$ENABLED_EXTENSIONS" = "all" ]; then
        (cd "$PROJECT_ROOT" && cargo build --release --locked --features all-extensions --bin synapse-rust --bin healthcheck)
    elif [ "$ENABLED_EXTENSIONS" = "none" ]; then
        (cd "$PROJECT_ROOT" && cargo build --release --locked --no-default-features --bin synapse-rust --bin healthcheck)
    elif [ "$ENABLED_EXTENSIONS" = "$CORE_PRIVATE_CHAT_EXTENSIONS" ]; then
        (cd "$PROJECT_ROOT" && cargo build --release --locked --no-default-features --features core-private-chat --bin synapse-rust --bin healthcheck)
    else
        (cd "$PROJECT_ROOT" && cargo build --release --locked --no-default-features --features "$ENABLED_EXTENSIONS" --bin synapse-rust --bin healthcheck)
    fi
    log_success "项目编译完成"
}

# 安全停止所有后端容器：先 SIGTERM 优雅停机（等待 STOP_TIMEOUT 秒），
# 再校验是否仍存活，最后才进入删除阶段。避免直接 `down` 造成数据/连接突断。
stop_services_gracefully() {
    DEPLOYMENT_PHASE="stop-services"
    local project="${COMPOSE_PROJECT_NAME:-synapse}"

    local running
    running="$(docker ps --filter "label=com.docker.compose.project=${project}" --format '{{.Names}}' 2>/dev/null || true)"
    if [ -z "$running" ]; then
        log_info "未检测到运行中的后端容器（project=${project}），跳过停止"
        return 0
    fi

    log_info "优雅停止后端容器 (SIGTERM，最长等待 ${STOP_TIMEOUT}s): $(echo "$running" | tr '\n' ' ')"
    if ! compose stop -t "${STOP_TIMEOUT}" >/dev/null 2>&1; then
        log_warning "compose stop 返回非零，改用逐容器 docker stop 兜底"
    fi

    local still
    still="$(docker ps --filter "label=com.docker.compose.project=${project}" --format '{{.Names}}' 2>/dev/null || true)"
    if [ -n "$still" ]; then
        log_warning "以下容器在 ${STOP_TIMEOUT}s 内未退出，将缩短超时强制停止: $(echo "$still" | tr '\n' ' ')"
        # shellcheck disable=SC2086
        echo "$still" | xargs -r docker stop -t 5 >/dev/null 2>&1 || true
        sleep 1
        still="$(docker ps --filter "label=com.docker.compose.project=${project}" --format '{{.Names}}' 2>/dev/null || true)"
        if [ -n "$still" ]; then
            log_error "容器无法停止: $(echo "$still" | tr '\n' ' ')"
            return 1
        fi
    fi

    log_success "所有后端容器已安全停止"
}

remove_existing_deployment() {
    DEPLOYMENT_PHASE="remove-old-deployment"
    log_info "删除旧容器、网络与关联资源..."

    compose down --remove-orphans || true
    docker rm -f synapse-postgres synapse-redis synapse-migrator synapse-app synapse-nginx >/dev/null 2>&1 || true

    # 显式清理项目网络：若同名网络残留（例如上次部署被中断、或容器未带 compose
    # 项目标签导致 `compose down` 未回收），后续 `compose up` 会报
    # "network with name X already exists" 并连带引发容器重名冲突，使启动步骤
    # 失败。此处仅在网络已无容器占用时删除，避免误删其它项目在用的网络。
    local net="${SYNAPSE_NETWORK_NAME:-synapse_network}"
    if docker network inspect "$net" >/dev/null 2>&1; then
        local attached
        attached="$(docker network inspect "$net" --format '{{range .Containers}}{{.Name}} {{end}}' 2>/dev/null || true)"
        if [ -z "${attached// /}" ]; then
            docker network rm "$net" >/dev/null 2>&1 || true
            log_info "已清理残留项目网络: $net"
        else
            log_warning "项目网络 $net 仍被占用，保留: ${attached}"
        fi
    fi

    # 启动前兜底校验：确保目标容器名与网络均不再残留，否则立即失败并给出明确原因。
    local leftover
    leftover="$(docker ps -a --filter 'name=^/synapse-(postgres|redis|migrator|app|nginx)$' --format '{{.Names}}' 2>/dev/null || true)"
    if [ -n "$leftover" ]; then
        log_error "存在无法清除的残留容器，会导致后续启动冲突: $(echo "$leftover" | tr '\n' ' ')"
        log_error "修复: docker rm -f $(echo "$leftover" | tr '\n' ' ')"
        return 1
    fi

    if [ "$USE_REMOTE_IMAGE" != "true" ] && [ "$SKIP_BUILD" != "true" ]; then
        docker image rm -f "$(local_image_ref)" synapse-rust-tools:local >/dev/null 2>&1 || true
    fi

    log_success "旧部署资源清理完成"
}

# 删除历史项目镜像，释放磁盘空间。安全约束：
#   - 保留 $(local_image_ref)（本次构建目标）
#   - 保留 ROLLBACK_IMAGE_TAG（本次回滚标签）
#   - 保留正在被容器引用/使用的镜像（docker rmi 本身会拒绝，force 前先判断用途）
remove_old_project_images() {
    DEPLOYMENT_PHASE="cleanup-old-images"
    if [ "$KEEP_IMAGES" = "true" ]; then
        log_info "跳过旧项目镜像清理 (--keep-images)"
        return 0
    fi
    log_info "清理历史项目镜像..."

    local keep_current keep_rollback
    keep_current="$(local_image_ref)"
    keep_rollback="${ROLLBACK_IMAGE_TAG:-}"

    # 注意：此处刻意不使用 `docker system df`。Docker Desktop 上该命令需要遍历
    # 全部镜像/层来计算磁盘占用，实测可阻塞 6 分钟以上，会让清理步骤看起来"卡死"。
    # 改为统计项目镜像数量（docker images 为本地元数据查询，毫秒级返回）。
    local images_before
    images_before="$(docker images --format '{{.Repository}}' 2>/dev/null | grep -c 'synapse-rust' || true)"

    local removed=0 skipped=0 ref repo
    while IFS= read -r ref; do
        [ -n "$ref" ] || continue
        repo="${ref%%:*}"
        case "$repo" in
            *synapse-rust*) ;;
            *) continue ;;
        esac
        if [ "$ref" = "$keep_current" ] || { [ -n "$keep_rollback" ] && [ "$ref" = "$keep_rollback" ]; }; then
            skipped=$((skipped + 1))
            continue
        fi
        if docker rmi -f "$ref" >/dev/null 2>&1; then
            removed=$((removed + 1))
            log_info "已删除旧镜像: $ref"
        else
            log_warning "未能删除镜像（可能仍被容器占用）: $ref"
        fi
    done < <(docker images --format '{{.Repository}}:{{.Tag}}' 2>/dev/null | grep -E ':.*$' || true)

    # 悬空镜像（<none>:<none>）一并回收
    docker image prune -f >/dev/null 2>&1 || true

    log_success "旧镜像清理完成: 删除 ${removed} 个，保留 ${skipped} 个 (清理前项目镜像数=${images_before:-0})"
}

build_images() {
    DEPLOYMENT_PHASE="docker-build"
    if [ "$USE_REMOTE_IMAGE" = "true" ]; then
        log_warning "复用远程镜像，feature 选择不生效（ENABLED_EXTENSIONS=${ENABLED_EXTENSIONS:-<未设置>}）"
        log_info "拉取远程镜像: $REMOTE_IMAGE"
        retry 3 5 docker pull "$REMOTE_IMAGE"
        export SYNAPSE_IMAGE="$REMOTE_IMAGE"
        export SYNAPSE_PULL_POLICY=missing
        docker image inspect "$REMOTE_IMAGE" >/dev/null
        verify_image_features "$REMOTE_IMAGE"
        log_success "远程镜像就绪: $REMOTE_IMAGE"
        return
    fi
    if [ "$SKIP_BUILD" = "true" ]; then
        log_warning "复用已有镜像，feature 选择不生效（ENABLED_EXTENSIONS=${ENABLED_EXTENSIONS:-<未设置>}）"
        log_info "跳过 Docker 镜像构建 (--skip-build)"
        if ! docker image inspect "$(local_image_ref)" >/dev/null 2>&1; then
            log_error "跳过构建但本地镜像 $(local_image_ref) 不存在"
            exit 1
        fi
        # 与下面 build 分支同理：必须显式导出，不能靠 compose 的默认值巧合对齐。
        export SYNAPSE_IMAGE="$(local_image_ref)"
        verify_image_features "$SYNAPSE_IMAGE"
        return
    fi
    log_info "构建新的 Docker 镜像..."
    local feature_args
    feature_args="$(docker_feature_args)"
    # OCI 标签（`org.opencontainers.image.version|created|revision`）此前一律落回
    # Dockerfile 的默认值 `dev / unknown / unknown` —— 出货镜像自报的版本是假的，
    # Trivy 报告与回滚记录都因此对不上具体 commit。这里补上三个 build-arg，
    # 口径与仓库根 `build-and-push.sh:39,47,48` 完全一致（默认取 Cargo.toml 版本，
    # `VERSION=` 可覆盖）。
    local image_version image_build_date image_vcs_ref
    image_version="${VERSION:-$(awk -F'"' '/^version = /{print $2; exit}' "$PROJECT_ROOT/Cargo.toml")}"
    image_build_date="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    image_vcs_ref="$(git -C "$PROJECT_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
    # 层缓存策略：默认 `--no-cache`（历史行为，避免陈旧层）；`--reuse-cache`
    # （或 DOCKER_BUILD_NO_CACHE=false）时复用层缓存。安全性由内容寻址保证：
    # 基础镜像 pin、Cargo.lock、构建上下文任一变化都会让相关层自动失效。
    local cache_flag="--no-cache"
    if [ "$REUSE_BUILD_CACHE" = "true" ]; then
        cache_flag=""
        log_info "复用 Docker 层缓存：源码/依赖未变时构建层直接命中（不会重新编译）"
    else
        log_info "全量重建镜像（--no-cache）：所有构建层重跑，含容器内 cargo build"
    fi
    # [O1-2] 保留 Dockerfile 顶部的 digest pin，不再用浮动 tag 覆盖。
    # 若网络抖动导致 digest 拉取失败，应改为：
    #   1) 提前 `docker pull <image>@sha256:...` 并保留在本地
    #   2) 搭建内部 registry mirror（Harbor/pull-through cache）
    #   3) 在 deploy.sh 里加"预拉取并校验 digest"步骤，失败时明确报错
    # shellcheck disable=SC2086  # cache_flag 为空时必须展开成"无参数"
    docker build $cache_flag \
        -f "$PROJECT_ROOT/docker/Dockerfile" \
        --target tools \
        --build-arg "CARGO_FEATURE_ARGS=${feature_args}" \
        --build-arg "VERSION=${image_version}" \
        --build-arg "BUILD_DATE=${image_build_date}" \
        --build-arg "VCS_REF=${image_vcs_ref}" \
        --build-arg "MIRROR_URL=${BUILD_MIRROR_URL}" \
        --build-arg "CARGO_REGISTRY=${BUILD_CARGO_REGISTRY}" \
        -t "$(local_image_ref)" \
        "$PROJECT_ROOT"
    docker image inspect "$(local_image_ref)" >/dev/null
    # 必须**显式导出** `SYNAPSE_IMAGE`：`docker build -t` 与 `docker compose up`
    # （读 `${SYNAPSE_IMAGE:-...}`）是两条独立取值路径，只靠默认值相等会让
    # "构建的镜像"与"起的镜像"在任一侧改 tag 后静默分叉 —— 跑起旧镜像却不报错。
    export SYNAPSE_IMAGE="$(local_image_ref)"
    # 自检：镜像自述的 feature 集必须与本次请求一致（build-arg 没传到 tools stage
    # 或 Dockerfile 里 label 写错时，会在这里暴露，而不是等到路由 404 才发现）。
    verify_image_features "$SYNAPSE_IMAGE"
    # tag 与 OCI label 的 `VCS_REF` 同源（都取自 git HEAD），可用于事后追溯。
    log_success "Docker 镜像构建完成: ${SYNAPSE_IMAGE} (version=${image_version} commit=${image_vcs_ref})"

    # 兜底自检：tag 里的 commit 必须等于本次构建的 commit。tag 由
    # derive_image_tag 现算，正常情况下恒等；一旦不等，说明有人用外部环境变量
    # 覆盖了 `SYNAPSE_IMAGE`（例如 `SYNAPSE_IMAGE=... ./deploy.sh`），
    # `docker images` 就会给出自信的错误答案，这里必须喊出来。
    local tag_sha=""
    if [[ "$SYNAPSE_IMAGE" =~ [.-]([0-9a-f]{7,40})(-dirty)?$ ]]; then
        tag_sha="${BASH_REMATCH[1]}"
    fi
    if [ -n "$tag_sha" ] && [ "$tag_sha" != "$image_vcs_ref" ]; then
        log_warning "镜像 tag 里的 commit (${tag_sha}) ≠ 本次构建的 commit (${image_vcs_ref}) —— 标签已失真"
        log_warning "  SYNAPSE_IMAGE 被外部环境变量覆盖；请 unset 后重跑，让 deploy.sh 现算 tag"
        log_warning "  权威值: docker image inspect ${SYNAPSE_IMAGE} --format '{{index .Config.Labels \"org.opencontainers.image.revision\"}}'"
    fi
}

wait_for_container_health() {
    local container_name="$1"
    local max_retries="${2:-30}"
    local delay="${3:-5}"
    local attempt=1
    local status

    while [ "$attempt" -le "$max_retries" ]; do
        status="$(docker inspect --format '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "$container_name" 2>/dev/null || true)"
        case "$status" in
            healthy | running)
                log_success "$container_name 状态正常: $status"
                return 0
                ;;
            unhealthy | exited | dead)
                log_error "$container_name 状态异常: $status"
                docker logs "$container_name" --tail 200 || true
                return 1
                ;;
        esac
        log_info "等待 $container_name 就绪... ($attempt/$max_retries, 当前: ${status:-unknown})"
        sleep "$delay"
        attempt=$((attempt + 1))
    done

    log_error "$container_name 在限定时间内未就绪"
    docker logs "$container_name" --tail 200 || true
    return 1
}

run_migrations() {
    DEPLOYMENT_PHASE="database-migrate"
    # ENABLED_EXTENSIONS 只决定 deploy.sh 编译哪些 cargo feature，migrator 不据此
    # 裁剪表结构（migrations 只有单一 baseline，见 migrations/README.md
    #「为什么只有一个 baseline」）。此处传参仅为观测，不影响迁移结果。
    log_info "执行数据库迁移 (ENABLED_EXTENSIONS=$ENABLED_EXTENSIONS)..."
    retry 3 5 compose run -T --rm --no-deps -e "ENABLED_EXTENSIONS=${ENABLED_EXTENSIONS}" migrator migrate </dev/null
    log_success "数据库迁移完成"
    log_info "验证数据库架构完整性..."
    retry 3 5 compose run -T --rm --no-deps -e "ENABLED_EXTENSIONS=${ENABLED_EXTENSIONS}" migrator validate </dev/null
    log_success "数据库架构验证通过"
}

# ---------------------------------------------------------------------------
# 数据库口令收敛（2026-10-15）
# ---------------------------------------------------------------------------
# 为什么必须有这一步：
#   compose 里的 `POSTGRES_PASSWORD` **只在首次 initdb 时**被 entrypoint 用来
#   创建角色。数据卷已存在时，改 `.env` 并不会改变库里的口令（角色早就建好了）
#   ⇒ app 带着新口令去连、库里还是旧口令。2026-10-15 实测正是如此：改完 `.env`
#   后必须手工 `ALTER ROLE` 才真正生效。这一步把"手工"变成部署的一部分。
#
# 探测**必须走非 loopback**：容器内 pg_hba 对 `local` 与 `127.0.0.1/32` 是
# `trust`，用它们探口令会永远"通过"（实测：错误口令 + loopback ⇒ 成功；
# 错误口令 + 容器 IP ⇒ `password authentication failed`）。
db_auth_host() {
    docker inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$1" 2>/dev/null | awk '{print $1}'
}

db_password_probe() {
    # 0 = 以给定口令通过认证；非 0 = 不一致 / 库未就绪
    local container="$1" host="$2" user="$3" db="$4" password="$5"
    [ -n "$host" ] || return 1
    docker exec -e PGPASSWORD="$password" "$container" \
        psql -w -h "$host" -U "$user" -d "$db" -tAc "SELECT 1" >/dev/null 2>&1
}

converge_db_password() {
    DEPLOYMENT_PHASE="database-password"
    local container="synapse-postgres"
    local user="${POSTGRES_USER:-postgres}"
    local db="${POSTGRES_DB:-synapse}"
    local password="${POSTGRES_PASSWORD:-}"
    local auth_host
    auth_host="$(db_auth_host "$container")"

    if db_password_probe "$container" "$auth_host" "$user" "$db" "$password"; then
        log_success "数据库口令与 .env 一致（无需收敛）"
        return 0
    fi

    log_warning "数据库口令与 .env 不一致（.env 轮换过口令，或数据卷来自更早的部署）⇒ 收敛"
    # 用容器内的本地 socket（trust）以超级用户身份改口令；口令经 psql 变量传入，
    # 由 psql 负责引用，避免口令里的引号/反斜杠破坏 SQL。
    docker exec -i -u postgres "$container" \
        psql -q -v ON_ERROR_STOP=1 -U "$user" -d "$db" \
        -v role_name="$user" -v new_password="$password" <<'SQL'
ALTER ROLE :"role_name" PASSWORD :'new_password';
SQL

    if db_password_probe "$container" "$auth_host" "$user" "$db" "$password"; then
        log_success "数据库口令已收敛"
        return 0
    fi

    log_error "数据库口令收敛失败：以 .env 的值仍无法通过认证"
    log_error "  排查：docker exec -u postgres $container psql -U $user -c '\\du'"
    log_error "  手工：docker exec -u postgres $container psql -U $user -c \"ALTER ROLE $user PASSWORD '<新口令>'\""
    return 1
}

start_services() {
    DEPLOYMENT_PHASE="service-start"
    log_info "启动基础服务..."

    compose up -d postgres redis
    wait_for_container_health synapse-postgres "${HEALTHCHECK_RETRIES:-30}" "${HEALTHCHECK_INTERVAL:-5}"
    wait_for_container_health synapse-redis "${HEALTHCHECK_RETRIES:-30}" "${HEALTHCHECK_INTERVAL:-5}"

    # 口令先与 .env 对齐，再让 migrator / app 用它 —— 顺序反了就会以旧口令连库。
    converge_db_password

    run_migrations

    # 迁移已在上面通过一次性容器（compose run --rm --no-deps）完成，
    # 此处必须使用 --no-deps，否则会沿 depends_on（migrator: service_completed_successfully）
    # 再次拉起 migrator，导致重复迁移且 ENABLED_EXTENSIONS 与本次部署不一致。
    log_info "启动 Synapse 应用..."
    compose up -d --no-deps synapse
    wait_for_container_health synapse-app "${HEALTHCHECK_RETRIES:-30}" "${HEALTHCHECK_INTERVAL:-5}"

    # 邮箱验证码等异步任务依赖 worker 消费 Redis 队列；漏启会导致队列只涨不落。
    log_info "启动后台任务 Worker..."
    compose up -d --no-deps synapse_worker
    sleep 2
    if ! docker inspect -f '{{.State.Running}}' synapse-worker 2>/dev/null | grep -q true; then
        log_error "synapse-worker 启动失败"
        docker logs --tail 50 synapse-worker 2>&1 || true
        exit 1
    fi
    log_success "synapse-worker 已启动"

    log_info "启动 Nginx..."
    compose up -d --no-deps nginx
    wait_for_container_health synapse-nginx "${HEALTHCHECK_RETRIES:-30}" "${HEALTHCHECK_INTERVAL:-5}"

    log_success "所有服务已启动"
}

verify_database() {
    DEPLOYMENT_PHASE="verify-database"
    log_info "验证数据库连接..."

    # 原实现是 `compose exec postgres psql -c "SELECT 1"`：那条连接走容器内
    # socket，pg_hba 里是 `trust` ⇒ **口令错了也照样通过**，等于没验证
    # （app 恰恰是按口令连的，于是"验证通过"与"app 连不上"可以同时成立）。
    # 这里改为走容器 IP + 显式口令，真正经过 scram-sha-256 认证。
    local container="synapse-postgres"
    local user="${POSTGRES_USER:-postgres}"
    local db="${POSTGRES_DB:-synapse}"
    local auth_host
    auth_host="$(db_auth_host "$container")"

    if ! db_password_probe "$container" "$auth_host" "$user" "$db" "${POSTGRES_PASSWORD:-}"; then
        log_error "数据库口令认证失败：以 .env 的 POSTGRES_PASSWORD 经 $auth_host:5432 连不上"
        log_error "  app 会以同样的原因连不上库（/health 的数据库探针会返回 unhealthy）"
        log_error "  处理：让 deploy.sh 重新跑一次（会执行口令收敛），或手工 ALTER ROLE"
        return 1
    fi

    log_success "数据库连接正常（已通过口令认证）"
}

# 数据库结构与项目版本一致性校验（部署门禁）：
#   1) canonical 迁移集合（migrations/*.sql，排除 .undo.sql）必须全部已应用；
#      历史折叠进 baseline 的旧版本号允许存在于 schema_migrations 中（不算差异）。
#   2) schema_migrations 中不得存在执行失败（is_success ≠ true）的迁移。
#   3) public 表数相对 baseline（00000000_unified_schema_v*.sql 的 CREATE TABLE 数）
#      的漂移不得超过 DB_DRIFT_TOLERANCE（与 schema_health_check DB-02 阈值一致）。
verify_db_version_consistency() {
    DEPLOYMENT_PHASE="verify-db-version"
    log_info "校验数据库结构与项目版本一致性..."

    local pg_user="${POSTGRES_USER:-postgres}"
    local pg_db="${POSTGRES_DB:-synapse}"

    local psql_cmd=(compose exec -T postgres psql -U "$pg_user" -d "$pg_db" -At)

    local tmp_canonical="$LOG_DIR/.dbcheck_canonical.$$"
    local tmp_applied="$LOG_DIR/.dbcheck_applied.$$"

    if ! (cd "$PROJECT_ROOT/migrations" && ls -1 ./*.sql 2>/dev/null | sed 's#^\./##; s/\.sql$//' | grep -v '\.undo$' | sort -u) >"$tmp_canonical"; then
        rm -f "$tmp_canonical" "$tmp_applied"
        log_error "无法枚举 canonical 迁移文件: $PROJECT_ROOT/migrations"
        return 1
    fi
    if ! "${psql_cmd[@]}" -c "SELECT version FROM schema_migrations ORDER BY version;" 2>/dev/null |
        sed '/^[[:space:]]*$/d' | sort -u >"$tmp_applied"; then
        rm -f "$tmp_canonical" "$tmp_applied"
        log_error "无法读取 schema_migrations（数据库迁移记录表），请确认迁移已执行"
        return 1
    fi

    local canonical_count applied_count
    canonical_count="$(wc -l <"$tmp_canonical" | tr -d ' ')"
    applied_count="$(wc -l <"$tmp_applied" | tr -d ' ')"

    # 1) canonical 迁移是否全部应用
    local missing
    missing="$(comm -23 "$tmp_canonical" "$tmp_applied" || true)"
    if [ -n "$missing" ]; then
        log_error "以下 canonical 迁移未应用到数据库（版本不一致）:"
        echo "$missing" | sed 's/^/    - /'
        log_error "修复: 重新执行迁移 (compose run --rm migrator migrate) 后重试部署"
        rm -f "$tmp_canonical" "$tmp_applied"
        return 1
    fi

    # 2) 是否存在失败迁移
    local failed
    failed="$("${psql_cmd[@]}" -c "SELECT version FROM schema_migrations WHERE is_success IS NOT TRUE ORDER BY version;" 2>/dev/null | sed '/^[[:space:]]*$/d' || true)"
    if [ -n "$failed" ]; then
        log_error "检测到执行失败的迁移记录（is_success=false）:"
        echo "$failed" | sed 's/^/    - /'
        log_error "修复: 检查应用日志中 '迁移语句执行失败' 定位具体语句，修正后重新部署"
        rm -f "$tmp_canonical" "$tmp_applied"
        return 1
    fi

    # 3) 表数漂移（相对 baseline 声明）
    #
    # 只数「独立表 + 分区父表」，排除分区子表（`relispartition`）：baseline 里
    # `CREATE TABLE events (...)` 只声明一次，而 HASH 分区会额外生成 15 张子表，
    # 用 information_schema 的 BASE TABLE 全量计数会把分区数当成 drift（2026-12-14
    # 实测 262 vs 228 ⇒ drift=34 顶红，实际独立表只有 230，drift=2）。
    # 口径与 `schema_health_check` 的 DB-02（排除 BASELINE_PARTITION_CHILD_TABLES）一致。
    local baseline_expected actual_count drift
    baseline_expected="$(
        grep -hcE '^CREATE TABLE (IF NOT EXISTS )?[a-zA-Z_][a-zA-Z0-9_]*' \
            "$PROJECT_ROOT"/migrations/00000000_unified_schema_v*.sql 2>/dev/null |
            awk '{s += $1} END {print s + 0}'
    )"
    actual_count="$("${psql_cmd[@]}" -c \
        "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT c.relispartition;" 2>/dev/null |
        sed '/^[[:space:]]*$/d' | head -1 || true)"

    rm -f "$tmp_canonical" "$tmp_applied"

    if [ -n "$baseline_expected" ] && [ "$baseline_expected" -gt 0 ] && [ -n "$actual_count" ]; then
        drift=$((actual_count - baseline_expected))
        if [ "${drift#-}" -gt "$DB_DRIFT_TOLERANCE" ]; then
            log_error "数据库结构与项目版本不一致: baseline 期望 ${baseline_expected} 张表，实际 ${actual_count} 张 (drift=${drift}，阈值 ±${DB_DRIFT_TOLERANCE})"
            log_error "修复: 确认是否存在残留废弃表（如 *_legacy）或缺失迁移，再重新部署"
            return 1
        fi
        log_info "表数一致性: baseline=${baseline_expected}, 实际=${actual_count}, drift=${drift} (阈值 ±${DB_DRIFT_TOLERANCE})"
    else
        log_warning "无法计算 baseline 表数（缺少 00000000_unified_schema_v*.sql），跳过表数漂移校验"
    fi

    # 4) 同步覆盖索引不得把事件正文 `content` 放进 INCLUDE（BE-12）。
    # 基线 v12.0.2 已经修掉，但老库只有"基线 checksum 变化 ⇒ 重放基线"这一条路
    # 才会执行到那段 DO 块；迁移记录表本身看不出索引是旧是坏。这里直接读
    # `pg_indexes` 兜底：旧定义一旦残留，索引体积/写入放大会悄悄回归而无人察觉。
    local sync_index_def
    sync_index_def="$("${psql_cmd[@]}" -c \
        "SELECT COALESCE(indexdef, '') FROM pg_indexes WHERE schemaname = current_schema() AND indexname = 'idx_events_sync_covering';" \
        2>/dev/null | sed '/^[[:space:]]*$/d' | head -1 || true)"
    if [ -z "$sync_index_def" ]; then
        log_warning "未找到索引 idx_events_sync_covering，跳过覆盖列校验"
    elif printf '%s' "$sync_index_def" | grep -qi 'INCLUDE[^)]*content'; then
        log_warning "索引 idx_events_sync_covering 仍 INCLUDE(content)：正文进了索引，索引体积与写入开销会被放大"
        log_warning "修复: 低峰期执行 (compose run --rm migrator migrate) 重放基线，或手工 CREATE INDEX CONCURRENTLY 重建为 INCLUDE (event_id, sender, event_type, origin_server_ts)"
    else
        log_info "索引定义校验通过: idx_events_sync_covering 未包含 content 覆盖列"
    fi

    log_success "数据库与项目版本一致性校验通过 (canonical=${canonical_count}, 已应用记录=${applied_count}, 失败=0)"
}

# 待回填（v12+ 且无任何 state_group 记录）房间数；查询失败输出空串，由调用方判红。
# 判据与回填脚本 find_unbackfilled_rooms() 完全一致，避免"门禁说没有、脚本说要补"。
# ⚠️ `rooms.room_version` 是 TEXT（基线 schema），不能直接跟整数比较 ——
#    `room_version >= 12` 会报 `operator does not exist: text >= integer`。
#    版本号允许 `12.1` 这类写法，故按主版本号 `split_part(..., '.', 1)` 取整比较。
state_group_gap_count() {
    local pg_user="${POSTGRES_USER:-postgres}"
    local pg_db="${POSTGRES_DB:-synapse}"
    compose exec -T postgres psql -U "$pg_user" -d "$pg_db" -At -c \
        "SELECT count(*) FROM rooms r WHERE split_part(COALESCE(r.room_version, '0'), '.', 1)::int >= 12 AND NOT EXISTS (SELECT 1 FROM state_groups sg WHERE sg.room_id = r.room_id);" \
        2>/dev/null | sed '/^[[:space:]]*$/d' | head -1
}

# 存量房间 state group 回填（问题清单 2026-10-31 §2.1 / §3.5）
#
# 为什么必须是部署步骤：v12+ 房间的 current state 只能从 `state_groups` 读，
# 而代码侧没有回退到时间戳推导的开关（`SYNAPSE_ALLOW_STATE_TS_FALLBACK` 已于 2026-12 删除）。
# 早于 state group 写入路径上线的历史房间没有记录 ⇒ `GET /rooms/{id}/state`
# 恒 500（2026-10-31 实测，好友分组接口连带 500）。数据缺口不补，代码再正确
# 也只能返回 500，而部署门禁此前完全看不见这一点。
#
# 先数后跑：回填脚本要宿主 python3 + asyncpg + python-dotenv，部署机不保证有。
# 每次部署都硬依赖，会把"根本没有存量缺口"的正常部署也变成缺依赖失败，所以
# 只有真存在待回填房间时才要求这些依赖（失败时打出房间数，这是 §3.5 的判据）。
backfill_room_state_groups() {
    DEPLOYMENT_PHASE="backfill-state-groups"
    local pending
    pending="$(state_group_gap_count)"

    if ! [[ "$pending" =~ ^[0-9]+$ ]]; then
        log_error "无法统计待回填房间数（rooms / state_groups 查询失败）"
        return 1
    fi
    if [ "$pending" -eq 0 ]; then
        log_success "存量房间 state group 完整（v12+ 房间无缺口）"
        return 0
    fi

    log_warning "发现 ${pending} 个 v12+ 房间缺少 state group：这些房间的 GET /rooms/{id}/state 会返回 500 ⇒ 执行回填"

    local script="$PROJECT_ROOT/scripts/migration/backfill_state_groups.py"
    if [ ! -f "$script" ]; then
        log_error "待回填房间数=${pending}，但回填脚本不存在: $script"
        return 1
    fi
    if ! command -v python3 >/dev/null 2>&1; then
        log_error "待回填房间数=${pending}，但宿主机没有 python3，无法执行回填"
        log_error "  修复: 安装 python3 后重跑部署；或手工执行 $script"
        return 1
    fi
    if ! python3 -c 'import asyncpg, dotenv' >/dev/null 2>&1; then
        log_error "待回填房间数=${pending}，但 python3 缺少回填依赖（asyncpg / python-dotenv）"
        log_error "  修复: python3 -m pip install -r ${PROJECT_ROOT}/scripts/migration/requirements.txt 后重跑部署"
        return 1
    fi

    # 口令经环境变量交给 python 构造 DSN：不出现在 argv（ps 可见），
    # 也不需要 shell 侧手工转义 URL 里的特殊字符。
    local db_url
    db_url="$(
        POSTGRES_USER="$pg_user" POSTGRES_PASSWORD="${POSTGRES_PASSWORD:-}" \
            POSTGRES_DB="$pg_db" POSTGRES_PORT="${POSTGRES_PORT:-5432}" python3 - <<'PY'
import os
import urllib.parse

quote = lambda v: urllib.parse.quote(v, safe="")
print(
    "postgresql://%s:%s@127.0.0.1:%s/%s"
    % (
        quote(os.environ["POSTGRES_USER"]),
        quote(os.environ["POSTGRES_PASSWORD"]),
        os.environ["POSTGRES_PORT"],
        os.environ["POSTGRES_DB"],
    )
)
PY
    )"
    if [ -z "$db_url" ]; then
        log_error "无法构造回填脚本的数据库连接串（待回填房间数=${pending}）"
        return 1
    fi

    # 宿主 127.0.0.1:5432 由 compose 发布（见 docker-compose.yml 的 postgres.ports）
    if ! DATABASE_URL="$db_url" python3 "$script"; then
        log_error "state group 回填执行失败（待回填房间数=${pending}）"
        return 1
    fi

    # 回填脚本在"仍有房间未补齐"时也只打印、返回 0 ⇒ 必须再核一次库，
    # 否则"脚本跑过"会被误读成"缺口已消除"。
    local remaining
    remaining="$(state_group_gap_count)"
    if ! [[ "$remaining" =~ ^[0-9]+$ ]] || [ "$remaining" -ne 0 ]; then
        log_error "回填后仍有 ${remaining:-?} 个 v12+ 房间缺少 state group（回填前=${pending}）"
        log_error "  复核: DATABASE_URL=<...> python3 scripts/migration/backfill_state_groups.py --verify"
        return 1
    fi

    log_success "存量房间 state group 回填完成（${pending} 个房间）"
}

verify_health_endpoints() {
    DEPLOYMENT_PHASE="verify-health"
    log_info "验证健康检查接口..."

    local health_body
    health_body="$(curl -fsS --connect-timeout 3 --max-time 10 "http://localhost:${SYNAPSE_PORT:-8008}/health")" || {
        log_error "无法获取 /health 响应"
        return 1
    }
    # nginx 的宿主绑定地址是 `${LAN_IP:-0.0.0.0}`（见 docker-compose.yml）：
    # 设了 LAN_IP 时端口只发布在局域网地址上，`localhost:80` 会被拒 —— 健康检查
    # 必须跟着绑定地址走，否则部署门禁会在"真机可访问"的配置上误报失败。
    local http_host="localhost"
    case "${LAN_IP:-0.0.0.0}" in
        0.0.0.0 | "") ;;
        *) http_host="$LAN_IP" ;;
    esac
    curl -fsS --connect-timeout 3 --max-time 10 "http://${http_host}:${HTTP_PORT:-80}/health" >/dev/null
    curl -fsS --connect-timeout 3 --max-time 10 "http://localhost:${SYNAPSE_PORT:-8008}/_matrix/client/versions" >/dev/null

    # B-7：断言本部署**不持有房间密钥**。
    # 配了 server.megolm_device_id，服务端就能读所有加密房间 —— 那么"私聊是 E2EE"
    # 这条承诺对这个部署就是假的。部署脚本是最后一道能看见真实运行态的地方。
    #
    # 字段**缺失也算失败**：旧镜像没有这个字段，必须让它显式暴露出来，
    # 而不是"读不到就默认通过"。
    if ! printf '%s' "$health_body" | grep -Eq '"server_holds_room_keys"'; then
        log_error "/health 缺少 server_holds_room_keys 字段（镜像过旧？）⇒ 无法证明本部署不持有房间密钥"
        return 1
    fi
    if printf '%s' "$health_body" | grep -Eq '"server_holds_room_keys"[[:space:]]*:[[:space:]]*true'; then
        log_error "本部署启用了服务端 megolm（server_holds_room_keys=true）：服务端可读所有加密房间！"
        log_error "请删除 server.megolm_device_id 后重新部署；否则不得对外声称端到端加密。"
        return 1
    fi

    log_success "健康检查与 API 基础接口验证通过（server_holds_room_keys=false）"
}

# 已知告警白名单（格式: 匹配子串|原因）。
# 这些告警来自基础镜像或宿主 Docker 环境，与本次部署正确性无关；任何不在白名单
# 内的 WARNING 都被视为"需要修复的问题"。新增条目必须写明可核实的原因。
#
# ⚠️ 级别判据锚定在**级别字段**上，不是"消息里出现了 WARN/ERROR 这个词"。
# 旧写法 `(^|[^A-Za-z])(WARN(ING)?)([^A-Za-z]|$)` 会把 INFO 文案里的
# "Topology validation WARNING …"/"PASSED with 1 warning(s)" 当成告警，
# 白名单因此被迫为噪音写条目，真告警与假告警混在一张表里就没人看了。
#
# 支持的两种落盘形态（docker compose 会在行首加 `container  | ` 前缀，
# 因此不锚定行首，改为锚定 timer / `"level"` 字段）：
#   1) text：tracing fmt + uptime timer，可能带 ANSI 颜色
#      `0.123456789s  WARN synapse_web::x: src/x.rs:1: msg`
#   2) json：`logging.format=json`
#      `{"timestamp":"0.1s","level":"WARN","fields":{...}}`
#
# 保持 POSIX ERE（刻意不用 `\b`，也不依赖 GNU 扩展）：`\b` 不属于 POSIX ERE ——
# GNU grep（CI）与 macOS BSD grep 支持它，但 toybox / busybox 的某些构建会**静默
# 失配**（实测 2026-10-15）。静默失配会让门禁"什么都没匹配到却打印通过"（假绿），
# 比直接报错危险得多 —— 这正是下面 verify_log_filters_are_live 存在的原因。
LOG_LEVEL_ANSI='([[:cntrl:]]\[[0-9;]*m)*'
LOG_LEVEL_RE_ERROR="([0-9]+(\\.[0-9]+)?s[[:space:]]*${LOG_LEVEL_ANSI}[[:space:]]*ERROR[^A-Za-z]|\"level\"[[:space:]]*:[[:space:]]*\"ERROR\")"
LOG_LEVEL_RE_WARN="([0-9]+(\\.[0-9]+)?s[[:space:]]*${LOG_LEVEL_ANSI}[[:space:]]*WARN(ING)?[^A-Za-z]|\"level\"[[:space:]]*:[[:space:]]*\"WARN(ING)?\")"

# 过滤器**自检**：用必然含 ERROR/WARN 的样本证明匹配真的生效，并用一条"INFO 文案
# 里带 warning 字样"的反例证明判据没有退化成按单词匹配。没有这一步，"过滤器坏了"
# 与"日志很干净"在输出上完全不可区分 —— 而两者的运维含义相反。
verify_log_filters_are_live() {
    # 正例：text（无 ANSI / 带 ANSI）与 json 三种真实落盘形态 + compose 前缀
    local positives=(
        'synapse-app  | 0.100000000s  WARN synapse_web::probe: src/probe.rs:1: canary'
        $'synapse-app  | 0.100000000s \033[33m WARN\033[0m synapse_web::probe: src/probe.rs:1: canary'
        '{"timestamp":"0.1s","level":"WARN","fields":{"message":"canary"}}'
        'synapse-app  | 0.100000000s ERROR synapse_web::probe: src/probe.rs:1: canary'
        $'synapse-app  | 0.100000000s \033[31mERROR\033[0m synapse_web::probe: src/probe.rs:1: canary'
        '{"timestamp":"0.1s","level":"ERROR","fields":{"message":"canary"}}'
    )
    local sample
    for sample in "${positives[@]}"; do
        # 与主判据同口径（-Ei）：主路径是大小写不敏感的，自检必须一致。
        if ! printf '%s\n' "$sample" | grep -Eqi "$LOG_LEVEL_RE_ERROR|$LOG_LEVEL_RE_WARN"; then
            log_error "日志级别过滤器自检失败：正例未被匹配到（过滤器失效 ⇒ 日志门禁不可信）"
            log_error "  样本: ${sample}"
            return 1
        fi
    done

    # 反例：INFO 级别、但文案里出现 WARNING/warning 的行 **不得** 被判为告警
    local negatives=(
        'synapse-app  | 0.100000000s  INFO topology_validator: src/x.rs:107: Topology validation WARNING warning=worker.stream_writers'
        'synapse-app  | 0.100000000s  INFO topology_validator: src/x.rs:111: Topology validation: PASSED with 1 warning(s)'
        '{"timestamp":"0.1s","level":"INFO","fields":{"message":"warning: canary"}}'
    )
    for sample in "${negatives[@]}"; do
        if printf '%s\n' "$sample" | grep -Eqi "$LOG_LEVEL_RE_ERROR|$LOG_LEVEL_RE_WARN"; then
            log_error "日志级别过滤器自检失败：INFO 行里的 'warning' 被误判为告警（判据退化为按单词匹配）"
            log_error "  样本: ${sample}"
            return 1
        fi
    done
    return 0
}

LOG_WARNING_ALLOWLIST=(
    'no usable system locales|基础镜像未生成 locale，仅影响 psql/i18n 输出格式'
    'enabling "trust" authentication|容器内网 pg_hba trust 认证（5432 未对外暴露）'
    'DOCKER_INSECURE_NO_IPTABLES_RAW|宿主 Docker Desktop 环境变量，非本项目设置'
    'forcibly turning on oci-mediatype|buildkit 对缺少 mediatype 的镜像提示'
    '_sqlx_migrations|sqlx-cli 迁移表探测提示（本项目使用 schema_migrations）'
    'Missing indexes|启动期索引建议（非必需索引），已由 schema 健康检查覆盖'
    'update-alternatives|基础镜像包安装信息'
    'rehash: warning: skipping ca-certificates.crt|基础镜像 ca-certificates 提示'
    'Prometheus /metrics 允许匿名抓取|SEC-04 的显式设计：部署栈 Prometheus 走容器内网直连 synapse-app:9090 抓取，故 homeserver.yaml 声明 public=true；docker-compose.yml 已将 9090 仅绑定 127.0.0.1，nginx 也未代理该端口，公网不可达'
    'Rate limiting is DISABLED|测试/联调阶段显式关闭 rate_limit.enabled（审计 §6.5）；恢复 true 后该告警自动消失'
    'Login lockout is DISABLED|测试/联调阶段显式关闭 security.login_lockout_enabled（审计 §6.5）；恢复 true 后该告警自动消失'
    'configuration keys are overridden by environment variables|docker-compose.yml 显式用 SYNAPSE__ 传递 YAML 不能写的 bool/int/路径与密钥覆盖（配置三原则：覆盖必须启动可观测）；覆盖键清单见该 WARN 的 keys 字段'
    'registration switch is overridden by an environment variable|docker-compose.yml 用 SYNAPSE__ 覆盖 enable_registration / enable_registration_without_verification（bool 无法 YAML 插值，配置三原则）；effective 字段即生效值'
)

# 日志告警分析：区分 ERROR（一律阻断）、已知 WARNING（附原因，仅提示）、
# 未知 WARNING（默认阻断，可 --no-strict-warnings 降级为提示）。
verify_logs_clean() {
    DEPLOYMENT_PHASE="verify-logs"
    log_info "分析容器日志中的 ERROR / WARNING..."

    # 先证明过滤器是活的，再据此下任何结论（见 verify_log_filters_are_live 的注释）。
    verify_log_filters_are_live || return 1

    local log_dump
    # `--since` 从**本次部署开始**算起，覆盖启动 + 健康检查 + 冒烟流量产生的全部
    # 运行期日志；`--tail=400` 只看最后 400 行，会把启动后几十秒才出现的 ERROR
    # 漏掉（2026-10-31 实测：脚本报"无 ERROR"，55 秒后容器打出 500）。
    log_dump="$(compose logs --no-color --since "$DEPLOY_START_EPOCH" 2>&1 || true)"

    local errors
    errors="$(echo "$log_dump" | grep -Ei "$LOG_LEVEL_RE_ERROR" |
        grep -v 'no usable system locales' |
        grep -v 'enabling "trust" authentication' |
        grep -v 'Missing indexes' |
        grep -v 'DOCKER_INSECURE_NO_IPTABLES_RAW' |
        grep -v 'forcibly turning on oci-mediatype' |
        grep -v '_sqlx_migrations' ||
        true)"

    local warn_lines
    warn_lines="$(echo "$log_dump" | grep -Ei "$LOG_LEVEL_RE_WARN" || true)"

    local allowed_summary="" unknown_warnings=""
    local allowed_count=0 unknown_count=0
    local line entry matched
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        matched=""
        for entry in "${LOG_WARNING_ALLOWLIST[@]}"; do
            if [[ "$line" == *"${entry%%|*}"* ]]; then
                matched="${entry#*|}"
                break
            fi
        done
        if [ -n "$matched" ]; then
            allowed_count=$((allowed_count + 1))
            allowed_summary+="    [已知] ${matched}"$'\n'
        else
            unknown_count=$((unknown_count + 1))
            unknown_warnings+="    ${line}"$'\n'
        fi
    done <<<"$warn_lines"

    if [ -n "$errors" ]; then
        log_error "检测到 ERROR 日志（部署门禁不通过）:"
        echo "$errors"
        return 1
    fi

    log_info "告警统计: 已知=${allowed_count}, 未知=${unknown_count}"

    if [ "$allowed_count" -gt 0 ]; then
        log_info "已知告警（匹配白名单，已确认无需处理）:"
        printf '%s' "$allowed_summary" | sort -u
    fi

    if [ "$unknown_count" -gt 0 ]; then
        log_warning "检测到未知 WARNING（需要修复）:"
        printf '%s' "$unknown_warnings" | sort -u
        if [ "$STRICT_WARNINGS" = "true" ]; then
            log_error "STRICT_WARNINGS=true: 未知告警视为部署失败；修复后重试，或临时使用 --no-strict-warnings"
            return 1
        fi
        log_warning "STRICT_WARNINGS=false: 未知告警不阻断部署"
    else
        log_success "未发现 ERROR，且无未知 WARNING"
    fi
}

show_status() {
    echo ""
    log_info "服务状态:"
    compose ps
    echo ""
}

rollback_deployment() {
    DEPLOYMENT_PHASE="rollback"
    ROLLBACK_IN_PROGRESS=true
    log_warning "=========================================================="
    log_warning "开始回滚（失败步骤: ${CURRENT_STEP:-unknown}）"
    log_warning "=========================================================="

    # 1) 恢复旧镜像标签（构建失败/新镜像不可用时，先让旧镜像恢复可用）
    if [ -n "$ROLLBACK_IMAGE_TAG" ] && docker image inspect "$ROLLBACK_IMAGE_TAG" >/dev/null 2>&1; then
        if docker tag "$ROLLBACK_IMAGE_TAG" "$(local_image_ref)"; then
            log_success "已恢复旧镜像: $ROLLBACK_IMAGE_TAG -> $(local_image_ref)"
        else
            log_error "恢复旧镜像失败: $ROLLBACK_IMAGE_TAG"
        fi
        # compose 读的是 `${SYNAPSE_IMAGE:-synapse-rust:local}`；若构建在
        # `export SYNAPSE_IMAGE` 之前失败，该变量尚未设置，只 retag 版本化标签
        # 不足以让 compose 找到旧镜像（2026-12-03 实测：回滚后 app/nginx 未启动）。
        # 这里显式导出并补一个默认别名兜底。
        export SYNAPSE_IMAGE="$ROLLBACK_IMAGE_TAG"
        docker tag "$ROLLBACK_IMAGE_TAG" synapse-rust:local >/dev/null 2>&1 || true
    else
        log_warning "无可用回滚镜像标签，跳过镜像回滚"
    fi

    # 2) 数据回滚（部署前 pg_dump 备份）——**默认不做**
    #
    # 为什么默认不做：回滚由 trap ERR 触发，触发原因里绝大多数与数据库无关
    # （nginx 健康检查超时、HTTPS 接口验证失败、日志告警门禁）。这些情况下把库退回
    # 部署前快照，会把整个部署窗口（含镜像构建那段时间）写入的消息/事件一起丢掉，
    # 等于把"一次失败"放大成"丢数据"。数据库回滚只在迁移不可逆时才有必要，
    # 因此改成显式开关 --restore-db-on-rollback。
    if [ "$RESTORE_DB_ON_ROLLBACK" != "true" ]; then
        log_warning "按默认策略**跳过**数据库回滚（只回滚镜像）"
        log_warning "  部署前备份仍保留在: ${ROLLBACK_BACKUP:-<无>}"
        log_warning "  若本次失败确由不可逆迁移（rename/drop）引起，请改用 --restore-db-on-rollback 重跑"
    elif [ -n "$ROLLBACK_BACKUP" ] && [ -f "$ROLLBACK_BACKUP" ]; then
        log_warning "已指定 --restore-db-on-rollback，开始还原数据库: $ROLLBACK_BACKUP"
        # 必须先停 synapse：否则旧进程会在恢复过程中持续写入，恢复完的数据立刻被污染
        compose stop synapse >/dev/null 2>&1 || true
        chmod +x scripts/restore.sh
        if RESTORE_FORCE=true ./scripts/restore.sh "$ROLLBACK_BACKUP"; then
            log_success "已从备份恢复数据库: $ROLLBACK_BACKUP"
            # 恢复后必须复核结构版本：备份可能来自迁移前（旧 schema），
            # 而随后启动的是旧镜像 —— 两者必须对齐，否则应用会带着错配的 schema 起服务。
            if ! verify_db_version_consistency; then
                log_error "恢复后数据库版本一致性校验失败，请勿直接放行该环境"
            fi
        else
            log_error "数据库恢复失败，请手动处理备份: $ROLLBACK_BACKUP"
        fi
    else
        log_warning "无可用数据库备份，跳过数据回滚"
    fi

    # 3) 用旧镜像尝试恢复服务
    if [ -n "$ROLLBACK_IMAGE_TAG" ] && docker image inspect "$ROLLBACK_IMAGE_TAG" >/dev/null 2>&1; then
        log_info "尝试以旧镜像恢复服务..."
        if compose up -d postgres redis >/dev/null 2>&1 && compose up -d synapse nginx >/dev/null 2>&1; then
            log_success "旧版本服务已重新启动"
        else
            log_warning "旧版本服务未完全启动，请检查: docker compose ps / docker compose logs"
        fi
    fi

    # 4) 监控栈在部署开始时已被停止（见 stop_monitoring）；核心栈恢复后一并拉起。
    # 非致命：start_monitoring 自身失败只告警。
    start_monitoring

    log_warning "回滚流程结束；若服务仍异常，请查看 ${LOG_FILE} 与 'docker compose ps'"
}

show_access_info() {
    local https_port="${HTTPS_PORT:-443}"
    local https_base="https://${SERVER_NAME:-matrix.top}"
    [ "$https_port" != "443" ] && https_base="$https_base:$https_port"

    echo ""
    echo "=========================================="
    echo "  部署完成"
    echo "=========================================="
    echo "服务器名称: ${SERVER_NAME}"
    echo "公开 URL: ${PUBLIC_BASEURL}"
    echo "HTTPS 客户端:   ${https_base}"
    echo "HTTPS 联邦:     ${https_base}:${FEDERATION_PORT:-8448}"
    echo "HTTPS 健康检查: ${https_base}/health"
    echo "HTTP 健康检查:  http://localhost:${HTTP_PORT:-80}/health"
    echo "应用健康检查:   http://localhost:${SYNAPSE_PORT:-8008}/health"
    echo "TURN 服务:      ${TURN_HOST:-127.0.0.1}:${TURN_PORT:-3478} (coturn)"
    echo "部署日志:       ${LOG_FILE}"
    echo "扩展功能:       ${ENABLED_EXTENSIONS}"
    # 实际运行的镜像标签：与 compose 读取的 ${SYNAPSE_IMAGE} 同源，便于事后核对。
    echo "镜像:           ${SYNAPSE_IMAGE:-$(local_image_ref)}"
    if [ "$USE_REMOTE_IMAGE" = "true" ]; then
        echo "镜像构建:       使用远程镜像（未在本地构建）"
    elif [ "$SKIP_BUILD" = "true" ]; then
        echo "镜像构建:       复用已有镜像（--skip-build，未构建）"
    elif [ "$REUSE_BUILD_CACHE" = "true" ]; then
        echo "镜像构建:       复用层缓存（源码/依赖未变时不会重新编译）"
    else
        echo "镜像构建:       全量重建（--no-cache）"
    fi
    if [ -n "$BUILD_MIRROR_URL" ]; then
        echo "apt 镜像:       ${BUILD_MIRROR_URL}"
    fi
    if [ -n "$BUILD_CARGO_REGISTRY" ]; then
        echo "cargo 源:       ${BUILD_CARGO_REGISTRY}"
    fi
    echo ""
}

main() {
    parse_args "$@"
    setup_logging
    show_banner

    # --- 前置准备（只读/本地操作，失败即停止，不会破坏现有部署） ---
    run_step "环境依赖检查" check_dependencies
    if [ "$INSTALL_DEPS" = "true" ]; then
        run_step "安装缺失依赖" install_missing_deps
    fi
    if [ "$PROVISION_SECRETS_ONLY" = "true" ]; then
        log_warning "显式预置模式（--provision-secrets）：仅初始化/校验缺失的固定密钥与证书，不启动或重建服务。"
        run_step "配置文件检查" check_env_file
        run_step "功能选择" select_features
        run_step "功能摘要" show_feature_summary
        run_step "目录准备" create_directories
        run_step "LAN_IP 漂移校验" verify_lan_ip_consistency
        run_step "SSL 证书准备" ensure_ssl_certs
        run_step "mTLS 客户端证书准备" ensure_mtls_client_certs
        run_step "应用数据密钥准备" ensure_app_data_keys
        run_step "运行 Secret 文件预置" sync_runtime_secret_files
        run_step "运行 Secret 文件校验" verify_runtime_secret_files
        run_step "Prometheus 抓取凭证准备" ensure_prometheus_tokens
        log_success "固定密钥/证书预置完成；后续常规部署只校验与挂载，不再自动生成新值。"
        exit 0
    fi
    run_step "配置文件检查" check_env_file
    run_step "功能选择" select_features
    run_step "功能摘要" show_feature_summary
    run_step "目录准备" create_directories
    run_step "LAN_IP 漂移校验" verify_lan_ip_consistency
    run_step "SSL 证书准备" ensure_ssl_certs
    run_step "mTLS 客户端证书准备" ensure_mtls_client_certs
    run_step "应用数据密钥准备" ensure_app_data_keys
    run_step "运行 Secret 文件校验" verify_runtime_secret_files
    run_step "Prometheus 抓取凭证准备" ensure_prometheus_tokens
    run_step "hosts 检查" ensure_hosts_entry
    run_step "本地 TURN 检查" check_local_turn

    # --- 备份与清理（此时旧服务仍在运行，可安全备份与回滚） ---
    run_step "部署前备份" backup_current_state
    run_step "缓存清理" clear_project_caches
    run_step "项目编译" rebuild_project

    # --- 安全下线旧部署 ---
    run_step "优雅停止后端容器" stop_services_gracefully
    # 监控栈必须在核心栈拆除前停止：prometheus/postgres-exporter 仍挂着业务网络，
    # 不停则 `compose down` 收不回 `synapse_network`（§2.7）。
    run_step "停止监控栈" stop_monitoring
    run_step "移除旧部署资源" remove_existing_deployment
    run_step "清理旧项目镜像" remove_old_project_images

    # --- 构建与启动 ---
    run_step "构建/拉取镜像" build_images
    run_step "启动服务与迁移" start_services

    # --- 一致性校验与验证 ---
    run_step "数据库连接验证" verify_database
    run_step "数据库版本一致性校验" verify_db_version_consistency
    run_step "存量房间 state group 回填" backfill_room_state_groups
    run_step "健康检查验证" verify_health_endpoints
    run_step "HTTPS 接口验证" verify_https_endpoints
    run_step "日志告警分析" verify_logs_clean
    # 监控栈放在最后：它抓取的核心服务此时已就绪，且失败不影响核心服务。
    run_step "启动监控栈" start_monitoring

    show_status
    show_access_info
    log_success "重建、优化部署与验证全部完成（共 ${#COMPLETED_STEPS[@]} 个步骤）"
}

main "$@"
