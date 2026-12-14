#!/usr/bin/env python3
"""
Week 2 Task 5 — Probe 活服务器 → 补 response schema 进 OpenAPI

原理:
  1. 从 docs/openapi/client.yaml 读所有 GET 端点(只 GET,因为 GET 安全,无副作用)
  2. 对每个端点发请求(可带 token)
  3. 记录 2xx 响应 body 的 JSON 结构 → 转为 JSON Schema
  4. 更新 OpenAPI spec 的 responses.200.content.application/json.schema
  5. 同时采集真实 errcode 分布,补充 4xx schema 细节

两种模式:
  * 默认（采集）: 重采并覆写 `scripts/api_test/expectations.yaml` 的 `baseline:`
    段与 OpenAPI spec。
  * `--check`（新鲜度门禁，P4-5）: 不写任何文件；重采**存档里已有**的那批路由并比对
    `status` + 归一化的响应结构（忽略 `required` 这类随样本浮动的字段）。路由响应改了
    而没重采 ⇒ 退出码 1。没有活服务器 / 缺 curl 或 PyYAML ⇒ 打印 `SKIP` 并退出 0
    （显式跳过，不允许静默通过）。可与 `--anonymous` 组合，使复检与匿名存档同口径。
  * `--record-only`: 只刷新基线，不改写 OpenAPI spec（用于更新 `--check` 的参照基线）。
  * `--anonymous`: 不获取用户 token（按匿名请求探测），采集与 `--check` 均适用。
    适合只验证公开端点、不想因为探测而在服务器上创建/登录测试用户，或需要与
    匿名存档保持同一采集口径（带 token 会把鉴权端点从 `401` 变 `200`）。

为什么基线放在 `expectations.yaml` 而不是单独的 JSON（问题 13）
----------------------------------------------------------------
以前这里有第三个来源 `response_schemas.json`：契约在 RouteContract，人工期望在
expectations.yaml，机器快照在 JSON 里。三者会各自过期，且没人知道哪个说了算。
现在机器快照并入 expectations.yaml 的 `baseline:` 段 —— 一个文件同时容纳
「人写的期望」和「机器采到的现状」，`--check` 比对的是同一个文件里的两段。

输出:
  - scripts/api_test/expectations.yaml (`baseline:` 段，由 `split_head` 之前的
    手写内容原样保留，只覆写标记行之后的部分)
  - docs/openapi/client.yaml (原位更新)
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC_PATH = ROOT / "docs/openapi/client.yaml"
CONFIG_PATH = ROOT / "scripts/api_test/config.yaml"
EXPECTATIONS_PATH = ROOT / "scripts/api_test/expectations.yaml"

# 基线段的起始标记。`expectations.yaml` 里标记行之前是**手写内容**（schemas /
# overrides），采集时原样保留；标记行及之后整段由本脚本重写。标记必须是本段的
# **第一行**，否则重写时上方的说明注释会被留下来、与重新生成的注释重复一份。
BASELINE_MARKER = "# ---- baseline: 机器采集的响应快照（勿手改）----"

BASELINE_HEADER = f"""\
{BASELINE_MARKER}
# 单一来源：不要再开第二个 JSON 文件。本段由
# `python3 scripts/api_test/probe_responses.py --record-only --anonymous` 生成，
# **不要手改**：`--check`（preflight / CI）会重采这批路由，比对 status 与归一化
# 结构签名。人工维护的精确规则在上面 `schemas:` / `overrides:` 两段；本段只记录
# 「实现当前返回什么」，用来发现响应漂移。
#
# 覆盖范围：OpenAPI spec 里可安全探测的 GET 端点（无 path 参数、非 unstable、
# 非 /_synapse/admin）。采集口径是**匿名**——带 token 会把鉴权端点从 401 变 200，
# 与「公开契约」的判定口径不一致。
baseline:
"""

# path params 默认值 (从 config.yaml 复用)
DEFAULT_PATH_PARAMS = {
    "user_id": "@testuser1:matrix.test",
    "room_id": "!apitest-nosuchroom:matrix.test",
    "room_alias": "#apitest-nosuchalias:matrix.test",
    "event_id": "$apitest-nosuchevent:matrix.test",
    "txn_id": "apitest-txn-00000000",
    "transaction_id": "apitest-txn-00000000",
    "device_id": "APITESTDEVICE0000",
    "filter_id": "apitest-filter-0000",
    "key_name": "com.example.apitest",
    "tag": "m.favourite",
    "scope": "global",
    "media_id": "doesnotexist",
    "server_name": "matrix.test",
    "user": "testuser1",
    "sender": "@testuser1:matrix.test",
    "thread_id": "$apitest-nosuchevent:matrix.test",
    "token": "apitest-token-0000",
    "id": "apitest-0000",
    "name": "apitest-name",
    "network_id": "apitest-network",
    "appservice_id": "apitest-as",
}


def get_user_token(base_url: str, verify_tls: bool = False) -> str | None:
    """登录拿 token (复用 token_manager 的逻辑)."""
    try:
        sys.path.insert(0, str(ROOT / "scripts/api_test"))
        from token_manager import TokenManager

        tm = TokenManager(base_url=base_url, config_path=str(CONFIG_PATH))
        return tm.get_user_token()
    # 故意宽捕获：这里只做"尽力拿 token"，登录/导入/网络任一环节失败都不应让
    # `--check` 直接崩；失败会以 token=None 继续跑匿名探针（并在 stderr 说明）。
    except Exception as e:  # noqa: BLE001
        print(f"[token] failed: {e}", file=sys.stderr)
        return None


def endpoint_requires_auth(spec: dict, path: str, method: str) -> bool:
    """从 spec 读 security 字段判断是否需要 auth."""
    op = spec.get("paths", {}).get(path, {}).get(method, {})
    sec = op.get("security", [])
    # security=[] 表示 optional
    return bool(sec)


def substitute_path_params(path: str, params: dict[str, str]) -> str:
    """把 {param} 替换成实际值."""

    def repl(m):
        key = m.group(1)
        return params.get(key, m.group(0))

    return re.sub(r"\{(\w+)\}", repl, path)


def curl_request(
    url: str,
    method: str = "GET",
    headers: dict | None = None,
    timeout: int = 10,
    verify_tls: bool = False,
) -> tuple[int, dict, str]:
    """用 curl 发请求, 返回 (status, headers, body)."""
    # HTTP methods are case-sensitive — curl 默认 GET, 但只有 -X GET (大写) 才正确
    method = method.upper()
    cmd = [
        "curl",
        "-s",
        "-w",
        "\n%{http_code}\n%{content_type}",
        "-X",
        method,
        url,
        "-m",
        str(timeout),
    ]
    if headers:
        for k, v in headers.items():
            cmd += ["-H", f"{k}: {v}"]
    if not verify_tls:
        cmd += ["-k"]
    try:
        result = subprocess.run(
            cmd, capture_output=True, text=True, timeout=timeout + 5, check=False
        )
        parts = result.stdout.rsplit("\n", 2)
        body = parts[0] if len(parts) > 0 else ""
        status = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 0
        ct = parts[2] if len(parts) > 2 else ""
        return status, {"content_type": ct}, body
    except subprocess.TimeoutExpired:
        return 0, {}, ""
    except (OSError, subprocess.SubprocessError) as e:
        return 0, {}, str(e)


def parse_path_params(path: str) -> list[str]:
    """提取 path 中的所有 {param} 名称."""
    return re.findall(r"\{(\w+)\}", path)


def is_safe_to_probe(method: str, path: str) -> bool:
    """只 GET + 没有 path params + 不 unstable 才直接探."""
    if method != "get":
        return False
    if "{" in path:
        return False  # 需要 path params
    if "/unstable/" in path:
        return False
    return "/_synapse/admin/" not in path


# JSON Schema 生成
def infer_schema(value, max_depth: int = 8) -> dict:
    """从 Python 对象生成 JSON Schema."""
    if max_depth <= 0:
        return {"type": "object", "description": "max depth exceeded"}

    if value is None:
        return {"type": "null"}
    if isinstance(value, bool):
        return {"type": "boolean"}
    if isinstance(value, int):
        return {"type": "integer"}
    if isinstance(value, float):
        return {"type": "number"}
    if isinstance(value, str):
        return {"type": "string"}

    if isinstance(value, list):
        if not value:
            return {"type": "array", "items": {}}
        # 合并所有元素 schema (简化:用第一个)
        items = infer_schema(value[0], max_depth - 1)
        return {"type": "array", "items": items}

    if isinstance(value, dict):
        properties = {}
        required = []
        for k, v in value.items():
            properties[k] = infer_schema(v, max_depth - 1)
            if v is not None:
                required.append(k)
        schema = {"type": "object", "properties": properties}
        if required:
            schema["required"] = required
        return schema

    return {"type": "string"}


def detect_server() -> tuple[str, bool] | None:
    """按固定顺序探测可用服务器，返回 `(base_url, verify_tls)`。"""
    for candidate in ("http://localhost:8008", "https://matrix.test"):
        status, _, _ = curl_request(
            f"{candidate}/_matrix/client/v3/versions", timeout=5
        )
        if status == 200:
            return candidate, candidate.startswith("https")
    return None


def collect_targets(spec: dict) -> list[tuple[str, str]]:
    """从 OpenAPI spec 收集全部可安全探测的 GET 端点。"""
    targets = []
    for path, path_item in spec.get("paths", {}).items():
        for method in ("get",):  # 只 GET
            op = path_item.get(method)
            if not op:
                continue
            if not is_safe_to_probe(method, path):
                continue
            targets.append((method, path))
    return targets


def schema_signature(schema) -> tuple | None:
    """把 JSON Schema 归一化成可比较的结构签名。

    刻意**忽略** `required`：它是按样本里哪个键恰好存在生成的，同一路由两次采集
    都可能不同；`type` 与属性名树才是"响应变了"的真实信号。
    """
    if schema is None:
        return None
    if not isinstance(schema, dict):
        return ("raw", repr(schema))
    kind = schema.get("type")
    if kind == "object":
        props = schema.get("properties") or {}
        return (
            "object",
            tuple(sorted((k, schema_signature(v)) for k, v in props.items())),
        )
    if kind == "array":
        return ("array", schema_signature(schema.get("items")))
    return (kind,)


def schema_compatible(archived, observed) -> bool:
    """存档 schema 与实测 schema 是否**结构兼容**。

    为什么不直接用签名相等：数组在采集那一刻可能恰好为空，`infer_schema([])` 只能给出
    `{"type": "array", "items": {}}` —— 元素结构是**未知**，不是"元素是空对象"。若拿它和
    后来的非空数组比签名，就会把"数据从 0 条变成 1 条"误判成"响应结构变了"：
    实测就撞过一次 —— `GET /publicRooms` 的存档里 `chunk` 是空数组，dev 库里出现一个公开
    房间后守卫转红，而响应结构一个字都没改。

    放宽只发生在**存档侧的未知数组元素**上，且必须向下递归（响应根几乎总是 object，
    空数组在 `properties.<name>.items` 里，只看根节点是抓不到的）。反向（存档有元素结构、
    实测变空）仍按严格签名比较，避免"真的删了字段还绿"。
    """
    if schema_signature(archived) == schema_signature(observed):
        return True
    if not isinstance(archived, dict) or not isinstance(observed, dict):
        return False
    # 标量 null 不代表结构变了：`null` 只说明采集那一刻该字段没有值
    # （`publicRooms` 的 `room.name` 是可选字段，无名房间就是 null；而
    # `infer_schema` 只取数组首元素，房间排序一变就会在 string/null 之间翻转）。
    # 与下面「空数组 ⇒ 元素结构未知」是同一类数据方差容忍，否则守卫会周期性误报。
    if archived.get("type") == "null" or observed.get("type") == "null":
        return True
    if archived.get("type") != observed.get("type"):
        return False

    kind = archived.get("type")
    if kind == "array":
        items = archived.get("items")
        if items in (None, {}):
            # 采集时数组为空 ⇒ 元素结构未知，接受任何数组。
            return True
        return schema_compatible(items, observed.get("items"))
    if kind == "object":
        archived_props = archived.get("properties") or {}
        observed_props = observed.get("properties") or {}
        if set(archived_props) != set(observed_props):
            return False
        return all(
            schema_compatible(archived_props[key], observed_props[key])
            for key in archived_props
        )
    return False


def parse_body(parsed_headers: dict, body: str):
    """仅当 content-type 是 JSON 时解析 body。"""
    if body and "application/json" in parsed_headers.get("content_type", ""):
        try:
            return json.loads(body)
        except json.JSONDecodeError:
            return None
    return None


def read_baseline() -> dict:
    """读 `expectations.yaml` 的 `baseline:` 段。

    基线缺失是**结构问题**（文件被裁剪 / 标记行被删），不是「暂时没有基线」，
    因此直接失败而不是返回空字典 —— 否则 `--check` 会退化成永远绿。
    """
    import yaml

    text = EXPECTATIONS_PATH.read_text(encoding="utf-8")
    if BASELINE_MARKER not in text:
        raise SystemExit(
            f"[probe] ERROR: {EXPECTATIONS_PATH.relative_to(ROOT)} 缺少基线标记行"
            f"（{BASELINE_MARKER!r}），无法读取/覆写基线"
        )
    doc = yaml.safe_load(text) or {}
    return doc.get("baseline") or {}


def render_baseline(baseline: dict) -> str:
    """渲染基线片段。schema 用 JSON 单行（JSON 是 YAML 子集，便于逐条 diff）。"""
    lines = [
        BASELINE_HEADER.rstrip("\n"),
        f"  base_url: {json.dumps(baseline['base_url'])}",
        "  summary: " + json.dumps(baseline["summary"], ensure_ascii=False),
        "  results:",
    ]
    for key in sorted(baseline["results"]):
        entry = baseline["results"][key]
        schema = entry.get("schema")
        lines += [
            f"    {json.dumps(key)}:",
            f"      path: {json.dumps(entry['path'])}",
            f"      method: {entry['method']}",
            f"      status: {int(entry['status'])}",
            f"      needs_auth: {'true' if entry['needs_auth'] else 'false'}",
            f"      content_type: {json.dumps(entry.get('content_type') or '')}",
            "      schema: "
            + (
                json.dumps(schema, ensure_ascii=False, separators=(",", ":"))
                if schema is not None
                else "null"
            ),
        ]
    return "\n".join(lines) + "\n"


def write_baseline(baseline: dict) -> None:
    """只覆写标记行之后的部分：手写的 schemas / overrides 原样保留。"""
    text = EXPECTATIONS_PATH.read_text(encoding="utf-8")
    idx = text.find(BASELINE_MARKER)
    if idx < 0:
        raise SystemExit(
            f"[probe] ERROR: {EXPECTATIONS_PATH.relative_to(ROOT)} 缺少基线标记行"
            f"（{BASELINE_MARKER!r}），拒绝覆写整个文件"
        )
    EXPECTATIONS_PATH.write_text(
        text[:idx] + render_baseline(baseline), encoding="utf-8"
    )


def check_mode() -> int:
    """`--check`：重采存档里的路由并比对，不写任何文件。"""
    try:
        import yaml  # noqa: F401  （read_baseline 内部要用）
    except ImportError:
        print("[probe] SKIP: PyYAML 不可用，无法解析 expectations.yaml / client.yaml")
        return 0
    if shutil.which("curl") is None:
        print("[probe] SKIP: curl 不可用")
        return 0

    baseline = read_baseline()
    results: dict = baseline.get("results") or {}
    if not results:
        print(
            "[probe] SKIP: expectations.yaml 的 `baseline.results` 为空"
            "（先跑 --record-only --anonymous 采集一次）"
        )
        return 0

    detected = detect_server()
    if detected is None:
        print(
            "[probe] SKIP: 无活服务器（tried localhost:8008, matrix.test）—— 本步只在有服务端时比对"
        )
        return 0
    base_url, verify_tls = detected

    spec = yaml.safe_load(SPEC_PATH.read_text()) or {}
    if "--anonymous" in sys.argv[1:]:
        print("[probe] --anonymous: 不获取 token，按匿名口径复检")
        token = None
    else:
        token = (
            get_user_token(base_url, verify_tls)
            if base_url == "http://localhost:8008"
            else None
        )

    drift: list[str] = []
    wildcard: list[str] = []
    for key, old in results.items():
        method = old["method"]
        path = old["path"]
        needs_auth = old.get("needs_auth", endpoint_requires_auth(spec, path, method))
        hdrs = {"Authorization": f"Bearer {token}"} if needs_auth and token else None
        status, out_headers, body = curl_request(base_url + path, method, hdrs)
        if status != old.get("status"):
            drift.append(f"{key}: status {old.get('status')} → {status}")
            continue
        parsed = parse_body(out_headers, body)
        new_schema = infer_schema(parsed) if parsed is not None else None
        if schema_signature(new_schema) == schema_signature(old.get("schema")):
            continue
        if schema_compatible(old.get("schema"), new_schema):
            # 存档是空数组、实测有元素：元素结构无从比对，只能放过。显式列出来，
            # 避免"守卫悄悄放宽了"这件事没人知道。
            wildcard.append(key)
            continue
        drift.append(f"{key}: 响应结构已变（status {status} 未变）")

    # spec 新增了可探测路由但存档没跟上，同样是"快照过期"。
    for method, path in collect_targets(spec):
        if f"{method} {path}" not in results:
            drift.append(f"{method} {path}: 新增可探测路由，尚未采集")

    if wildcard:
        print(
            f"[probe] NOTE: {len(wildcard)} 条端点采集时数组为空，元素结构无从比对（按兼容放行）："
        )
        for key in wildcard[:10]:
            print(f"  - {key}")

    if drift:
        print(f"[probe] FAIL: {len(drift)} 条与 expectations.yaml 的 baseline 段不一致")
        for line in drift[:40]:
            print(f"  - {line}")
        if len(drift) > 40:
            print(f"  ... 另 {len(drift) - 40} 条")
        print(
            "[probe] 重采: python3 scripts/api_test/probe_responses.py --record-only --anonymous（需活服务器）"
        )
        return 1

    print(f"[probe] OK: {len(results)} 条路由与 expectations.yaml 的 baseline 段一致")
    return 0


def main() -> int:
    if "--check" in sys.argv[1:]:
        return check_mode()

    import yaml

    # 探测可用服务器
    detected = detect_server()
    if detected is None:
        print(
            "[probe] ERROR: no server reachable (tried localhost:8008, matrix.test)",
            file=sys.stderr,
        )
        return 1
    base_url, verify_tls = detected
    print(f"[probe] Using server: {base_url}")

    import copy

    # 读 spec — 必须 deep copy 否则 YAML alias 共享导致 patch 相互覆盖
    raw = yaml.safe_load(SPEC_PATH.read_text())
    spec = copy.deepcopy(raw)

    # 收集所有可探测的端点
    targets = collect_targets(spec)

    print(f"[probe] {len(targets)} GET endpoints (no path params, no unstable)")
    print(f"[probe] base_url = {base_url}")

    # 尝试拿 token (对需要 auth 的端点)
    token = None
    if "--anonymous" in sys.argv[1:]:
        print("[probe] --anonymous: 不获取 token，全部按匿名请求探测")
    elif base_url == "http://localhost:8008":
        # localhost 可能没有注册用户,尝试拿 token
        token = get_user_token(base_url, verify_tls)
        if token:
            print(f"[probe] got user token: {token[:20]}...")
        else:
            print("[probe] WARNING: no token, probing anonymously")

    # 探活每个端点 — 根据 security 决定是否带 token
    results = {}
    summary = {"probed": 0, "got_2xx": 0, "got_4xx": 0, "errors": 0}
    for idx, (method, path) in enumerate(targets, 1):
        full_url = base_url + path

        # 决定是否带 token
        needs_auth = endpoint_requires_auth(spec, path, method)
        hdrs = {}
        if needs_auth and token:
            hdrs["Authorization"] = f"Bearer {token}"

        status, hdrs_out, body = curl_request(full_url, method, hdrs if hdrs else None)

        summary["probed"] += 1
        is_2xx = 200 <= status < 300
        is_4xx = 400 <= status < 500
        if is_2xx:
            summary["got_2xx"] += 1
        elif is_4xx:
            summary["got_4xx"] += 1
        else:
            summary["errors"] += 1

        # 解析 JSON
        parsed = None
        ct = hdrs_out.get("content_type", "")
        if body and "application/json" in ct:
            try:
                parsed = json.loads(body)
            except json.JSONDecodeError:
                pass

        # 生成 schema
        response_schema = None
        if parsed is not None:
            response_schema = infer_schema(parsed)

        # 只留**可比对**的字段：is_2xx/is_4xx 由 status 推导，body_size/sample_value
        # 是采集时刻的一次性事实（体积噪声，且没有任何判据读它们）。
        results[f"{method} {path}"] = {
            "method": method,
            "path": path,
            "status": status,
            "needs_auth": needs_auth,
            "content_type": ct,
            "schema": response_schema,
        }

        if idx % 20 == 0:
            print(f"[probe] [{idx}/{len(targets)}] {method} {path} → {status}")

    print(f"[probe] done: {summary}")

    write_baseline(
        {"base_url": base_url, "summary": summary, "results": results}
    )
    print(
        f"[probe] wrote: {EXPECTATIONS_PATH.relative_to(ROOT)}（baseline 段，"
        f"{len(results)} 条）"
    )

    if "--record-only" in sys.argv[1:]:
        print("[probe] --record-only: 跳过 OpenAPI spec 改写")
        return 0

    # Patch OpenAPI: 只更新 2xx + has schema 的端点
    patched = 0
    for path, path_item in spec.get("paths", {}).items():
        for method in ("get",):
            op = path_item.get(method)
            if not op:
                continue
            key = f"{method} {path}"
            r = results.get(key)
            is_2xx = bool(r) and 200 <= int(r.get("status") or 0) < 300
            if not r or not is_2xx or not r.get("schema"):
                continue
            content = (
                op.setdefault("responses", {})
                .setdefault("200", {})
                .setdefault("content", {})
            )
            content.setdefault("application/json", {})["schema"] = r["schema"]
            op["responses"]["200"]["description"] = "OK"
            patched += 1

    spec["x-probe"] = {
        "patched_response_schemas": patched,
        "base_url": base_url,
        "summary": summary,
    }

    # 写回 spec
    SPEC_PATH.write_text(
        yaml.dump(spec, allow_unicode=True, sort_keys=False, default_flow_style=False)
    )
    print(f"[probe] wrote: {SPEC_PATH} (patched {patched} response schemas)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
