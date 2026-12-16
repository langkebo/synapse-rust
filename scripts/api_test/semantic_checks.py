"""L4 语义用例：用**真实资源**验证成功路径的行为与响应形状。

为什么需要这一层（2026-12-14）
------------------------------------------------------------------
L0~L3 的判据是「状态码 + errcode」：占位符资源不存在时返回 4xx 会被判成 PASS
（"认证成功，占位符资源不存在，属预期"），因此**成功路径的响应体几乎从未被读到**。
另一方面 `expectations.yaml` 的 `baseline` 段是从当前实现自己录下来的 —— 实现返回
`forward_extremities: 3`，基线就把 integer 记成期望值，形状本身是缺陷也永远一致。

结果就是：健康度 99.9%，而「admin forward_extremities 形状不对」「admin media 的
total 是当前页长度」「force join 并没有 force」这类**功能缺陷**全部落在盲区里。

本层的做法不同：
  1. 先用真实调用准备资源（建房 / 建 invite-only 房间 / 上传媒体）；
  2. 再按 Matrix / Synapse 的**外部规范**断言（而不是拿实现自己的输出当基线）；
  3. 断言的是语义不变式（`count == len(results)`、`total` 与分页无关、force join
     必须绕过 join_rules 等），一旦不成立即 FAIL。

副作用：会在 dev/test 环境留下带 `run_nonce` 的测试房间与媒体（名称可辨识，
可定期清理）。prod 环境由调用方直接跳过本层。
"""

from __future__ import annotations

import json
from typing import Any
from urllib.parse import quote

REGISTERED_BY = "semantic"

# 由 run_api_tests.main 注入 run_api_tests 模块本身。
#
# 不能在本模块顶层 `import run_api_tests`：脚本方式运行时 `__main__` 与
# `run_api_tests` 会是**两份**模块实例，CaseResult/ProbeResult 变成两个不同的类，
# 注入可以保证用的是同一份 dataclass。
_RT: Any = None


def _rt() -> Any:
    if _RT is None:  # pragma: no cover - 调用方保证注入
        raise RuntimeError("semantic_checks 未初始化：请通过 run_semantic_cases 调用")
    return _RT


# ---------------------------------------------------------------------------
# 基础请求与结果包装
# ---------------------------------------------------------------------------
def _call(
    cfg: dict,
    method: str,
    path: str,
    token: str | None = None,
    body: dict | None = None,
    headers: dict[str, str] | None = None,
):
    """发一个请求，复用 run_api_tests.execute_probe（超时/429 退避/截断口径一致）。"""
    rt = _rt()
    spec = rt.ProbeSpec(
        label="semantic",
        method=method,
        url=path,
        body=json.dumps(body) if body is not None else None,
        is_write=method in ("POST", "PUT", "PATCH", "DELETE"),
        tier="L4",
    )
    res = rt.execute_probe(spec, cfg, token, headers or {})
    res.used_token = token is not None
    return res


def _finish(method: str, path: str, res, issues: list[str], checks: list[str]):
    rt = _rt()
    res.issues = list(issues)
    res.checks.extend(checks)
    res.verdict = rt.VERDICT_FAIL if issues else rt.VERDICT_PASS
    return rt.CaseResult(
        method=method, path=path, registered_by=REGISTERED_BY, probes=[res]
    )


def _skip(method: str, path: str, reason: str):
    """前置条件不成立：显式 SKIP（按 0 分计入分母），不伪装成 PASS。"""
    rt = _rt()
    spec = rt.ProbeSpec(label="semantic", method=method, url=path, tier="L4")
    res = rt.ProbeResult(spec=spec, verdict=rt.VERDICT_SKIP, checks=[reason])
    return rt.CaseResult(
        method=method, path=path, registered_by=REGISTERED_BY, probes=[res]
    )


