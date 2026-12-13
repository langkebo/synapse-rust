#!/usr/bin/env python3
"""棘轮：Rust 重复代码占比（jscpd `percentage`）只许下降，不许上升（规则 §18）。

## 为什么需要这道门禁

`docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md` 的重复代码治理把 jscpd 定为**季度手工
任务**，`percentage` 只写在报告里，没有任何东西会让它变红。季与季之间新增的克隆只能
靠人记得去比对 —— 而"记得"不是判据。本脚本把它变成棘轮：

    current > baseline → FAIL（有人新增了克隆）
    current < baseline → FAIL（改善未被锁定；跑 --update 收紧基线）
    current == baseline → OK

与 `check_duplicate_deps_ratchet.py` 同一个约定：基线只能被一次**显式的** `--update`
改动，不允许"顺手"变松。依赖图的版本分裂由那个脚本守，本脚本不重复实现它。

## 统计口径（与规则 §18.1 逐字一致）

- **快照**：把"这次要提交的树"解包到临时目录再扫（pre-commit 阶段取暂存区
  `git write-tree`，CI 干净 checkout 上 index == HEAD，两者同值）。
  直接扫工作区会让同一提交在不同人的机器上得到不同数字（工作区里常有别人未提交的
  在途重构；2026-12-04 的文档度量门禁就是被这件事顶红的）。**不取 `HEAD` 是为了
  不慢一拍**：pre-commit 时 `HEAD` 还是上一次提交，拿它判"这次提交是否新增克隆"
  永远判的是上一刀，一次"先引入克隆、又在同一提交里消除"的修复会被上一提交的
  数字顶红（2026-12-13 实测）。
- **参数**：`--format rust --min-tokens 50 --min-lines 5`，外加显式
  `--max-lines 100000 --max-size 10mb`。后两个不是"放松"：jscpd 的默认值
  （`--max-lines 1000 --max-size 100kb`）会**静默跳过**超限文件，导致口径不完整。
  2026-12 拆分 8 个超大文件时，这些文件从"被跳过"变为"被统计"，`percentage`
  从 4.66 跳到 4.98 —— 但用全量口径复测，拆分前 5.50%、拆分后 5.49%，**重复
  根本没变**。显式抬高上限让扫描覆盖 100% 的源码，口径才与文件切分无关、可比较。
- **范围**：workspace 的八个成员 crate + 根 `src`（§18.1 的 `<crates> src`）。
- **指标**：`jscpd-report.json` 的 `statistics.total.percentage`，量化到两位小数。
  两位小数在 54 万行量级上约 55 行，足够识别一次真实的复制粘贴批。

## 用法

    python3 scripts/ci/check_duplication_ratchet.py            # 校验
    python3 scripts/ci/check_duplication_ratchet.py --update   # 重算并写入基线
"""

from __future__ import annotations

import argparse
import io
import json
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from decimal import Decimal
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BASELINE = ROOT / "scripts" / "ci" / "duplication_baseline"

# §18.1 的扫描面：成员 crate + 根 src。
SCOPES = (
    "synapse-common",
    "synapse-cache",
    "synapse-storage",
    "synapse-e2ee",
    "synapse-federation",
    "synapse-services",
    "synapse-web",
    "synapse-test-utils",
    "src",
)

# 与规则 §18.2 的判定阈值一致；改这里等于改口径，必须同时改 §18 与基线。
MIN_TOKENS = "50"
MIN_LINES = "5"
# 显式抬高文件大小上限，避免 jscpd 默认（1000 行 / 100kb）静默跳过超限文件，
# 使口径覆盖 100% 源码、不随文件切分而变动（见上方"统计口径"注释）。
MAX_LINES = "100000"
MAX_SIZE = "10mb"

BASELINE_KEY = "RUST_PERCENTAGE"
BLAST_RADIUS = Decimal("0.01")


def jscpd_cmd() -> list[str]:
    """始终用与 CI 相同的版本（npx 固定 4.3.0）。

    不同 jscpd 版本对 `lines` 的统计口径不同（实测 4.0.8 把每个文件少算 1 行，
    4.3.0 反而多算），同一个 HEAD 会算出 4.73 / 4.71 两个值，棘轮失去可比性。
    因此优先 npx 固定版本；只有本机完全没有 npx 时才退回已安装的 jscpd，
    并在 stderr 提示版本可能不一致。
    """
    if shutil.which("npx"):
        return ["npx", "--yes", "jscpd@4.3.0"]
    found = shutil.which("jscpd")
    if found:
        print(
            "NOTE 未找到 npx，退回本机 jscpd；版本不同可能导致百分比偏移",
            file=sys.stderr,
        )
        return [found]
    raise SystemExit(
        "FAIL 找不到 jscpd：请安装 Node/npx（推荐）或 `npm i -g jscpd@4.3.0`"
    )


