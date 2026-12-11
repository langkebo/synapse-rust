#!/usr/bin/env bash
# clippy 命令的**唯一真相源**（RD-8）。
#
# 这些命令原先在 `ci.yml`、`.githooks/pre-push`、`scripts/quality/preflight.sh`
# 三处各抄一份，靠注释提醒"改一处必须改另一处"——实测这种约定会漂移。现在只在本
# 文件定义，三条车道统一调用：
#
#   bash scripts/ci/check_clippy.sh all                # 默认特性档（不传 --all-features）
#   bash scripts/ci/check_clippy.sh all --all-features # 全特性档（pre-push 用这个）
#   bash scripts/ci/check_clippy.sh production         # 生产代码禁 unreachable!（CODE-01）
#   bash scripts/ci/check_clippy.sh changed            # 只对暂存改动涉及的 crate（pre-commit 快速档）
#
# `all` 之后的参数原样透传给 cargo（CI 矩阵的 `--all-features` 就走这里）。
# 退出码 = cargo clippy 的退出码。
set -uo pipefail
cd "$(git rev-parse --show-toplevel)"
export SQLX_OFFLINE="${SQLX_OFFLINE:-true}"

mode="${1:-}"
[ $# -gt 0 ] && shift

case "$mode" in
    all)
        # `--workspace` + `--all-targets` 二者缺一都会漏掉 member crate 或测试代码。
        exec cargo clippy --workspace --all-targets --features test-utils "$@" --locked -- -D warnings
        ;;
    production)
        # CODE-01：作用域刻意是 `--lib --bins`（会进产物的代码）。测试里用
        # `unreachable!()` 表达"不可能发生的分支"是正当写法，`--all-targets`
        # 会把它们一并算进来，逼人往测试文件堆 `#[expect]`。
        exec cargo clippy --workspace --lib --bins --all-features --locked -- -D warnings -D clippy::unreachable
        ;;
    changed)
        # 快速档（pre-commit 默认）：只对**暂存改动涉及的 crate** 编译 + lint。
        #
        # 特性档刻意用 `test-utils`（与 `all` 同档），**不用** `--all-features`：
        # 对 `-p` 子集开 all-features 会造出 workspace 全量构建里不存在的特性组合，
        # 把只在那些组合下才成立的死代码报出来（实测：`-p synapse-e2ee -p synapse-web
        # --all-features` 报 `SamlIdpManager.storage` never read，而 `--workspace
        # --all-features` 与 `--features test-utils` 都是绿的）。那属于假阳性，
        # 全特性构造仍是 pre-push / CI 的职责。
        #
        # 取**暂存区**而不是工作区：pre-commit 时工作区与索引一致，裸 `git diff` 恒空，
        # 车道会永远"无改动"而静默跳过（这正是它必须显式 `--staged` 的原因）。
        crates="$(python3 scripts/ci/affected_crates.py --staged --format space)" || exit $?
        if [ -z "$crates" ]; then
            echo "clippy(changed): 暂存区没有 Rust 改动，跳过"
            exit 0
        fi
        # `test-utils` 是各 crate 自选的特性，并非每个成员都有（如 synapse-cache
        # 就没有声明）。对没有该特性的 crate 传 `--features test-utils` 会让 cargo
        # 直接报「不存在该特性」而整条车道失败，所以逐个 crate 选择特性档。
        echo "clippy(changed): 受影响 crate = $crates"
        for crate in $crates; do
            if grep -qE '^test-utils[[:space:]]*=' "$crate/Cargo.toml"; then
                cargo clippy -p "$crate" --all-targets --features test-utils --locked -- -D warnings || exit $?
            else
                cargo clippy -p "$crate" --all-targets --locked -- -D warnings || exit $?
            fi
        done
        exit 0
        ;;
    *)
        echo "用法：bash scripts/ci/check_clippy.sh {all [额外 cargo 参数...]|production|changed}" >&2
        exit 2
        ;;
esac