def _admin_headers(cfg: dict, method: str, path: str) -> dict[str, str]:
    """敏感 admin 读端点需要附带 TOTP，否则只会拿到 403 而看不到真实响应体。"""
    rt = _rt()
    secret = cfg.get("_admin_mfa_secret")
    if secret and rt._is_sensitive_admin_endpoint(method, path):
        return {"x-admin-mfa-code": rt._generate_totp(secret)}
    return {}


def _q(value: str) -> str:
    return quote(value, safe="")


def _whoami(cfg: dict, token: str) -> str | None:
    res = _call(cfg, "GET", "/_matrix/client/v3/account/whoami", token)
    return (res.parsed_json or {}).get("user_id")


def _create_room(cfg: dict, token: str, name: str, invite_only: bool):
    """建房并返回 (room_id, 响应)。invite_only 用 preset=private_chat。"""
    res = _call(
        cfg,
        "POST",
        "/_matrix/client/v3/createRoom",
        token,
        {
            "name": name,
            "preset": "private_chat" if invite_only else "public_chat",
            "visibility": "private" if invite_only else "public",
        },
    )
    body = res.parsed_json or {}
    return body.get("room_id"), res


def _upload_probe_media(cfg: dict, token: str, name: str, payload: dict):
    """上传一个可辨识的测试媒体；v3 未注册时回退 v1。"""
    for prefix in ("/_matrix/media/v3", "/_matrix/media/v1"):
        res = _call(cfg, "POST", f"{prefix}/upload?filename={_q(name)}", token, payload)
        if res.http_status in (404, 405):
            continue
        return res
    return res


# ---------------------------------------------------------------------------
# 用例：admin forward_extremities 形状
# ---------------------------------------------------------------------------
def check_forward_extremities(ctx: dict):
    cfg = ctx["cfg"]
    path = "/_synapse/admin/v1/rooms/{room_id}/forward_extremities"
    room_id, created = _create_room(
        cfg, ctx["user_token"], f"apitester-fwd-{ctx['nonce']}", invite_only=False
    )
    if not room_id:
        return _skip(
            "GET", path, f"前置失败：无法创建房间（HTTP {created.http_status}）"
        )

    url = f"/_synapse/admin/v1/rooms/{_q(room_id)}/forward_extremities"
    res = _call(
        cfg, "GET", url, ctx["admin_token"], headers=_admin_headers(cfg, "GET", url)
    )
    issues: list[str] = []
    if res.http_status != 200:
        issues.append(f"期望 200，实际 {res.http_status}")
    else:
        body = res.parsed_json or {}
        count = body.get("count")
        results = body.get("results")
        if "forward_extremities" in body:
            issues.append(
                "仍在使用旧形状 `forward_extremities: <整数>`；上游是 `{count, results:[事件ID…]}`"
            )
        if not isinstance(count, int):
            issues.append("缺少整数 `count`（上游形状 {count, results}）")
        if not isinstance(results, list):
            issues.append(
                "缺少 `results` 事件 ID 数组：调用方拿不到 extremity 列表，无法做 DAG 排障"
            )
        else:
            if not all(isinstance(x, str) and x.startswith("$") for x in results):
                issues.append("`results` 元素不是事件 ID 字符串")
            if isinstance(count, int) and count != len(results):
                issues.append(f"count({count}) != len(results)({len(results)})")
            if not results:
                issues.append(
                    "新建房间的 `results` 为空（至少应有 m.room.create 这一个 extremity）"
                )
    return _finish("GET", path, res, issues, [f"房间 {room_id}"])


