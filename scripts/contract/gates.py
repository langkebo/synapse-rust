#!/usr/bin/env python3
"""契约面 9 个门禁的单一入口（P4-6）。

## 为什么合并入口

`scripts/contract/` 下的检查读的是同一份真源（路由源码 → 抽取器 → `ROUTE_HANDLERS.json`
→ ledger fixture），但调用者过去必须自己记住九个脚本名，于是"谁在跑、跑没跑"没有单一
答案：`preflight.sh` 只跑两个，CI 的三条车道各跑几个，剩下的只能靠人记。本文件把它们
收成**一个入口 + 子命令**，并把"代价"显式分档：

    fast  8 个只读静态检查（合计约 5 s）
    slow  `check_route_contract.sh` 的重生成链（约 30 s；内含 fast 的全部判据）
    full  fast 之后再跑 slow

分层不是放宽判据：slow 档的每条都由 CI 车道兜底（`route-contract.yml`、
`e2ee-interop.yml`、`drift-detection.yml`），pre-commit 只跑 fast 档，
把反馈压进 30 s 内。

## 旧清单 → 新入口（逐条对账）

    scripts/contract/check_route_auth.py                    -> gates.py fast auth
    scripts/contract/check_route_surface_reconciliation.py  -> gates.py fast surface
    scripts/contract/check_v1_deprecation.py                -> gates.py fast v1
    scripts/contract/check_query_unknown_decisions.py       -> gates.py fast query-unknown
    scripts/contract/check_unsupported_endpoints.py         -> gates.py fast unsupported
    scripts/contract/check_capability_ledger.py             -> gates.py fast capability
    scripts/contract/check_suspicious_empty_response.py     -> gates.py fast suspicious-empty
    scripts/contract/check_sdk_route_coverage.py            -> gates.py fast sdk
    scripts/contract/check_route_contract.sh                -> gates.py slow contract

脚本本体仍是唯一实现，本文件不复制任何判据，只负责调度：删掉下面的清单条目
就会让对应脚本失去可达性，`check_gate_reachability.py` 立刻报 DEAD。

## 用法

    python3 scripts/contract/gates.py fast        # preflight 快档
    python3 scripts/contract/gates.py slow        # 重生成链（CI / 手工）
    python3 scripts/contract/gates.py full        # fast + slow
    python3 scripts/contract/gates.py --list      # 打印清单（名字 / 档位 / 脚本）

退出码：0 = 选中的门禁全部通过；1 = 任一失败（失败项在末尾汇总）。
"""

from __future__ import annotations

import argparse
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


@dataclass(frozen=True)
class Gate:
    name: str
    script: str
    tier: str
    why: str


GATES: tuple[Gate, ...] = (
    Gate(
        "auth",
        "scripts/contract/check_route_auth.py",
        "fast",
        "SEC-15：每条路由要么有提取器，要么在白名单里带理由",
    ),
    Gate(
        "surface",
        "scripts/contract/check_route_surface_reconciliation.py",
        "fast",
        "BE-1：route-table / ledger fixture / ROUTE_CONTRACT 三口径对账",
    ),
    Gate(
        "v1",
        "scripts/contract/check_v1_deprecation.py",
        "fast",
        "A3：client/v1 退役面棘轮（只减不增）",
    ),
    Gate(
        "query-unknown",
        "scripts/contract/check_query_unknown_decisions.py",
        "fast",
        "query_unknown 裁决表与 sidecar 双向一致",
    ),
    Gate(
        "unsupported",
        "scripts/contract/check_unsupported_endpoints.py",
        "fast",
        "RD-15…RD-19：by-design 不支持端点与 handler 双向对账",
    ),
    Gate(
        "capability",
        "scripts/contract/check_capability_ledger.py",
        "fast",
        "MAINT-04 / FUNC-05：能力台账每行都可机器核验",
    ),
    Gate(
        "suspicious-empty",
        "scripts/contract/check_suspicious_empty_response.py",
        "fast",
        "F-4.1：常量化的空响应体清单",
    ),
    Gate(
        "sdk",
        "scripts/contract/check_sdk_route_coverage.py",
        "fast",
        "B2-4b：SDK 调用的端点 ⊆ 后端已登记",
    ),
    Gate(
        "contract",
        "scripts/contract/check_route_contract.sh",
        "slow",
        "重生成链：抽取器 guard → ROUTE_CONTRACT / sidecar / 各口径 drift gate",
    ),
)


def command_for(script: str) -> list[str]:
    path = str(ROOT / script)
    if script.endswith(".py"):
        return [sys.executable, path]
    return ["bash", path]


def run_gate(gate: Gate) -> bool:
    started = time.monotonic()
    proc = subprocess.run(
        command_for(gate.script), cwd=ROOT, capture_output=True, text=True, check=False
    )
    elapsed = time.monotonic() - started
    tail = (proc.stdout.strip().splitlines() or [""])[-1]
    if proc.returncode == 0:
        print(f"OK   {gate.name:<18} {elapsed:6.2f}s  {tail}")
        return True
    print(f"FAIL {gate.name:<18} {elapsed:6.2f}s  {tail}")
    print(proc.stdout.rstrip())
    if proc.stderr.strip():
        print(proc.stderr.rstrip())
    return False


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="契约面门禁单一入口（P4-6）")
    parser.add_argument(
        "tier", nargs="?", default="fast", choices=["fast", "slow", "full"]
    )
    parser.add_argument("--list", action="store_true", help="打印门禁清单后退出")
    args = parser.parse_args(argv)

    if args.list:
        for gate in GATES:
            print(f"{gate.tier:<5} {gate.name:<18} {gate.script:<55} {gate.why}")
        return 0

    if args.tier == "fast":
        selected = [gate for gate in GATES if gate.tier == "fast"]
    elif args.tier == "slow":
        selected = [gate for gate in GATES if gate.tier == "slow"]
    else:
        selected = list(GATES)

    failed = [gate.name for gate in selected if not run_gate(gate)]
    if failed:
        print(f"❌ 契约面门禁失败：{', '.join(failed)}")
        return 1
    print(f"✅ 契约面门禁通过：{len(selected)} 个（tier={args.tier}）")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