def candidate_snapshot(dest: Path) -> None:
    """把这次要提交的树解包到 `dest`（不读工作区；CI 上等价于 HEAD）。"""
    tree = subprocess.run(
        ["git", "-C", str(ROOT), "write-tree"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    proc = subprocess.run(
        ["git", "-C", str(ROOT), "archive", "--format=tar", tree],
        capture_output=True,
        check=True,
    )
    with tarfile.open(fileobj=io.BytesIO(proc.stdout)) as tar:
        tar.extractall(dest)


def measure() -> tuple[Decimal, int, int]:
    """返回 (重复占比百分数, 克隆对数, 重复行数)，全部来自本次要提交的树。"""
    with tempfile.TemporaryDirectory(prefix="dup-ratchet-") as tmp:
        snapshot = Path(tmp) / "snap"
        snapshot.mkdir()
        candidate_snapshot(snapshot)
        report = Path(tmp) / "report"
        # cwd 指到快照里：jscpd 会从 cwd 自动加载 `.jscpd.json`，不能让它读到仓库根。
        proc = subprocess.run(
            [
                *jscpd_cmd(),
                "--format",
                "rust",
                "--min-tokens",
                MIN_TOKENS,
                "--min-lines",
                MIN_LINES,
                "--max-lines",
                MAX_LINES,
                "--max-size",
                MAX_SIZE,
                "--silent",
                "--reporters",
                "json",
                "--output",
                str(report),
                *[
                    str(snapshot / scope)
                    for scope in SCOPES
                    if (snapshot / scope).is_dir()
                ],
            ],
            cwd=snapshot,
            capture_output=True,
            text=True,
        )
        if proc.returncode != 0:
            raise SystemExit(
                f"FAIL jscpd 运行失败（exit {proc.returncode}）：{proc.stderr[-800:]}"
            )
        payload = json.loads((report / "jscpd-report.json").read_text(encoding="utf-8"))
        total = payload["statistics"]["total"]
        return (
            Decimal(str(total["percentage"])).quantize(BLAST_RADIUS),
            int(total["clones"]),
            int(total["duplicatedLines"]),
        )


def read_baseline() -> Decimal | None:
    if not BASELINE.exists():
        return None
    for line in BASELINE.read_text(encoding="utf-8").splitlines():
        m = re.match(rf"{BASELINE_KEY}=(\d+(?:\.\d+)?)$", line.strip())
        if m:
            return Decimal(m.group(1)).quantize(BLAST_RADIUS)
    return None


def write_baseline(value: Decimal, clones: int, duplicated_lines: int) -> None:
    BASELINE.write_text(
        "# jscpd Rust 克隆占比（规则 §18）。只许下降：\n"
        "#   python3 scripts/ci/check_duplication_ratchet.py --update\n"
        "# 口径：暂存区快照（git write-tree；CI 干净 checkout 上 == HEAD）\n"
        "#       + --format rust --min-tokens 50 --min-lines 5，\n"
        "#       显式 --max-lines 100000 --max-size 10mb（扫描 100% 源码，不跳过大文件），\n"
        "#       扫描八个成员 crate + 根 src；值是 statistics.total.percentage。\n"
        f"{BASELINE_KEY}={value}\n"
        f"# 复核上下文（不参与判据）：clones={clones} duplicated_lines={duplicated_lines}\n",
        encoding="utf-8",
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="jscpd 重复率棘轮（只降不升）")
    parser.add_argument("--update", action="store_true", help="重算并写入基线")
    args = parser.parse_args()

    current, clones, duplicated_lines = measure()
    if args.update:
        write_baseline(current, clones, duplicated_lines)
        print(
            f"OK  基线已写入：{BASELINE_KEY}={current}（clones={clones}，{duplicated_lines} 行）"
        )
        return 0

    baseline = read_baseline()
    if baseline is None:
        print(
            f"FAIL 缺少基线 {BASELINE.relative_to(ROOT)}：先跑 --update 并随代码一起提交"
        )
        return 1
    if current > baseline:
        print(
            f"FAIL 重复率上升：{current} > 基线 {baseline}（clones={clones}，{duplicated_lines} 行）"
        )
        print("     要么消除新增克隆，要么在评审中说明为何必须保留（然后 --update）。")
        return 1
    if current < baseline:
        print(
            f"FAIL 重复率下降：{current} < 基线 {baseline}（改善须锁定，不许基线悄悄变松）"
        )
        print(
            "     跑 `python3 scripts/ci/check_duplication_ratchet.py --update` 收紧基线。"
        )
        return 1
    print(
        f"OK  重复率 {current}（基线 {baseline}；clones={clones}，{duplicated_lines} 行）"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