# ---------------------------------------------------------------------------
# 用例：admin media 的 total 必须是全量总数，而不是当前页长度
# ---------------------------------------------------------------------------
def check_admin_media_total(ctx: dict):
    cfg = ctx["cfg"]
    path = "/_synapse/admin/v1/media"
    for i in range(2):
        up = _upload_probe_media(
            cfg,
            ctx["user_token"],
            f"apitester-{ctx['nonce']}-{i}.json",
            {"probe": ctx["nonce"], "i": i},
        )
        if up.http_status != 200:
            return _skip(
                "GET",
                path,
                f"前置失败：媒体上传返回 {up.http_status}，无法验证分页总数",
            )

    page1 = _call(
        cfg,
        "GET",
        f"{path}?limit=1",
        ctx["admin_token"],
        headers=_admin_headers(cfg, "GET", path),
    )
    page100 = _call(
        cfg,
        "GET",
        f"{path}?limit=100",
        ctx["admin_token"],
        headers=_admin_headers(cfg, "GET", path),
    )
    issues: list[str] = []
    if page1.http_status != 200 or page100.http_status != 200:
        issues.append(
            f"期望 200，实际 limit=1 → {page1.http_status}、limit=100 → {page100.http_status}"
        )
    else:
        b1 = page1.parsed_json or {}
        b100 = page100.parsed_json or {}
        t1, t100 = b1.get("total"), b100.get("total")
        media1 = b1.get("media") or []
        if not isinstance(t1, int) or not isinstance(t100, int):
            issues.append("缺少整数 `total`")
        else:
            if t1 != t100:
                issues.append(
                    f"`total` 随 limit 变化：limit=1 → {t1}，limit=100 → {t100}；"
                    "total 必须是全量总数，否则管理端算不出总页数"
                )
            if t1 < 2:
                issues.append(
                    f"本次已上传 2 个媒体，但 limit=1 时 total={t1}，说明 total 只是当前页长度"
                )
        if len(media1) > 1:
            issues.append(f"limit=1 却返回了 {len(media1)} 条")
    return _finish(
        "GET", path, page1, issues, ["limit=1 与 limit=100 的 total 必须一致"]
    )


# ---------------------------------------------------------------------------
# 用例：admin force join 必须绕过 join_rules
# ---------------------------------------------------------------------------
def check_force_join(ctx: dict):
    cfg = ctx["cfg"]
    path = "/_synapse/admin/v1/join/{room_id_or_alias}"
    if not ctx["outsider_token"] or not ctx["outsider_user_id"]:
        return _skip(
            "POST",
            path,
            "缺少 user_b 凭据（越权矩阵未就绪），无法验证 force join 是否绕过 join_rules",
        )

    room_id, created = _create_room(
        cfg, ctx["user_token"], f"apitester-forcejoin-{ctx['nonce']}", invite_only=True
    )
    if not room_id:
        return _skip(
            "POST",
            path,
            f"前置失败：无法创建 invite-only 房间（HTTP {created.http_status}）",
        )

    # 前置校验：未受邀的 user_b 走普通 join 必须被 join_rules 拒绝（403），
    # 否则这条用例证明不了「admin 绕过」这件事。
    normal = _call(
        cfg,
        "POST",
        f"/_matrix/client/v3/rooms/{_q(room_id)}/join",
        ctx["outsider_token"],
        {},
    )
    if normal.http_status != 403:
        return _skip(
            "POST",
            path,
            f"前置异常：未受邀用户普通 join 返回 {normal.http_status}（期望 403），"
            "房间并非 invite-only，该用例不成立",
        )

    url = f"/_synapse/admin/v1/join/{_q(room_id)}"
    res = _call(
        cfg,
        "POST",
        url,
        ctx["admin_token"],
        {"user_id": ctx["outsider_user_id"]},
        headers=_admin_headers(cfg, "POST", url),
    )
    issues: list[str] = []
    if res.http_status != 200:
        issues.append(
            f"force join 返回 {res.http_status}：管理员强制加入仍走 join_rules，"
            "端点承诺（无视 join_rules）与行为不符"
        )
    else:
        # 必须用**被加入者自己的 token** 复核：admin 不是房间成员，读不到房间状态。
        joined = _call(
            cfg, "GET", "/_matrix/client/v3/joined_rooms", ctx["outsider_token"]
        )
        rooms = (joined.parsed_json or {}).get("joined_rooms") or []
        if room_id not in rooms:
            issues.append(
                f"force join 返回 200，但 {ctx['outsider_user_id']} 的 joined_rooms 里没有该房间"
                "（200 只代表请求被接受，成员状态未变更）"
            )
    return _finish("POST", path, res, issues, [f"房间 {room_id}（invite-only）"])


