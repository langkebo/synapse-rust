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
    *)
        echo "用法：bash scripts/ci/check_clippy.sh {all [额外 cargo 参数...]|production}" >&2
        exit 2
        ;;
esac
