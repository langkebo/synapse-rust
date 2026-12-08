#!/usr/bin/env python3
"""棘轮：依赖图中的「版本分裂组」只许减少，不许增加（BE-21）。

## 为什么需要这道门禁

`docs/synapse-rust/DEPENDENCY_UPGRADE_TRACKER.md` 记录的 31 组版本分裂全部受上游
约束（`sqlx 0.8` / `rsa 0.9` / `vodozemac 0.11` / `opentelemetry_sdk` …），本地无法
靠 `[patch]` 消除。既然短期消不掉，就把它**冻结**成棘轮：

    current > baseline → FAIL（有人引入了新的版本分裂）
    current < baseline → FAIL（好事，但必须收紧 baseline，防止棘轮悄悄变松）

## 统计口径（与 tracker §0 逐字一致）

1. `cargo tree -d --workspace --locked --target x86_64-unknown-linux-gnu` 输出里，
   **列 0 的行**（形如 `name vX.Y.Z`）是每个重复根；
2. 相邻的列 0 行按 crate 名聚合：同一名字的连续若干行算**一个** crate 名；
3. 该名字下**不同版本数 ≥ 2** ⇒ 一个「版本分裂组」，贡献 `版本数 - 1`；
4. `--workspace` 不可省：不加时实测是 80 个 crate 名 / 31 组 —— 另一个口径，
   与本基线不可比（2026-10-24 第一遍就是漏了该 flag，得出了错误结论）。
5. `--target` 不可省（2026-12-08 补）：不指定时 `cargo tree` 按**宿主**解析平台依赖，
   同一份 `Cargo.lock` 在 macOS 上是 25 组、在 Linux 上是 24 组（多出的一条是
   `core-foundation` 之类仅 macOS 生效的分裂）⇒ 棘轮随开发机漂移，CI（ubuntu）与
   本地结论互相打架。发布物是 Linux 二进制，因此固定按部署目标统计。

## 用法

    python3 scripts/ci/check_duplicate_deps_ratchet.py            # CI 检查模式
    python3 scripts/ci/check_duplicate_deps_ratchet.py --update   # 重算并写入 baseline
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from collections import OrderedDict
from pathlib import Path

# 与 `cargo tree -d` 的列 0 根行一致（`name vX.Y.Z`，可能带 `(*)` 之类的尾注，这里不依赖它）。
ROOT_LINE_RE = re.compile(r"^([A-Za-z0-9_.+-]+) v([0-9][^\s]*)")

BASELINE_FILE = Path(__file__).resolve().parent / "duplicate_deps_baseline"


def collect_groups() -> tuple[dict[str, set[str]], int]:
    """返回 (crate 名 → 版本集合, 列 0 根行数)。"""
    proc = subprocess.run(
        [
            "cargo",
            "tree",
            "-d",
            "--workspace",
            "--locked",
            # 固定为部署目标，避免宿主平台（macOS 多一条 core-foundation）改变口径。
            "--target",
            "x86_64-unknown-linux-gnu",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        sys.stderr.write("::error::`cargo tree -d --workspace --locked` 执行失败\n")
        sys.stderr.write(proc.stderr)
        raise SystemExit(1)

    groups: "OrderedDict[str, set[str]]" = OrderedDict()
    roots = 0
    for line in proc.stdout.splitlines():
        m = ROOT_LINE_RE.match(line)
        if not m:
            continue
        roots += 1
        groups.setdefault(m.group(1), set()).add(m.group(2))
    return dict(groups), roots


def split_groups(groups: dict[str, set[str]]) -> dict[str, set[str]]:
    """只保留版本数 ≥ 2 的 crate 名。"""
    return {name: versions for name, versions in groups.items() if len(versions) >= 2}


def count_split_groups(groups: dict[str, set[str]]) -> int:
    """版本分裂组数 = Σ(版本数 − 1)，与 tracker 口径一致。"""
    return sum(len(versions) - 1 for versions in groups.values())


def read_baseline() -> int:
    if not BASELINE_FILE.exists():
        sys.stderr.write(f"::error::缺少 baseline 文件: {BASELINE_FILE}\n")
        sys.stderr.write(
            "  Run: python3 scripts/ci/check_duplicate_deps_ratchet.py --update\n"
        )
        raise SystemExit(1)

    raw = BASELINE_FILE.read_text(encoding="utf-8").strip()
    if not re.fullmatch(r"[0-9]+", raw):
        sys.stderr.write(
            f"::error::baseline 必须是单个整数: {BASELINE_FILE} ('{raw}')\n"
        )
        raise SystemExit(1)
    return int(raw)


def describe(groups: dict[str, set[str]]) -> str:
    lines = []
    for name in sorted(groups):
        versions = " / ".join(sorted(groups[name]))
        lines.append(f"  {name}: {versions}")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--update",
        action="store_true",
        help="重算当前值并写入 baseline（仅在确认收敛后使用）",
    )
    args = parser.parse_args()

    all_groups, roots = collect_groups()
    multi = split_groups(all_groups)

    # 解析器自证：`cargo tree -d` 在有重复时至少有几百行；0 组意味着正则/输出格式
    # 变了（例如 cargo 改了树形输出），此时绝不能静默通过。
    if roots == 0 or not multi:
        sys.stderr.write(
            "::error::未从 `cargo tree -d --workspace --locked` 解析出任何版本分裂组 "
            "——解析器可能已失效（cargo 输出格式变更？）\n"
        )
        return 1

    current = count_split_groups(multi)

    if args.update:
        BASELINE_FILE.write_text(f"{current}\n", encoding="utf-8")
        print(f"duplicate dependency baseline updated: {current}")
        return 0

    baseline = read_baseline()

    if current > baseline:
        sys.stderr.write(f"::error::依赖版本分裂组增加了: {current} > {baseline}\n")
        sys.stderr.write(describe(multi) + "\n\n")
        sys.stderr.write(
            "  政策（BE-21 / DEPENDENCY_UPGRADE_TRACKER.md）：不允许新增版本分裂。\n"
            "  若确实无法避免（上游硬锁），先更新 tracker 登记根因与消除路径，\n"
            "  再执行 `--update` 收紧基线，不要直接把这道门禁删掉。\n"
        )
        return 1

    if current < baseline:
        sys.stderr.write(
            f"::error::依赖版本分裂组减少了: {current} < {baseline} —— 好事，请收紧 baseline:\n"
            "    python3 scripts/ci/check_duplicate_deps_ratchet.py --update\n"
        )
        return 1

    print(
        f"OK: 依赖版本分裂组与 baseline 一致（{current} 组；"
        f"{len(all_groups)} 个 crate 名 / {len(multi)} 个多版本名）。"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