# ---------------------------------------------------------------------------
# 用例：同版本 upgrade 必须被拒绝
# ---------------------------------------------------------------------------
def check_upgrade_same_version(ctx: dict):
    cfg = ctx["cfg"]
    path = "/_matrix/client/v3/rooms/{room_id}/upgrade"
    room_id, created = _create_room(
        cfg, ctx["user_token"], f"apitester-upgrade-{ctx['nonce']}", invite_only=False
    )
    if not room_id:
        return _skip(
            "POST", path, f"前置失败：无法创建房间（HTTP {created.http_status}）"
        )

    create_ev = _call(
        cfg,
        "GET",
        f"/_matrix/client/v3/rooms/{_q(room_id)}/state/m.room.create",
        ctx["user_token"],
    )
    version = (create_ev.parsed_json or {}).get("room_version")
    if not version:
        return _skip(
            "POST",
            path,
            f"前置失败：读不到 m.room.create.room_version（HTTP {create_ev.http_status}）",
        )

    res = _call(
        cfg,
        "POST",
        f"/_matrix/client/v3/rooms/{_q(room_id)}/upgrade",
        ctx["user_token"],
        {"new_version": version},
    )
    issues: list[str] = []
    if res.http_status == 200:
        issues.append(
            f"同版本升级被接受（new_version={version} 与当前版本相同），应返回 4xx；"
            "实际会白造一个替换房间"
        )
    elif not 400 <= res.http_status < 500:
        issues.append(f"期望 4xx（拒绝同版本升级），实际 {res.http_status}")
    elif not (res.parsed_json or {}).get("errcode"):
        issues.append(f"{res.http_status} 响应缺少 Matrix errcode")
    return _finish("POST", path, res, issues, [f"房间版本 {version}"])


# ---------------------------------------------------------------------------
# 用例：联邦端点必须鉴权（否则静态 stub 会被当成真实回源结果）
# ---------------------------------------------------------------------------
def check_federation_query_destination(ctx: dict):
    path = "/_matrix/federation/v1/query/destination"
    res = _call(ctx["cfg"], "GET", f"{path}?destination=example.invalid")
    issues: list[str] = []
    if res.http_status == 200:
        body = res.parsed_json or {}
        issues.append(
            f"匿名请求即可读取联邦探测结果（字段 {sorted(body)}）：联邦端点必须校验 "
            "X-Matrix 签名，否则对端会把静态 retry_* 值当成真实回源结果"
        )
    elif res.http_status not in (401, 403):
        issues.append(f"期望 401/403（联邦鉴权），实际 {res.http_status}")
    return _finish("GET", path, res, issues, ["匿名请求必须被联邦鉴权拒绝"])


