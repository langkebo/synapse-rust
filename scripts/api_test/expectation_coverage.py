#!/usr/bin/env python3
"""公开路由 × 期望覆盖门禁 —— 「必须有期望」的唯一实现。

问题 13 的口径：契约（路由台账）与期望（expectations.yaml）以前是两个来源，
`response_schemas.json` 又是第三个；现在三者收敛成两个文件、一条判定：

    `scripts/contract/route_auth_public.txt` 里 kind=public 的每条路由，
    都必须在 `scripts/api_test/expectations.yaml` 里有一份**可判定的期望**。

为什么 public 必须逐条绑定期望
------------------------------
`public` 是 API 测试里唯一**无法自动学习**的判断：匿名请求 2xx 会被自动当成
「公开端点 ⇒ PASS」。于是「某条路由悄悄掉了鉴权中间件」这条最严重的回归，
在旧口径下反而更绿（鉴权越少、通过率越高）。所以：

  * 台账负责声明「这条路由本该公开」；
  * 期望负责声明「它公开时应该返回什么」。

两份东西缺任何一边都红。只写 `force_public` / `force_auth` **不算**期望 —— 它们
只是豁免标记，不描述任何可被违反的行为。

「可判定的期望」的最低要求
--------------------------
  * `schemas:` 段：含 status / type / fields / non_empty / expect_body_text 之一
  * `overrides:` 段：含 expect_status / expect_body_text / expect_json_field / skip
    （`skip` 必须带非空原因，原因会写进报告）

用法
----
    python3 scripts/api_test/expectation_coverage.py          # 门禁：缺一条即退出 1
    python3 scripts/api_test/expectation_coverage.py --list   # 打印每条 public 路由的期望类型

`run_api_tests.py` 在发请求前调用同一个函数（[`missing_expectations`]），所以
「直接跑 API 测试」和「跑 preflight」看到的是同一条判据，不存在第二份实现。
"""

from __future__ import annotations

import sys
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
PROJECT_ROOT = SCRIPT_DIR.parent.parent
LEDGER = PROJECT_ROOT / "scripts" / "contract" / "route_auth_public.txt"
EXPECTATIONS = SCRIPT_DIR / "expectations.yaml"

# `schemas:` 里能构成判定的键（形状 / 状态码 / 文本断言）
SHAPE_KEYS = ("status", "type", "fields", "non_empty", "expect_body_text")
# `overrides:` 里能构成判定的键（force_public / force_auth 故意不在其中）
OVERRIDE_KEYS = ("expect_status", "expect_body_text", "expect_json_field", "skip")


def load_public_routes(path: Path = LEDGER) -> list[str]:
    """台账里 kind=public 的 `METHOD PATH` 列表（保持文件顺序）。

    台账格式由 `route_auth_public.txt` 头部固定：`METHOD PATH<TAB>kind<TAB>reason`，
    恰好两个 tab。格式错误不在这里重复报（`check_route_auth.py` 是那条判据的
    唯一实现），这里只做「拿不到就当作没有」的宽容解析。
    """
    routes: list[str] = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        parts = raw.split("\t")
        if len(parts) != 3:
            continue
        address, kind, _reason = (p.strip() for p in parts)
        tokens = address.split()
        if len(tokens) != 2 or kind != "public":
            continue
        routes.append(f"{tokens[0].upper()} {tokens[1]}")
    return routes


def declared_expectation(
    schemas: dict, overrides: dict, key: str
) -> str | None:
    """`key` 在 expectations.yaml 里属于哪种「可判定期望」，没有则 None。"""
    rule = schemas.get(key) or {}
    if isinstance(rule, dict) and any(k in rule for k in SHAPE_KEYS):
        return "schema"
    override = overrides.get(key) or {}
    if isinstance(override, dict):
        if isinstance(override.get("skip"), str) and override["skip"].strip():
            return "skip"
        if any(k in override for k in OVERRIDE_KEYS):
            return "override"
    return None


def missing_expectations(
    schemas: dict,
    overrides: dict,
    routes: list[str] | None = None,
) -> list[str]:
    """返回缺少期望的 `METHOD PATH` 列表（空列表 == 绿）。

    纯函数：台账与 YAML 都从参数进来，便于自测与单测。
    """
    if routes is None:
        routes = load_public_routes()
    return [
        key for key in routes if declared_expectation(schemas, overrides, key) is None
    ]


def main(argv: list[str]) -> int:
    import yaml

    expectations = yaml.safe_load(EXPECTATIONS.read_text(encoding="utf-8")) or {}
    schemas = expectations.get("schemas") or {}
    overrides = expectations.get("overrides") or {}
    routes = load_public_routes()
    missing = missing_expectations(schemas, overrides, routes)

    if "--list" in argv[1:]:
        for key in routes:
            kind = declared_expectation(schemas, overrides, key) or "MISSING"
            print(f"{kind:9s} {key}")

    stats = {"schema": 0, "override": 0, "skip": 0}
    for key in routes:
        kind = declared_expectation(schemas, overrides, key)
        if kind:
            stats[kind] += 1

    print(
        f"[expectations] public 路由 {len(routes)} 条："
        f"形状断言 {stats['schema']}、状态/字段断言 {stats['override']}、显式跳过 {stats['skip']}"
    )
    if not missing:
        print("[expectations] OK: 每条 public 路由都有可判定的期望")
        return 0

    print(
        f"[expectations] FAIL: {len(missing)} 条 public 路由在 expectations.yaml 里没有期望"
        "（匿名 2xx 会被自动判 PASS，缺期望等于给鉴权回归开绿灯）",
        file=sys.stderr,
    )
    for key in missing:
        print(f"  - {key}", file=sys.stderr)
    print(
        "  修法：在 `schemas:` 写成功响应形状（type/fields/non_empty），"
        "或在 `overrides:` 写 `expect_status: [...]`；"
        "确实不该测的写 `skip: \"原因\"`。",
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