# ---------------------------------------------------------------------------
# 用例：proxy 通配路径为空时必须是**带 errcode 的** 404，且 GET/HEAD 一致
#
# 这里刻意为「M_UNRECOGNIZED」放行：`{*path}` 不接受空段，`/{as_id}` 与
# `/{as_id}/` 根本不在路由表里，落到全局 fallback 是**正确**行为 —— 上游
# Synapse 同样不注册这两条形态，空路径从来不是一个端点。真正要钉住的是：
#
# * 404 必须带 Matrix 错误体（裸 404 让客户端无法区分「未知端点」与「as_id 未注册」）；
# * GET 与 HEAD 必须给出同一个状态码（同一路由两套规则的典型症状就是这里不一致）；
# * 非 404（200/500）说明有人把空路径当成了有效代理目标。
# ---------------------------------------------------------------------------
def check_proxy_empty_wildcard(ctx: dict):
    cfg = ctx["cfg"]
    path = "/_matrix/client/v1/proxy/{as_id}/{*path}"
    as_id = f"apitester-{ctx['nonce']}"
    issues: list[str] = []
    checks: list[str] = []
    decisive = None
    for prefix in ("/_matrix/client/v1/proxy", "/_matrix/app/v1/proxy"):
        for suffix in (f"/{as_id}", f"/{as_id}/"):
            url = f"{prefix}{suffix}"
            got = _call(cfg, "GET", url)
            head = _call(cfg, "HEAD", url)
            decisive = decisive or got
            errcode = (got.parsed_json or {}).get("errcode")
            checks.append(
                f"GET {url} → {got.http_status} {errcode or '<无 errcode>'}；HEAD → {head.http_status}"
            )
            if got.http_status != head.http_status:
                issues.append(
                    f"{url}: GET {got.http_status} 与 HEAD {head.http_status} 不一致"
                    "（同一路由两套规则来源的典型症状）"
                )
            if got.http_status != 404:
                issues.append(
                    f"{url}: 期望 404（空通配路径不是端点），实际 {got.http_status}"
                )
            elif not errcode:
                issues.append(
                    f"{url}: 404 缺少 errcode（裸 404 无法区分「路由不存在」与「as_id 未注册」）"
                )
    return _finish("GET", path, decisive, issues, checks)


# ---------------------------------------------------------------------------
# 用例清单
# ---------------------------------------------------------------------------
_CASES = (
    (
        "GET",
        "/_synapse/admin/v1/rooms/{room_id}/forward_extremities",
        check_forward_extremities,
    ),
    ("GET", "/_synapse/admin/v1/media", check_admin_media_total),
    ("POST", "/_synapse/admin/v1/join/{room_id_or_alias}", check_force_join),
    ("POST", "/_matrix/client/v3/rooms/{room_id}/upgrade", check_upgrade_same_version),
    (
        "GET",
        "/_matrix/federation/v1/query/destination",
        check_federation_query_destination,
    ),
    ("GET", "/_matrix/client/v1/proxy/{as_id}/{*path}", check_proxy_empty_wildcard),
)


def run_semantic_cases(
    rt: Any,
    cfg: dict,
    *,
    user_token: str,
    admin_token: str,
    admin_mfa_secret: str | None = None,
    outsider_token: str | None = None,
) -> list[Any]:
    """执行全部 L4 用例，返回 CaseResult 列表（与 L0~L3 同构，直接并入报告）。

    注意 `outsider_token` 是**第二个普通用户**的 token（run_api_tests 里的
    `_cross_token`）。不能用 `_cross_user_id` —— 那是 user_a（受害者）的 id，
    拿它做 force join 会变成「把房主自己再加入一次」，永远是 200。
    """
    global _RT
    _RT = rt
    cfg["_admin_mfa_secret"] = admin_mfa_secret
    outsider_user_id = _whoami(cfg, outsider_token) if outsider_token else None
    ctx = {
        "cfg": cfg,
        "user_token": user_token,
        "admin_token": admin_token,
        "outsider_token": outsider_token,
        "outsider_user_id": outsider_user_id,
        "nonce": cfg.get("run_nonce") or "run",
    }
    cases = []
    for method, path, fn in _CASES:
        try:
            cases.append(fn(ctx))
        except Exception as exc:  # 单条用例异常不得中断整轮运行
            rt_ = _rt()
            spec = rt_.ProbeSpec(label="semantic", method=method, url=path, tier="L4")
            res = rt_.ProbeResult(
                spec=spec,
                verdict=rt_.VERDICT_FAIL,
                issues=[f"用例异常：{type(exc).__name__}: {exc}"],
            )
            cases.append(
                rt_.CaseResult(
                    method=method, path=path, registered_by=REGISTERED_BY, probes=[res]
                )
            )
    return cases
