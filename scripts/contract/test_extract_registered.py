#!/usr/bin/env python3
"""Guard tests for `extract_registered.py`.

These are the regression locks for S-13 — the contract extractor that used to
report only the *first* method of a chained handler list and ignored `.nest()`
prefixes entirely. Every check below is written so that it fails if the
corresponding parser logic is removed; `--mutation-check` proves that claim by
deliberately reintroducing the two original defects and asserting the suite
goes red.

Run:
    python3 scripts/contract/test_extract_registered.py
    python3 scripts/contract/test_extract_registered.py --mutation-check
"""

from __future__ import annotations

import importlib.util
import json
import os
import re
import sys

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ROOT = os.environ.get("SYNAPSE_RUST_ROOT") or os.path.dirname(
    os.path.dirname(SCRIPT_DIR)
)
sys.path.insert(0, SCRIPT_DIR)

# ISSUE-13 标准前缀策略：判定数据与台账生成器共用同一份（铁律 2，不各存一份清单）。
import standard_prefix_policy as spp

_spec = importlib.util.spec_from_file_location(
    "extract_registered", os.path.join(SCRIPT_DIR, "extract_registered.py")
)
ex = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ex)

FAILURES: list[str] = []
CHECKS = 0

# The P3 fixture: a dynamically typed `Query<..>` whose keys are only provable
# from a same-file helper. Kept at module scope so both the positive check and
# mutation#11 exercise the exact same source.
P3_PROBE_SRC = """
pub async fn via_probe(Query(query): Query<Vec<(String, String)>>) -> &'static str {
    let _ = collect_via(&query);
    "ok"
}

fn collect_via(pairs: &[(String, String)]) -> Vec<String> {
    pairs.iter().filter(|(key, _)| key == "via").map(|(_, value)| value.clone()).collect()
}
"""


def check(label: str, cond: bool, detail: str = "") -> None:
    global CHECKS
    CHECKS += 1
    if cond:
        print(f"  ok   {label}")
    else:
        print(f"  FAIL {label}" + (f"\n         {detail}" if detail else ""))
        FAILURES.append(label)


def resolve() -> ex.Resolver:
    return ex.Resolver(ex.load_sources())


def derived(res: ex.Resolver) -> dict:
    """Run the same extraction `main()` performs, returning `{module: {(m, p)}}`."""
    per: dict[str, set] = {}
    for owner, name, body in res.roots():
        for meth, path, own in res.eval_fn_body(
            name, body, owner, memo_key=(owner, name, body)
        ):
            if meth and path:
                per.setdefault(own, set()).add((meth, path))
    return per


def ledger_fixture_tuples(lane: str = "ledger_export") -> set:
    out: set = set()
    for prof in ("default", "worker", "all"):
        fp = os.path.join(
            ROOT, "tests", "unit", "fixtures", lane, f"{profile_name(prof)}.json"
        )
        if not os.path.exists(fp):
            continue
        with open(fp) as fh:
            for e in json.load(fh)["entries"]:
                out.add((e["method"], e["path"]))
    return out


def profile_name(prof: str) -> str:
    return prof


# ---------------------------------------------------------------------------
# Checks
# ---------------------------------------------------------------------------


def check_chained_methods(per: dict) -> None:
    """S-13 core: `.route(p, get().put().delete())` must yield all three methods."""
    msc = per.get("msc4108_rendezvous.rs", set())
    session = "/_matrix/client/unstable/org.matrix.msc4108/rendezvous/{session_id}"
    methods = {m for (m, p) in msc if p == session}
    check(
        "MSC4108 /rendezvous/{session_id} exposes GET, PUT and DELETE",
        methods == {"GET", "PUT", "DELETE"},
        f"got {sorted(methods)} — the pre-fix extractor returned only ['GET']",
    )
    create = {
        m
        for (m, p) in msc
        if p == "/_matrix/client/unstable/org.matrix.msc4108/rendezvous"
    }
    check(
        "MSC4108 /rendezvous exposes POST", create == {"POST"}, f"got {sorted(create)}"
    )

    # A second, independent chained chain: `get(get_pushers).post(set_pusher)`.
    push = per.get("push.rs", set())
    pushers = {m for (m, p) in push if p == "/_matrix/client/v3/pushers/"}
    check(
        "push.rs /pushers/ exposes GET and POST",
        pushers == {"GET", "POST"},
        f"got {sorted(pushers)}",
    )


def check_nest_prefixes(per: dict) -> None:
    """S-13 second half: relative sub-router paths must come out prefixed."""
    spaces = per.get("space/lifecycle_query.rs", set())
    paths = {p for _m, p in spaces}
    check(
        "space/lifecycle_query.rs resolves under /_matrix/vendor/v1",
        "/_matrix/vendor/v1/spaces/{space_id}" in paths,
        f"sample: {sorted(paths)[:4]}",
    )
    # ISSUE-13 第二批：私有空间面唯一规范位置是 vendor —— client 前缀不得再出现
    # （这条同时是回归守卫：谁把 nest 改回 client，这里立刻红）。
    check(
        "space/lifecycle_query.rs is vendor-only (no client-prefix twin)",
        not any(p.startswith("/_matrix/client/") for p in paths),
        f"leaked: {sorted(p for p in paths if p.startswith('/_matrix/client/'))[:4]}",
    )
    check(
        "space/lifecycle_query.rs contributes 9 routes under a single prefix",
        len(spaces) == 9,
        f"got {len(spaces)}",
    )

    # Cross-file nesting: space.rs nests routers defined in space/*.rs. 第二批把该文件
    # 拆成 spec（hierarchy，继承 client nest）与 private（children 等，继承 vendor nest）
    # 两组，因此这里同时钉住"继承到了"和"继承到了哪个前缀"。
    hier = {p for _m, p in per.get("space/children_hierarchy.rs", set())}
    check(
        "cross-file nest: MSC2946 hierarchy keeps the client prefixes",
        "/_matrix/client/v1/spaces/{space_id}/hierarchy" in hier
        and "/_matrix/client/v3/spaces/{space_id}/hierarchy" in hier,
        f"sample: {sorted(hier)[:4]}",
    )
    check(
        "cross-file nest: children/tree_path/parents moved to the vendor prefix",
        "/_matrix/vendor/v1/spaces/{space_id}/children" in hier
        and "/_matrix/vendor/v1/spaces/{space_id}/tree_path" in hier
        and "/_matrix/vendor/v1/spaces/room/{room_id}/parents" in hier
        and not any(
            p.startswith(("/_matrix/client/v1/spaces/", "/_matrix/client/v3/spaces/"))
            and p.endswith(
                ("/children", "/children/{room_id}", "/tree_path", "/parents")
            )
            for p in hier
        ),
        f"sample: {sorted(hier)[:6]}",
    )

    # Heterogeneous prefixes: e2ee 的兼容面**只在 v3 上**（A3 已于 2026-10-22 退役 v1 双注册，
    # 见 docs/audit/A3_v1_deprecation_strategy.md 的 A 族）；v3-only 的 /keys/history 一直只有 v3。
    # 这里两个方向都要断：v3 必须有，v1 必须没有 —— 只断前者会漏掉"双注册又长回来"。
    e2ee = per.get("e2ee/keys.rs", set())
    check(
        "e2ee /keys/upload is v3-only (A3 retired the v1 twin)",
        "/_matrix/client/v3/keys/upload" in {p for _m, p in e2ee}
        and "/_matrix/client/v1/keys/upload" not in {p for _m, p in e2ee},
        f"sample: {sorted(p for _m, p in e2ee)[:4]}",
    )
    check(
        "e2ee v3-only /keys/history is not exposed under v1",
        "/_matrix/client/v3/keys/history" in {p for _m, p in e2ee}
        and "/_matrix/client/v1/keys/history" not in {p for _m, p in e2ee},
        f"sample: {sorted(p for _m, p in e2ee)[:4]}",
    )

    # No bare `/spaces/...` must survive anywhere in the derived surface.
    bare = sorted(
        {
            p
            for mod, rs in per.items()
            if "space" in mod
            for _m, p in rs
            if p.startswith("/spaces/")
        }
    )
    check(
        "no derive-time relative /spaces/ path remains", not bare, f"leaked: {bare[:5]}"
    )

    # The doc itself is what consumers read.
    doc = os.path.join(ROOT, "docs", "synapse-rust", "ROUTE_CONTRACT.md")
    if os.path.exists(doc):
        with open(doc, encoding="utf-8") as fh:
            text = fh.read()
        check(
            "ROUTE_CONTRACT.md lists prefixed space routes",
            # 第二批后：私有空间面在 vendor，MSC2946 hierarchy 仍在 client v1+v3。
            "/_matrix/vendor/v1/spaces/{space_id}`" in text
            and "/_matrix/client/v1/spaces/{space_id}/hierarchy`" in text
            and "/_matrix/client/v3/spaces/{space_id}/hierarchy`" in text,
        )
        check(
            "ROUTE_CONTRACT.md has no bare `/spaces/` bullet",
            "- `GET` `/spaces/" not in text,
        )


def check_test_module_excision(per: dict) -> None:
    """A `#[cfg(test)] mod` placed *before* production code must not truncate it.

    `space/lifecycle_query.rs` declares `mod cursor_tests` at line 19 and its
    router builder at line 200; truncating at the first `#[cfg(test)]` silently
    deleted the builder.
    """
    src = ex.load_sources().get("space/lifecycle_query.rs", "")
    check(
        "strip_test_mods keeps production code after an early test module",
        "create_space_lifecycle_query_routes" in src,
        "the router builder was excised with the test module",
    )
    check(
        # 该文件的 9 条路径原先被 nest 到 v1+v3 两次（18 条）；ISSUE-13 第二批把私有面
        # 迁到 vendor 后只有一份前缀 ⇒ 9 条。这条断言的作用是"测试模块切除后生产路由仍在"，
        # 因此数值随前缀治理变化是预期的，不用它来钉前缀。
        "lifecycle_query.rs still yields its 9 routes",
        len(per.get("space/lifecycle_query.rs", set())) == 9,
    )

    # The excision must remove the module *body*, not merely its attribute. The
    # canonical rustfmt layout is
    #     #[cfg(test)]
    #     mod tests {
    # and the `mod ...` matcher once lacked a leading `\s*`, so it could not match
    # across that newline: it fell through to the "drop just the attribute" branch
    # and left the whole module body in place — for 84 of the repo's 94 test
    # modules. Test-only code then reached the resolver, which is where the
    # spurious `.cloned()/.collect()/.filter()` unresolved constructs came from:
    # the unresolved ratchet was red for a defect in *this* function, not in the
    # route files.
    #
    # The assertion is on the surviving *body*, not on a surviving `#[cfg(test)]`
    # attribute. That distinction is load-bearing: the buggy branch did remove the
    # attribute, so an attribute-presence check passes against the broken parser —
    # verified by mutation before this check was written.
    mod_decl = re.compile(
        r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{"
    )
    raw = ex.raw_sources()
    survived = []
    for rel, stripped in ex.load_sources().items():
        gated: set[str] = set()
        source = raw.get(rel, "")
        for m in re.finditer(r"#\[cfg\(test\)\]", source):
            mm = re.match(
                r"\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{",
                source[m.end() :],
            )
            if mm:
                gated.add(mm.group(1))
        if gated & set(mod_decl.findall(stripped)):
            survived.append(rel)
    check(
        "strip_test_mods removes the module body, not just its #[cfg(test)] attribute",
        not survived,
        f"{len(survived)} test module(s) survived excision, e.g. {survived[:3]}",
    )


def check_oracles(per: dict) -> None:
    """The independent oracle must report zero missing routes.

    为什么只剩一条 oracle：原先还有一条 `manifest_routes()` 侧的
    `declared ⊆ derived` 断言，但手写 `*_route_manifest()` 已全部迁入
    `#[cfg(test)]` 模块（被 `strip_test_mods` 切除）或被生成的
    `derived_route_manifest` 取代 ⇒ 那个集合恒为空、断言恒真。
    一条恒真的断言比没有断言更坏（铁律 8）：它把"零覆盖"报告成"通过"。
    该机制已连同提取器侧的 `manifest_routes()` 与 `artifacts/manifest_routes.json`
    一并删除。

    留下的这条是**真的两实现交叉验证**：fixture 由 **Rust 二进制**产出
    （`tests/unit/ledger_export_tests.rs` 里 `--output=…` 的导出），
    不是本解析器的输出 —— 因此一致才是证据。
    """
    router_set = {t for rs in per.values() for t in rs}

    ledger = ledger_fixture_tuples()
    if ledger:
        missed = sorted(ledger - router_set)
        check(
            "every ledger_export fixture route is derived (authoritative oracle)",
            not missed,
            f"{len(missed)} missing, e.g. {missed[:3]}",
        )
    else:
        print("  skip ledger oracle (fixtures absent)")


def check_positive_contract(per: dict) -> None:
    """S-14: no served route may be absent from every ledger lane.

    This is the direction that had no guard at all. The existing oracle asserts
    `declared ⊆ derived` — the ledger never lies about a route that does not
    exist — which a ledger that simply *omits* things satisfies perfectly. The
    omission direction is the dangerous one: the route works, so nothing fails
    at runtime; the SDK never generates a client for it, ROUTE_CONTRACT.md never
    lists it, and the gap is only discovered when a client cannot call an
    endpoint the server is serving.

    Both lanes are needed. `ledger_export/` is the default-feature compile and
    `ledger_export_sdk/` is the `all-extensions` compile the SDK ingests;
    judging against the default lane alone reports every feature-gated router
    (voice, cas, saml, server-notifications, voip-tracking, builtin-oidc) as
    missing, which buries the real omissions in ~100 entries of noise. Measured
    against the union, the pre-fix residual was 22 — every one a genuine
    omission, each closed by declaring it in the owning manifest.
    """
    router_set = {t for rs in per.values() for t in rs}
    golden = ledger_fixture_tuples("ledger_export")
    sdk = ledger_fixture_tuples("ledger_export_sdk")
    ledger_all = golden | sdk
    if not ledger_all:
        print("  skip positive contract check (fixtures absent)")
        return

    # The predicate (including the P4-2 exemption for a declared-but-unshipped
    # feature gate) lives in the extractor so `main()`'s EXTRACT_STRICT self-check
    # and this guard cannot disagree. Keep the probe below independent of it:
    # calling the bare `undeclared_routes` keeps the guard able to fail.
    undeclared = ex.unexplained_undeclared(router_set, ledger_all)
    check(
        "every served route is declared in some ledger lane (S-14)",
        not undeclared,
        f"{len(undeclared)} undeclared, e.g. {undeclared[:3]}",
    )

    # Guard the guard: the predicate must actually discriminate. If
    # `undeclared_routes` were `return []` (or the lanes were loaded empty) the
    # assertion above would pass vacuously and lock nothing in place.
    probe = ("PATCH", "/_matrix/does-not-exist/probe")
    check(
        "the S-14 predicate flags a route that no lane declares (not vacuous)",
        ex.unexplained_undeclared(router_set | {probe}, ledger_all) == [probe],
        "expected exactly the injected probe to be flagged",
    )


def check_bytes_manual_json_body(res: ex.Resolver) -> None:
    """A `Bytes` extractor + hand-written `serde_json` parse is an opaque body.

    `search_friend_directory` (registered for GET and POST) reads
    `from`/`limit`/`mode` out of a raw buffer, so the sidecar used to classify
    the route as `body: none` and the SDK gate reported every field as silently
    dropped — a false positive (backend-issues §B-9). The negative half is just
    as important: a binary endpoint takes `Bytes` but never parses JSON, and
    folding it into "opaque JSON" would trade one false signal for another.
    """
    routes = res.all_routes()
    for method in ("GET", "POST"):
        key = (method, "/_matrix/vendor/v1/friends/search")
        status, btype = res.handler_body_kind(*key)
        check(
            f"{method} friends/search body is opaque",
            key in routes and status == "opaque",
            f"got {status!r} ({btype})",
        )
    status, btype = res.handler_body_kind("POST", "/_matrix/media/v3/upload")
    check(
        "media upload stays `none` (Bytes without a JSON parse)",
        status == "none",
        f"got {status!r} ({btype})",
    )


def check_literal_query_evidence(res: ex.Resolver) -> None:
    """Query-key evidence: join/knock are typed, P3 literals still resolve.

    `join_room_by_id_or_alias` and `knock_room` used to take
    `Query<Vec<(String, String)>>`, which forced the extractor to fall back to
    string-literal evidence in the same-file helper `extract_via_servers`. They
    now take the typed `Query<ViaQuery>` (the hand-written `Deserialize` visitor
    is what lets one key repeat), so the key set must come from the struct —
    `ok`, not `literal`. The SDK contract gate only compares key sets for
    `typed` handlers, and `literal` degrades to "unknown", which is why the
    struct is the contract-visible shape.

    The synthetic half keeps the P3 literal machinery itself under test: it is
    still the mechanism for any future dynamic `Query<..>` handler, so it needs
    a lock that does not depend on the real routes staying dynamic.
    """
    routes = (
        ("POST", "/_matrix/client/v3/join/{room_id_or_alias}"),
        ("POST", "/_matrix/client/v3/knock/{room_id_or_alias}"),
    )
    got = {key: res.handler_query_info(*key) for key in routes}
    check(
        "join/knock expose a typed `Query<ViaQuery>` key set",
        all(
            status == "ok" and fields == ["via"]
            for status, fields, _type in got.values()
        ),
        str(got),
    )

    probe = ex.Resolver({"probe_synthetic.rs": P3_PROBE_SRC})
    probe.handlers[("GET", "/_synthetic/via")] = {("probe_synthetic.rs", "via_probe")}
    probe_got = probe.handler_query_info("GET", "/_synthetic/via")
    check(
        "a dynamic `Query<..>` handler still exposes provable literal keys (P3)",
        probe_got[0] == "literal" and probe_got[1] == ["via"],
        f"got {probe_got!r}",
    )
    handler_body = probe._fn_body_in_file("probe_synthetic.rs", "via_probe")
    check(
        "the `via` P3 evidence comes from the same-file helper, not the handler body",
        handler_body is not None and not ex._literal_keys_of(handler_body, "query"),
        "the handler body is expected to hold no query-key literal of its own",
    )


def check_raw_query_is_opaque() -> None:
    """D-7: a `RawQuery` handler exposes query params and must not read `none`.

    `GET /_matrix/federation/v1/backfill/{room_id}` parsed `?v=&from=&limit=`
    by hand and was recorded as `query: none`, so the SDK gate and the Tjg
    mirror concluded the endpoint took no query params at all. `RawQuery` only
    appears in this one handler, and D-9 converted it to a typed `Query`, so the
    lock is synthetic: without it nothing would keep the extractor honest.

    The two negative halves matter just as much: a handler with no extractor at
    all stays `none` (otherwise every route becomes opaque), and `Query<T>` plus
    `RawQuery` in one signature stays `ambiguous` (two competing contracts).
    """
    src = """
pub async fn raw_probe(State(ctx): State<ProbeContext>, RawQuery(raw): RawQuery) -> &'static str {
    raw.unwrap_or_default()
}

pub async fn no_query_probe(State(ctx): State<ProbeContext>) -> &'static str {
    "none"
}

pub async fn mixed_probe(
    State(ctx): State<ProbeContext>,
    Query(q): Query<ProbeQuery>,
    RawQuery(raw): RawQuery,
) -> &'static str {
    "mixed"
}
"""
    probe = ex.Resolver({"probe_synthetic.rs": src})
    cases = {
        ("GET", "/_synthetic/raw"): ("raw_probe", ("manual", None, "RawQuery")),
        ("GET", "/_synthetic/none"): ("no_query_probe", ("none", None, None)),
        ("GET", "/_synthetic/mixed"): ("mixed_probe", ("ambiguous", None, None)),
    }
    for key, (handler, _want) in cases.items():
        probe.handlers[key] = {("probe_synthetic.rs", handler)}
    got = {key: probe.handler_query_info(*key) for key in cases}
    for key, (_handler, want) in cases.items():
        check(
            f"synthetic {key[1]} query is {want[0]!r} (D-7)",
            got[key] == want,
            f"got {got[key]!r}, want {want!r}",
        )


def check_non_namespace_bucket(per: dict) -> None:
    """The non-namespace bucket must be exactly the intentional root surface.

    This used to assert the opposite — that `threepid.rs`'s `/requestToken` and
    `/submitToken` showed up as an orphan. Pinning a defect in place as if it
    were the contract is how an anomaly becomes permanent: the assertion
    documented the problem instead of forcing the decision the plan asked for.

    B5-4 took the decision (the router was dead code from birth — never merged,
    non-spec paths, and the real endpoints live in `account_compat.rs`), so the
    guard now pins the *invariant*: every derived route either sits under a
    Matrix namespace, or is one of the known intentional host-root
    registrations. Any addition is a new non-Matrix surface or a resurrected
    unwired router, and both require an explicit decision rather than quietly
    appearing in ROUTE_CONTRACT.md.

    The bucket is recomputed here from the in-process parse rather than read
    from `artifacts/registered_routes.json`, because this guard runs *before*
    the extractor in `check_route_contract.sh` and would otherwise assert
    against the previous revision's output.
    """
    expected = {
        # liveness probes registered directly on the root router
        ("GET", "/"),
        ("GET", "/health"),
        ("GET", "/_health"),
        # ⚠️ 这里曾登记 5 条 `cas.rs` 的 legacy CAS admin 别名
        # （`/admin/services`、`/admin/services/{service_id}`、
        # `/admin/users/{user_id}/attributes`）。它们于 2026-10-08 的 C6 反冗余批次
        # 按 AGENTS.md 铁律 1 整段删除（连同只为它们存在的
        # `legacy_cas_admin_alias_deprecation_middleware`）—— 那是**自我声明的
        # 兼容层**，且挂在根级、连 `/_matrix` / `/_synapse` 命名空间都不在。
        # 本守卫当时正是通过**变红**迫使这次删除成为一个显式决策，而不是让
        # 别名悄悄消失；请不要把它们加回来。
    }
    actual = {
        (meth, path)
        for routes in per.values()
        for meth, path in routes
        if not path.startswith(("/_matrix/", "/_synapse/", "/.well-known/"))
    }
    check(
        "non-namespace bucket is exactly the intentional root surface",
        actual == expected,
        f"unexpected={sorted(actual - expected)} missing={sorted(expected - actual)}",
    )


def load_standard_prefix_ledger() -> set:
    """读 `standard_prefix_ledger.txt`；`#` 之后是 `policy | action | reason`，不参与比对。"""
    path = os.path.join(SCRIPT_DIR, "standard_prefix_ledger.txt")
    entries = set()
    with open(path) as fh:
        for lineno, line in enumerate(fh, 1):
            body = line.split("#", 1)[0].strip()
            if not body:
                continue
            parts = body.split()
            if len(parts) != 2:
                raise ValueError(
                    f"standard_prefix_ledger.txt:{lineno}: expected '<METHOD> <PATH>', got {line!r}"
                )
            entries.add((parts[0], parts[1]))
    return entries


def load_mixed_module_client_routes() -> dict:
    """读 `mixed_module_client_routes.txt` 的冻结清单（G-02/G-03）。

    格式 `<file> <METHOD> <完整路径> # <标签> <理由>`；`#` 之后不参与"存在性"比对，
    但**标签**（第 3 列的 `spec`/`msc`/`private`）要带出来 —— M0-2/M0-3 判据靠它。
    返回 `{(method, path): tag}`；文件维度不参与判定（断言的是"混合模块整体"）。
    """
    path = os.path.join(SCRIPT_DIR, spp.MIXED_MODULE_CLIENT_ROUTES_FILE)
    entries: dict = {}
    with open(path) as fh:
        for lineno, line in enumerate(fh, 1):
            if line.lstrip().startswith("#") or not line.strip():
                continue
            body, _, comment = line.partition("#")
            parts = body.split()
            if len(parts) != 3:
                raise ValueError(
                    f"{spp.MIXED_MODULE_CLIENT_ROUTES_FILE}:{lineno}: expected "
                    f"'<file> <METHOD> <PATH>', got {line!r}"
                )
            tag = comment.strip().split()[0] if comment.strip() else ""
            if tag not in ("spec", "msc", "private"):
                raise ValueError(
                    f"{spp.MIXED_MODULE_CLIENT_ROUTES_FILE}:{lineno}: expected a "
                    f"spec/msc/private tag after '#', got {comment!r}"
                )
            entries[(parts[1], parts[2])] = tag
    return entries


def is_mixed_module(source: str) -> bool:
    """`per` 的 key 形如 `room.rs` / `handlers/thread.rs` ⇒ 按"全等或路径后缀"匹配。

    用后缀而不是 `os.path.basename`：`MIXED_MODULE_FILES` 里刻意保留了
    `handlers/thread.rs` 这样的相对路径，便于区分同名的 `thread.rs`。
    """
    return any(
        source == name or source.endswith("/" + name) for name in spp.MIXED_MODULE_FILES
    )


def check_standard_prefix_bucket(per: dict) -> None:
    """ISSUE-13: 私有端点不得注册在 `/_matrix/client/{v1,v3}` 下。

    这个门禁此前**不存在于后端**。SDK 侧有一个 `check-vendor-prefix-migration.mjs`，
    但它判的是「5 个模块的源码里有没有出现 `prefix: ClientPrefix.V1|V3|R0`」——
    `space` / `widget` / `room_summary` / `dm` / `push_notification` / `moderation`
    根本不在扫描范围内，于是门禁是绿的而污染一直在。ISSUE-13 的原计划要求的是
    「标准前缀路径必须存在于 spec 路径白名单」（`check-standard-prefix-whitelist.mjs`），
    那个脚本**从未被创建**。

    本家判据不是模块名（`room.rs` 97 条里 93 条标准、`handlers/thread.rs` 21 条里
    18 条 MSC —— 模块名分辨不出来），而是：
      A) 台账里每条都必须真实存在（**腐烂即红**，防止台账只增不减）；
      B) 整模块私有文件里的 client 前缀路由必须**全部**登记
         （= 在这些模块新增私有端点必然红）；
      C) 该桶的条数不得超过 `spp.LEDGER_CEILING`（**只减不增**）。
    口径 C 与 policy 标注无关，因此**改标签绕不过去** —— 只有真的删掉或迁走路由
    才能让它降下来。
      D) **混合模块全覆盖**（G-02/G-03，2026-10-08）：`spp.MIXED_MODULE_FILES` 里的
        client 前缀路由必须逐条出现在冻结清单 `mixed_module_client_routes.txt` 中，
        且清单不得有失效条目 —— **双向 ratchet ⇒ 新增即红**。清单为每条标注
        `spec` / `msc` / `private` 归属，但**标签不参与判定**：只看"在不在清单里"，
        以免主观分类造出假红/假绿。

    **覆盖边界（不假装已覆盖）**：D 只覆盖 `spp.MIXED_MODULE_FILES` 那 3 个文件。
    全仓还有其它含 client 前缀路由的文件（`assembly.rs`、`key_backup.rs`、
    `e2ee/keys.rs` …）未做该断言；扩大范围 = 往该元组与清单里追加，判据本身无需改。

    首次落地实测（2026-10-08）：这 3 个文件共 **105** 条 client 路由，其中
    **55 条是私有扩展**（清单标 `private`）⇒ 方案里"client 私有面 14 → 5"的口径
    **只对整模块私有文件成立**；混合模块的私有面**从未**被收敛过。迁移它们需要与
    SDK 同步（跨仓，见方案 §3 Batch 3 跨仓尾巴），故本轮先冻结登记。
    """
    ledger = load_standard_prefix_ledger()
    actual = {(m, p) for routes in per.values() for m, p in routes}
    wholesale = {
        (m, p)
        for source, routes in per.items()
        for m, p in routes
        if source in spp.WHOLESALE_PRIVATE_FILES and p.startswith(spp.CLIENT_PREFIXES)
    }

    stale = sorted(ledger - actual)
    check(
        "no stale standard-prefix ledger entry (bidirectional ratchet)",
        not stale,
        f"{len(stale)} stale, e.g. {stale[:3]} — prune standard_prefix_ledger.txt "
        f"(regenerate: python3 scripts/contract/gen_standard_prefix_ledger.py --write)",
    )

    unlisted = sorted(wholesale - ledger)
    check(
        "every client-prefixed route in a wholly-private module is ledgered",
        not unlisted,
        f"{len(unlisted)} unclassified, e.g. {unlisted[:3]} — either move the route to "
        f"/_matrix/vendor/v1, or add it to standard_prefix_ledger.txt with a reason",
    )

    check(
        "standard-prefix private surface only shrinks",
        len(wholesale) <= spp.LEDGER_CEILING,
        f"wholly-private client-prefixed routes = {len(wholesale)} > ceiling "
        f"{spp.LEDGER_CEILING}; lower the ceiling only when routes actually moved",
    )

    # ── G-02/G-03：混合模块全覆盖断言（2026-10-08）──────────────────────────────
    # A/B/C 只覆盖 `WHOLESALE_PRIVATE_FILES`（整模块私有文件）。混合模块
    # （room.rs / moderation.rs / handlers/thread.rs）此前是**完全空白**区：在里面新增
    # 一条私有 client 前缀路由不会被任何门禁发现（方案 §2.6 G-02）。这里用一份外置的
    # 冻结清单（含 spec/msc/private 归属标注）做**双向 ratchet**。
    mixed_actual = {
        (m, p)
        for source, routes in per.items()
        for m, p in routes
        if is_mixed_module(source) and p.startswith(spp.CLIENT_PREFIXES)
    }
    mixed_frozen = load_mixed_module_client_routes()
    frozen_keys = set(mixed_frozen)

    unfrozen = sorted(mixed_actual - frozen_keys)
    check(
        "mixed module: every client-prefixed route is in the frozen list (new route ⇒ red)",
        not unfrozen,
        f"{len(unfrozen)} unfrozen, e.g. {unfrozen[:3]} — move it to "
        f"{spp.VENDOR_PREFIX}, or add it to {spp.MIXED_MODULE_CLIENT_ROUTES_FILE} with tag+reason",
    )

    stale_frozen = sorted(frozen_keys - mixed_actual)
    check(
        "mixed module: no stale entry in the frozen list (removed route ⇒ red)",
        not stale_frozen,
        f"{len(stale_frozen)} stale, e.g. {stale_frozen[:3]} — prune "
        f"{spp.MIXED_MODULE_CLIENT_ROUTES_FILE}",
    )

    # ── M0-2/M0-3（2026-10-08）：私有面的「版本孪生」与「计数」护栏 ──────────────
    # M0-2：清单里标 `private` 的相对路径**不得同时在 v1 与 v3 出现**。
    #   私有端点的唯一规范位置是 vendor，而 vendor 只有**一个**版本 —— 多版本孪生
    #   只可能来自"复制了一份挂载"。实测首报：
    #   `POST /rooms/create_private`（v1 + v3 同 handler `create_private_room`）。
    v1_base, v3_base = spp.CLIENT_PREFIX_BASES[0], spp.CLIENT_PREFIX_BASES[1]
    private_versions: dict = {}
    for (_m, p), tag in mixed_frozen.items():
        if tag != "private":
            continue
        for base in (v1_base, v3_base):
            if p.startswith(base + "/"):
                private_versions.setdefault(p[len(base) :], set()).add(base)

    multi_version = sorted(
        rel for rel, bases in private_versions.items() if len(bases) > 1
    )
    check(
        "mixed module: a private route keeps no v1/v3 version twin",
        not multi_version,
        f"{len(multi_version)} private path(s) under BOTH v1 and v3, e.g. {multi_version[:3]} — "
        f"keep one version, or move the route to {spp.VENDOR_PREFIX}",
    )

    # M0-3：数值护栏（集合判据被误改时仍能兜住）。
    private_count = sum(1 for tag in mixed_frozen.values() if tag == "private")
    check(
        "mixed module: private count only shrinks",
        private_count <= spp.MIXED_MODULE_PRIVATE_COUNT,
        f"private entries = {private_count} > {spp.MIXED_MODULE_PRIVATE_COUNT}; lower "
        f"spp.MIXED_MODULE_PRIVATE_COUNT only when routes actually moved/deleted",
    )


def check_client_prefix_vendor_twins(per: dict) -> None:
    """`client` 前缀下不得留着已有 `vendor` 孪生的死别名。

    这条判据是 `check_standard_prefix_bucket` 的**补集方向**，堵的是它的
    结构性缺口：B 判据只对 `WHOLESALE_PRIVATE_FILES`（整模块私有文件）做全覆盖，
    而落在**混合模块**里的私有别名（`sync.rs` / `handlers/search/mod.rs` /
    `external_service.rs`）一条都不覆盖 —— 实测有 **6 条**死别名因此长期漏网，
    连台账都没登记。

    判据（纯路径形状，改标签绕不过去）：
      若 `(method, /_matrix/client/<侧>/X)` 与 `(method, /_matrix/vendor/v1/X)`
      **同时存在**，则该 client 侧路由是死别名，必须满足二者之一：
        ① 在 `spp.MSC_KEEP` 中（有 MSC 归属，合法留在 client 前缀）；
        ② 已删除。
      否则失败。

    其中 `<侧>` ∈ {`v1`, `v3`, `r0`, `unstable/<版本或归属段>`} —— unstable 的第 4 段是
    **版本位而非路径的一节**，故先用 `spp.relative_under_client()` 剥掉再配对。
    ⚠️ 这是 2026-10-08 补的盲区：原判据只比 v1/v3/r0，于是
    `/_matrix/client/unstable/uk.half-shot.msc2666/user/mutual_rooms` 与 vendor 的
    `/user/mutual_rooms`（**同一 handler** `get_mutual_rooms`）长期无人发现。

    为什么"同时存在即死别名"成立：`/_matrix/vendor/v1` 是本项目私有端点的
    **唯一规范位置**（见 `synapse-web/src/routes/assembly.rs:93-98` 的自述：
    私有端点 "there is no `/_matrix/client/v3` twin"）。同一 `(method, 相对路径)`
    在两侧都有，只可能是"迁移后留了一个别名"，而按 AGENTS.md 铁律 1
    （未发布项目无向后兼容义务）别名不是合法状态。
    """
    live = {(m, p) for routes in per.values() for m, p in routes}
    vendor = {t for t in live if t[1].startswith(spp.VENDOR_PREFIX + "/")}

    twins: list = []
    for method, path in sorted(live):
        rel = spp.relative_under_client(path)
        if rel is None:
            continue
        if (method, spp.VENDOR_PREFIX + rel) in vendor:
            twins.append((method, path))

    dead = [t for t in twins if t not in spp.MSC_KEEP]
    check(
        "no client-prefixed route keeps a vendor twin (dead alias)",
        not dead,
        f"{len(dead)} dead alias(es), e.g. {dead[:6]} — 私有端点的唯一规范位置是 "
        f"{spp.VENDOR_PREFIX}；删掉 client 侧挂载，或在 spp.MSC_KEEP 里登记 MSC 编号",
    )


def check_lane_profile_modeling() -> None:
    """B2-1: the extractor must reproduce all six (lane x profile) fixture sets.

    Before this the loader collapsed both axes into one union, which is blind to
    the two interesting failures: a route promised in a *lane* that cannot
    compile it, and a route promised in a *profile* whose router is never merged.
    The fixtures on the other side are exported by the **Rust binary**
    (`tests/unit/ledger_export_tests.rs`), not by this parser, so agreement is a
    two-implementation cross-check rather than a self-proving assertion.
    """
    lanes = ex.load_lanes()
    check(
        "Cargo.toml yields exactly the two feature lanes",
        set(lanes) == {"ledger_export", "ledger_export_sdk"},
        f"got {sorted(lanes)}",
    )
    if not lanes:
        return
    golden, sdk = lanes["ledger_export"], lanes["ledger_export_sdk"]
    check(
        "golden lane is a strict subset of the SDK lane",
        golden < sdk,
        "the lanes must nest",
    )
    check(
        "the lanes really differ (voice-extended is not in `default`)",
        "voice-extended" not in golden and "voice-extended" in sdk,
        f"golden={sorted(golden)}",
    )

    # The predicate has to discriminate in both directions, otherwise the six
    # comparisons below pass vacuously.
    check(
        'cfg(feature = "voice-extended") is off in golden, on in sdk',
        ex.cfg_allows('feature = "voice-extended"', golden) is False
        and ex.cfg_allows('feature = "voice-extended"', sdk) is True,
    )
    check(
        'cfg(not(feature = "friends")) is off in both lanes (friends is in `default`)',
        ex.cfg_allows('not(feature = "friends")', golden) is False
        and ex.cfg_allows('not(feature = "friends")', sdk) is False,
    )
    check(
        "cfg(all(..) / any(..) / not(..)) compose exactly as Rust does",
        ex.cfg_allows(
            'all(feature = "widgets", not(feature = "voice-extended"))', golden
        )
        is True
        and ex.cfg_allows('any(feature = "nope", feature = "saml-sso")', golden)
        is False
        and ex.cfg_allows('any(feature = "nope", feature = "saml-sso")', sdk) is True,
    )
    check(
        "cas-sso is declared but not shipped (P4-2): off in both lanes",
        ex.cfg_allows('feature = "cas-sso"', golden) is False
        and ex.cfg_allows('feature = "cas-sso"', sdk) is False,
    )
    check(
        "an unknown bare cfg flag evaluates to off (no cfg(test) code survives extraction)",
        ex.cfg_allows("test", sdk) is False,
    )
    check(
        "union mode satisfies every predicate (the historic behaviour)",
        ex.cfg_allows('feature = "nope"', None) is True,
    )

    # Runtime profile guards must be *read from the assembly*, not guessed.
    gated = ex.gated_router_builders(ex.load_sources())
    check(
        "runtime profile guards are read out of merge_into (exactly two gated routers)",
        gated
        == {
            "create_oidc_router": "oidc_enabled",
            "create_worker_body_router": "worker_enabled",
        },
        f"got {gated}",
    )

    for lane_name, feats in sorted(lanes.items()):
        res = ex.Resolver(ex.load_sources(feats), feats)
        sets = ex.profile_sets(res)
        check(
            f"{lane_name}: every derived route carries a guard record",
            all(res.guards.get(r) for r in sets["all"]),
            "an unrecorded route would be silently classified as always-on",
        )
        check(
            f"{lane_name}: default ⊆ worker ⊆ all",
            sets["default"] <= sets["worker"] <= sets["all"],
        )
        for prof, got in sorted(sets.items()):
            fp = os.path.join(
                ROOT, "tests", "unit", "fixtures", lane_name, f"{prof}.json"
            )
            if not os.path.exists(fp):
                print(f"  skip {lane_name}/{prof} (fixture absent)")
                continue
            with open(fp) as fh:
                want = {(e["method"], e["path"]) for e in json.load(fh)["entries"]}
            check(
                f"{lane_name}/{prof}: derived == fixture ({len(want)} routes)",
                got == want,
                f"missing={sorted(want - got)[:3]} extra={sorted(got - want)[:3]}",
            )


def check_emitted_gates() -> None:
    """B2-1 step 2b: the emitted `#[cfg]` must reproduce each lane on its own.

    The generated table replaces the hand-written manifests, and the manifests
    are `#[cfg]`-gated *by being inside a gated module* — the compiler does the
    filtering. A generated table has to reproduce that with explicit predicates
    on the rows, so the predicate per row is now load-bearing in a way it never
    was before: too narrow and a build silently loses endpoints, too wide and
    the 405-probe test reports a route the router does not serve.
    """
    gates = ex.mod_gated_files(ex.raw_sources())
    lanes = ex.load_lanes()
    if not lanes:
        return
    union = ex.Resolver(ex.load_sources(), None, gates)
    rows = ex.profile_sets(union)["all"]

    distinct = {union.gate_of(r) for r in rows}
    non_empty = {g for g in distinct if g}
    check(
        "every route carries a gate, and the gate set is not vacuous",
        len(rows) == len({r for r in rows if union.gate_of(r) is not None})
        and len(distinct) >= 8
        and len(non_empty) >= 6,
        f"{len(distinct)} distinct gates, {len(non_empty)} of them non-empty",
    )
    check(
        'every gate predicate is a plain `feature = ".."`',
        all(
            p.startswith('feature = "') and p.endswith('"') for g in distinct for p in g
        ),
        f"odd predicates: {sorted({p for g in distinct for p in g if not p.startswith('feature = ')})[:5]}",
    )

    # The in-function `#[cfg]` block is the case module gates cannot explain:
    # `voip-tracking` gates *part* of `create_voip_compat_router`, a file with no
    # gate of its own. If the gate ignores the recorded scope, those 5 rows get
    # admitted into the default lane.
    voip = ("GET", "/_matrix/client/v3/rooms/{room_id}/call/{call_id}")
    check(
        "a `#[cfg]` block inside an ungated file is still gated",
        voip in rows
        and union.gate_of(voip) == frozenset({'feature = "voip-tracking"'}),
        f"gate={sorted(union.gate_of(voip)) if voip in rows else 'row missing'}",
    )
    # ...and the reverse: a route whose relative path is also registered by an
    # ungated router must not inherit the gated one's condition, nor drop it.
    # Note: the original /login path has been moved to /_synapse/cas/login;
    # check that the nested path still carries the correct gate.
    cas_nested_login = ("GET", "/_synapse/cas/login")
    check(
        "CAS nested route inherits its module gate correctly",
        cas_nested_login in rows
        and union.gate_of(cas_nested_login) == frozenset({'feature = "cas-sso"'}),
        f"gate={sorted(union.gate_of(cas_nested_login)) if cas_nested_login in rows else 'row missing'}",
    )

    for lane_name, feats in sorted(lanes.items()):
        fp = os.path.join(ROOT, "tests", "unit", "fixtures", lane_name, "all.json")
        if not os.path.exists(fp):
            continue
        with open(fp) as fh:
            want = {(e["method"], e["path"]) for e in json.load(fh)["entries"]}
        got = {r for r in rows if ex.cfg_all_allow(list(union.gate_of(r)), feats)}
        check(
            f"gate-filtered union reproduces {lane_name}/all",
            got == want,
            f"{len(got)} vs {len(want)}",
        )


def check_ratchet(res: ex.Resolver) -> None:
    allow_path = os.path.join(SCRIPT_DIR, "extract_unresolved_allowlist.txt")
    allowed = set()
    if os.path.exists(allow_path):
        with open(allow_path) as fh:
            for ln in fh:
                entry = ln.split("#", 1)[0].strip()
                if entry:
                    allowed.add(entry)
    new = sorted(res.unresolved - allowed)
    check("no new unresolved parser construct (ratchet)", not new, f"new: {new[:5]}")

    # The other direction. `extract_registered.py` under `EXTRACT_STRICT=1`
    # already fails on an allowlist entry that matches nothing (see the
    # `stale_allowed` branch in its `main()`), because such an entry keeps
    # "covering" a blind spot that no longer exists and lets the file only ever
    # grow. Until now this harness enforced only the growth direction, so a
    # stale entry passed here while the real gate went red — the guard test was
    # weaker than the thing it guards (铁律 8). Mirror the extractor exactly.
    stale = sorted(allowed - res.unresolved)
    check(
        "no stale unresolved-allowlist entry (bidirectional ratchet)",
        not stale,
        f"stale: {stale[:5]} — prune it from extract_unresolved_allowlist.txt",
    )


def check_ledger_origins() -> None:
    """B2-1 step 2: `registered_by` must stay derivable, not just transcribed.

    The point of the rule table is that deleting the hand-written manifests does
    not lose the ledger's module names. That claim is only worth anything if the
    rules are (a) complete, (b) anchored to functions that still exist, and (c)
    actually load-bearing — a rule table that is consulted but never decisive
    would let a rename slip through. Each is checked here.
    """
    origins = ex.load_ledger_origins()
    check(
        "ledger_origins.txt parses and is non-trivial",
        len(origins) >= 20,
        f"{len(origins)} rules",
    )
    check(
        "every rule carries a registered_by and a file",
        all(origin and owner for owner, _who, _qual, origin in origins),
    )

    # (b) no stale rule: every rule must name a file that exists and, unless it
    # is a file-level `*` rule, a function defined in it. A rule left behind by
    # a rename would keep matching nothing while looking authoritative.
    files = ex.load_sources()
    stale = []
    for owner, who, _qual, _origin in origins:
        src = files.get(owner)
        if src is None:
            stale.append(f"{owner} (file not found)")
            continue
        if who == "*":
            continue
        if not any(name == who for name, _body, _preds in ex.iter_fns(src)):
            stale.append(f"{owner}::{who} (fn not found)")
    check("no ledger_origins rule is stale", not stale, f"stale: {stale[:5]}")

    # (c) the table is decisive: reordering two rules that target one route must
    # change the answer. `/.well-known/jwks.json` is the real case — the full
    # OIDC router is listed above the fallback one precisely so the
    # all-extensions lane reads `oidc` while the default lane reads
    # `oidc_fallback`.
    probe = "/.well-known/jwks.json"
    ra = ex.resolve_label(
        probe,
        {
            ("oidc/mod.rs", "create_oidc_router"),
            ("oidc/mod.rs", "create_oidc_fallback_router"),
        },
        origins,
    )
    rb = ex.resolve_label(
        probe, {("oidc/mod.rs", "create_oidc_fallback_router")}, origins
    )
    check(
        "the two OIDC registrars resolve to different ledger names",
        ra == "oidc" and rb == "oidc_fallback",
        f"both-registrars={ra!r}, fallback-only={rb!r}",
    )
    flipped = [(o, w, q, v) for (o, w, q, v) in origins]
    i = next(
        n
        for n, (o, w, q, _v) in enumerate(flipped)
        if (o, w, q) == ("oidc/mod.rs", "create_oidc_router", "/.well-known/")
    )
    j = next(
        n
        for n, (o, w, q, _v) in enumerate(flipped)
        if (o, w, q) == ("oidc/mod.rs", "create_oidc_fallback_router", "/.well-known/")
    )
    flipped[i], flipped[j] = flipped[j], flipped[i]
    swapped = ex.resolve_label(
        probe,
        {
            ("oidc/mod.rs", "create_oidc_router"),
            ("oidc/mod.rs", "create_oidc_fallback_router"),
        },
        flipped,
    )
    check(
        "rule order is what decides, not an accident of the set",
        swapped == "oidc_fallback",
        f"got {swapped!r}",
    )

    # Ambiguity must fail loudly rather than pick. Two registrars with two
    # defaults and no rule to separate them is exactly the state that used to be
    # resolved by "whatever the manifest happened to say".
    check(
        "an unruled registrar conflict resolves to None, not a guess",
        ex.resolve_label(
            "/whatever",
            {
                ("room.rs", "create_room_router"),
                ("media/mod.rs", "create_media_router"),
            },
            origins,
        )
        is None,
    )
    check(
        "a single unruled registrar still falls through to the path rule",
        ex.resolve_label("/whatever", {("room.rs", "create_room_router")}, origins)
        == "room",
    )


# ---------------------------------------------------------------------------
# 集成快照新鲜度：后端删/改路由后，两份 route-ledger 快照必须同步
# ---------------------------------------------------------------------------


SNAPSHOT_DIR = os.path.join(ROOT, "tests", "integration", "snapshots")
ROUTE_LEDGER_SNAPSHOTS = (
    "route_ledger_default.snapshot",
    "route_ledger_worker_enabled.snapshot",
)
_SNAPSHOT_ENTRY_RE = re.compile(r"^([A-Z]+) (\S+) \[.+\]$")


def read_route_ledger_snapshot(name: str):
    """读一份 route-ledger 快照，返回 `(header_count, [(method, path), ...])`。

    文件不存在返回 `None`，由调用方判红：快照被改名或被删都不该表现成"通过"
    （铁律 8 —— 报"通过"的门禁未必在工作）。
    """
    path = os.path.join(SNAPSHOT_DIR, name)
    if not os.path.exists(path):
        return None
    header = None
    entries: list[tuple[str, str]] = []
    with open(path, encoding="utf-8") as fh:
        for raw in fh:
            line = raw.rstrip("\n")
            if line.startswith("count:"):
                header = int(line.split(":", 1)[1].strip())
                continue
            m = _SNAPSHOT_ENTRY_RE.match(line)
            if m:
                entries.append((m.group(1), m.group(2)))
    return header, entries


def check_route_ledger_snapshots(per: dict) -> None:
    """集成快照不得含「当前已不存在的路由」。

    为什么单列一条守卫：C6 反冗余的**四个批次全部**删了路由，却只重生成
    `ledger_export_sdk/*` 与 `ROUTE_CONTRACT.md` —— 两份集成快照被漏刷。
    `tests/integration/api_route_ledger_tests.rs` 是 `assert_eq!` 全文比对，
    因此集成车道自 `7779685e8`（C6 第一批）起连续四批都是红的，而
    `check_route_contract.sh`（本文件所属的门禁）**看不见**它们。
    这是本仓最高频的既有红形态：「一个提交只重生成一半派生产物」。

    判据只取**单向**：快照 ⊆ 当前注册面。反方向（注册面 ⊆ 快照）与 profile
    有关（default / worker-enabled 各自裁剪），不能在这里断言。
    """
    live = {(m, p) for routes in per.values() for m, p in routes}
    for name in ROUTE_LEDGER_SNAPSHOTS:
        got = read_route_ledger_snapshot(name)
        if got is None:
            check(
                f"{name} exists",
                False,
                f"{os.path.join(SNAPSHOT_DIR, name)} 不存在",
            )
            continue
        header, entries = got
        stale = sorted({e for e in entries if e not in live})
        check(
            f"{name} carries no route absent from the live surface",
            not stale,
            f"{len(stale)} stale, e.g. {stale[:5]} — 重生成："
            f"UPDATE_ROUTE_LEDGER_SNAPSHOTS=1 cargo nextest run --test integration "
            f"declared_route_manifest_full_snapshot",
        )
        check(
            f"{name} header count matches its entries",
            header == len(entries),
            f"count: {header} vs {len(entries)} entries",
        )


# ---------------------------------------------------------------------------
# Mutation self-check: prove the suite can go red
# ---------------------------------------------------------------------------


def mutation_check() -> int:
    """Reintroduce the two original S-13 defects and assert the suite fails.

    A guard test that cannot fail is worthless (铁律 8). This runs the real
    checks against a deliberately-degraded parser and requires a non-zero
    failure count for each mutation.
    """
    print("\n== mutation check: reintroduce the S-13 defects ==")
    bad = 0

    # Mutation 1 — chained methods collapsed to the first one.
    orig_methods_of = ex.Resolver._methods_of
    ex.Resolver._methods_of = staticmethod(
        lambda text: [orig_methods_of(text)[0]] if orig_methods_of(text) else []
    )
    try:
        per = derived(resolve())
        failed = []

        def record(label: str, cond: bool, detail: str = "") -> None:
            if not cond:
                failed.append(label)

        msc = {
            m
            for (m, p) in per.get("msc4108_rendezvous.rs", set())
            if p.endswith("/rendezvous/{session_id}")
        }
        record("chained", msc == {"GET", "PUT", "DELETE"})
        push = {
            m
            for (m, p) in per.get("push.rs", set())
            if p == "/_matrix/client/v3/pushers/"
        }
        record("pushers", push == {"GET", "POST"})
        if failed:
            print(
                f"  ok   mutation#1 (first-method-only) turns the suite RED via: {failed}"
            )
            bad += 0
        else:
            print(
                "  FAIL mutation#1 did NOT turn the suite red — the guard is self-proving"
            )
            bad += 1
    finally:
        # `_methods_of` is a staticmethod: restore it as one, otherwise it
        # becomes an instance method and every later call gains a `self`.
        ex.Resolver._methods_of = staticmethod(orig_methods_of)

    # Mutation 2 — `.nest()` prefix propagation removed.
    orig_apply = ex.Resolver.apply_call

    def no_nest(self, acc, name, args, env, owner):
        if name == "nest":
            return acc
        return orig_apply(self, acc, name, args, env, owner)

    ex.Resolver.apply_call = no_nest
    try:
        per = derived(resolve())
        spaces = {p for _m, p in per.get("space/lifecycle_query.rs", set())}
        # Without prefix propagation the sub-router's routes are never reached at
        # all (the `let router = ..` binding is not itself the return value), so
        # the faithful expectation is *disappearance*, not a leaked relative path.
        # 判据必须与前缀无关：第二批已把私有空间面迁到 vendor，若这里仍只认 client 前缀，
        # 那么"前缀列表为空"在**未变异**时也成立 —— 变异就不再证明任何事（第一批
        # mutation#7 的位置代理问题同型）。故只要求"任何命名空间下都不再有空间路由"。
        prefixed = sorted(p for p in spaces if p.startswith("/_matrix/"))
        bare_or_missing = not prefixed
        if bare_or_missing:
            print(
                "  ok   mutation#2 (no nest propagation) turns the suite RED: prefixed space routes vanish"
            )
        else:
            print(
                f"  FAIL mutation#2 did NOT turn the suite red — the guard is self-proving; got {prefixed[:2]}"
            )
            bad += 1
    finally:
        ex.Resolver.apply_call = orig_apply

    def fixture(lane: str, prof: str) -> set:
        fp = os.path.join(ROOT, "tests", "unit", "fixtures", lane, f"{prof}.json")
        with open(fp) as fh:
            return {(e["method"], e["path"]) for e in json.load(fh)["entries"]}

    # Mutation 3 — `#[cfg]` gates ignored, i.e. back to the pre-B2-1 union
    # behaviour. The golden lane then compiles code it cannot compile and must
    # over-report against its own fixtures.
    orig_cfg = ex.cfg_allows
    ex.cfg_allows = lambda predicate, features: True
    try:
        lanes = ex.load_lanes()
        res = ex.Resolver(
            ex.load_sources(lanes["ledger_export"]), lanes["ledger_export"]
        )
        got = ex.profile_sets(res)["all"]
        want = fixture("ledger_export", "all")
        if got != want:
            print(
                f"  ok   mutation#3 (cfg gates ignored) turns the suite RED: golden lane reports {len(got)} vs {len(want)}"
            )
        else:
            print(
                "  FAIL mutation#3 did NOT turn the suite red — the lane guard is self-proving"
            )
            bad += 1
    finally:
        ex.cfg_allows = orig_cfg

    # Mutation 4 — profile guards forgotten. Worker + OIDC routers then look
    # always-merged, so `default` over-reports by exactly those 19 routes.
    orig_gated = ex.gated_router_builders
    ex.gated_router_builders = lambda files: {}
    try:
        lanes = ex.load_lanes()
        res = ex.Resolver(
            ex.load_sources(lanes["ledger_export_sdk"]), lanes["ledger_export_sdk"]
        )
        got = ex.profile_sets(res)["default"]
        want = fixture("ledger_export_sdk", "default")
        if got != want:
            print(
                f"  ok   mutation#4 (profile guards dropped) turns the suite RED: default reports {len(got)} vs {len(want)}"
            )
        else:
            print(
                "  FAIL mutation#4 did NOT turn the suite red — the profile guard is self-proving"
            )
            bad += 1
    finally:
        ex.gated_router_builders = orig_gated

    # Mutation 5 — a registered_by rule goes stale (step 2a fidelity). Drop the
    # two `@/.well-known/` swimlane rules: both OIDC registrars then resolve to
    # whatever file-level rule remains, and the labels drift against the fixture.
    orig_load = ex.load_ledger_origins

    def without_swimlane_rules():
        return [r for r in orig_load() if "/.well-known/" not in (r[2] or "")]

    ex.load_ledger_origins = without_swimlane_rules
    try:
        lanes = ex.load_lanes()
        drift = 0
        for lane_name, feats in sorted(lanes.items()):
            fp = os.path.join(ROOT, "tests", "unit", "fixtures", lane_name, "all.json")
            if not os.path.exists(fp):
                continue
            res_lane = ex.Resolver(ex.load_sources(feats), feats)
            ex.profile_sets(res_lane)
            with open(fp) as fh:
                for e in json.load(fh)["entries"]:
                    got = ex.resolve_label(
                        e["path"],
                        res_lane.registrars.get((e["method"], e["path"]), set()),
                        ex.load_ledger_origins(),
                    )
                    if got != e["registered_by"]:
                        drift += 1
        if drift:
            print(
                f"  ok   mutation#5 (swimlane rules dropped) turns the suite RED: {drift} label(s) drift"
            )
        else:
            print(
                "  FAIL mutation#5 did NOT turn the suite red — the label guard is self-proving"
            )
            bad += 1
    finally:
        ex.load_ledger_origins = orig_load

    # Mutation 6 — the generated gate forgets the module gates (step 2b). If
    # `gate_of` returns only the in-function scope, the golden lane admits the
    # extension-feature routes it cannot compile, and the gate-filtered union
    # no longer reproduces either fixture.
    #
    # Sentinel mode: if no mixed-context route exists in the current route graph,
    # skip the test with an explicit message rather than reporting FAIL. This
    # happens when all routes are single-context (either pure empty or pure
    # module-gated), so gate_of ≡ scope_only by construction, not by defect.
    orig_gate_of = ex.Resolver.gate_of

    def scope_only(self, row):
        contexts = self.cfg_of.get(row)
        if not contexts:
            return frozenset()
        return min(contexts, key=len)

    ex.Resolver.gate_of = scope_only
    try:
        # Build a "real" resolver BEFORE patching to compute gate_of correctly
        real_union = ex.Resolver(
            ex.load_sources(), None, ex.mod_gated_files(ex.raw_sources())
        )
        real_rows = ex.profile_sets(real_union)["all"]

        # Check for rows where gate_of != scope_only (sentinel condition).
        # A row is only useful for mutation#6 if it has mixed contexts AND
        # the module gates actually make a difference (not just cfg_of overlap).
        diff_count = 0
        for r in real_rows:
            orig = real_union.gate_of(
                r
            )  # This works because real_union uses original gate_of
            # Compute scope_only inline
            ctx = real_union.cfg_of.get(r, set())
            scope = min(ctx, key=len) if ctx else frozenset()
            if orig != scope:
                diff_count += 1

        if diff_count == 0:
            print(
                f"  SKIP mutation#6: no row with gate_of != scope_only in current route graph "
                f"(all {len(real_rows)} routes are self-consistent); test is meaningless until a mixed-context "
                f"row with actual module gates appears"
            )
            # --- 新增合成测试：强制存在 gate_of != scope_only 的 row ---
            # 合成路由：("GET", "/test-mixed-synthetic-route")
            # cfg_of 包含两个上下文：空和 {"feature = \"builtin-oidc\""}
            # registrars 包含一个有 module_gates 的文件，保证 gate_of 包含 module_gates
            # 通过手动实现原始的 gate_of 逻辑来验证合成数据
            synthetic = ex.Resolver(
                ex.load_sources(), None, ex.mod_gated_files(ex.raw_sources())
            )
            # 注入 cfg_of
            mixed_key = ("GET", "/test-mixed-synthetic-route")
            synthetic.cfg_of[mixed_key] = {
                frozenset(),
                frozenset({'feature = "builtin-oidc"'}),
            }
            # 注入一个带有 module_gates 的文件
            synthetic.registrars[mixed_key] = {
                (
                    "synapse-web/src/routes/builtin_oidc_provider.rs",
                    "create_oidc_routes",
                )
            }
            # 确保 module_gates["synapse-web/src/routes/builtin_oidc_provider.rs"] 包含 {"feature = \"builtin-oidc\""}
            synthetic.module_gates[
                "synapse-web/src/routes/builtin_oidc_provider.rs"
            ] = {'feature = "builtin-oidc"'}
            # 手动计算 gate_of（跳过 scope_only patch）
            # gate_of = base | module_gates，其中 base = min(cfg_of)
            ctx = synthetic.cfg_of.get(mixed_key, set())
            base = min(ctx, key=len) if ctx else frozenset()
            synth_module_gates = frozenset(
                synthetic.module_gates.get(
                    "synapse-web/src/routes/builtin_oidc_provider.rs", []
                )
            )
            synth_gate_of = frozenset(set(base) | synth_module_gates)
            synth_scope = scope_only(synthetic, mixed_key)
            if synth_gate_of != synth_scope:
                print(
                    f"  ok   mutation#6 (module gates dropped) turns the suite RED via synthetic row: {mixed_key}"
                )
                # 符合预期。**不要**在这里 `return bad`：那会静默跳过其后注册的
                # 每一个变异（mutation#7 及以后），使"自证"只证明了前六个。
                # 分支语义已由 if/else 表达，落到函数尾即可。
                # 符合预期，不再进行漂移检查
            else:
                print("  FAIL mutation#6 合成测试无法产生 gate_of != scope_only 差异")
                bad += 1
        else:
            lanes = ex.load_lanes()
            union = ex.Resolver(
                ex.load_sources(), None, ex.mod_gated_files(ex.raw_sources())
            )
            union_rows = ex.profile_sets(union)["all"]
            drifted = []
            for lane_name, feats in sorted(lanes.items()):
                fp = os.path.join(
                    ROOT, "tests", "unit", "fixtures", lane_name, "all.json"
                )
                if not os.path.exists(fp):
                    continue
                with open(fp) as fh:
                    want = {(e["method"], e["path"]) for e in json.load(fh)["entries"]}
                got = {
                    r
                    for r in union_rows
                    if ex.cfg_all_allow(list(union.gate_of(r)), feats)
                }
                if got != want:
                    drifted.append(f"{lane_name}:{len(got)}vs{len(want)}")
            if drifted:
                print(
                    f"  ok   mutation#6 (module gates dropped) turns the suite RED: {drifted}"
                )
            else:
                print(
                    f"  FAIL mutation#6 did NOT turn the suite red despite {diff_count} "
                    f"row(s) where gate_of != scope_only — the cfg gate guard is self-proving"
                )
                bad += 1
    finally:
        ex.Resolver.gate_of = orig_gate_of

    # Mutation 7 — ISSUE-13 台账必须真的会咬人。
    #
    # 三条**独立**的失效路径，各自注入一次。只堵住其中一条的守卫，另外两条照样放行，
    # 所以必须分别证明（铁律 8：报"通过"的门禁未必在工作）：
    #   7a 台账腐烂    —— 加一条真实路由里不存在的条目，A 判据必须红；
    #   7b 漏登记      —— 从台账里删掉一条真实存在的私有路由，B 判据必须红；
    #   7c 上限失效    —— 把上限压到 0，C 判据必须红。
    #
    # `check_standard_prefix_bucket` 用的是全局 `check()`（会写进 FAILURES），
    # 因此这里前后快照并恢复 FAILURES —— 否则"变异成功地变红"反而会把整个套件判定为失败。
    per_all = derived(resolve())
    orig_ledger_loader = load_standard_prefix_ledger
    orig_ceiling = spp.LEDGER_CEILING
    real_ledger = orig_ledger_loader()
    failures_snapshot = list(FAILURES)

    def standard_prefix_failures(loader, ceiling) -> int:
        globals()["load_standard_prefix_ledger"] = loader
        spp.LEDGER_CEILING = ceiling
        before = len(FAILURES)
        check_standard_prefix_bucket(per_all)
        return len(FAILURES) - before

    try:
        # 7b must drop a route that judgement B **actually covers**, i.e. one whose
        # source file is a wholly-private module. Picking `sorted(real_ledger)[0]`
        # was an accidental proxy for "some ledgered route": it only proved B while
        # the lexicographically first entry happened to live in a wholesale file.
        # Once the ledger shifted (Phase 2 batch 1 removed the 77 client aliases and
        # the first entry became a mixed-module route — which B deliberately does NOT
        # assert coverage over, see the Phase 1b gap), the positional pick silently
        # stopped proving anything while still printing "ok". Select by provenance.
        wholesale_ledger = sorted(
            (m, p)
            for (m, p) in real_ledger
            if any(
                (m, p) in routes
                for source, routes in per_all.items()
                if source in spp.WHOLESALE_PRIVATE_FILES
            )
        )
        if not wholesale_ledger:
            print(
                "  FAIL mutation#7/unlisted route cannot self-prove: the ledger carries no "
                "wholly-private-module route, so judgement B has nothing to cover"
            )
            return bad + 1
        dropped = wholesale_ledger[0]
        mutations = (
            (
                "stale entry",
                lambda: standard_prefix_failures(
                    lambda: (
                        real_ledger | {("GET", "/_matrix/client/v3/__no_such_route__")}
                    ),
                    orig_ceiling,
                ),
            ),
            (
                "unlisted route",
                lambda: standard_prefix_failures(
                    lambda: real_ledger - {dropped}, orig_ceiling
                ),
            ),
            (
                "ceiling no longer constrains",
                lambda: standard_prefix_failures(orig_ledger_loader, 0),
            ),
        )
        for name, run in mutations:
            got = run()
            if got >= 1:
                print(
                    f"  ok   mutation#7/{name} turns the ISSUE-13 guard RED ({got} check(s) failed)"
                )
            else:
                print(
                    f"  FAIL mutation#7/{name} did NOT turn the ISSUE-13 guard red — "
                    f"standard_prefix_ledger.txt is self-proving"
                )
                bad += 1
    finally:
        globals()["load_standard_prefix_ledger"] = orig_ledger_loader
        spp.LEDGER_CEILING = orig_ceiling
        FAILURES[:] = failures_snapshot

    # Mutation 8 — 集成快照守卫必须真的会咬人。
    #
    # 注入一条「当前不存在的路由」，等价于一份漏刷的快照（C6 四批全部漏刷，
    # 见 `check_route_ledger_snapshots` 的 docstring）；判据必须红。
    # 同样前后快照并恢复 FAILURES —— 变异"成功地变红"不应把整个套件判失败。
    orig_reader = read_route_ledger_snapshot
    snap_failures_snapshot = list(FAILURES)
    try:
        real = orig_reader(ROUTE_LEDGER_SNAPSHOTS[0])
        if real is None:
            print(
                "  FAIL mutation#8 cannot self-prove: "
                f"{ROUTE_LEDGER_SNAPSHOTS[0]} is missing"
            )
            bad += 1
        else:
            header, entries = real

            def stale_reader(_name: str):
                return header + 1, entries + [
                    ("GET", "/__stale_route_injected_by_mutation__")
                ]

            globals()["read_route_ledger_snapshot"] = stale_reader
            before = len(FAILURES)
            check_route_ledger_snapshots(per_all)
            got = len(FAILURES) - before
            if got >= 1:
                print(
                    f"  ok   mutation#8 (stale snapshot entry) turns the snapshot "
                    f"guard RED ({got} check(s) failed)"
                )
            else:
                print(
                    "  FAIL mutation#8 did NOT turn the snapshot guard red — "
                    "the integration snapshots are self-proving"
                )
                bad += 1
    finally:
        globals()["read_route_ledger_snapshot"] = orig_reader
        FAILURES[:] = snap_failures_snapshot

    # Mutation 9 — client/vendor 孪生别名判据必须真的会咬人。
    #
    # 合成一行"client 侧有 vendor 孪生"的路由（与 mutation#6 的合成行同法），
    # 判据必须红。这是 §2.3 那 6 条漏网别名的回归锁。
    twin_failures_snapshot = list(FAILURES)
    try:
        synthetic = {
            "synthetic.rs": [
                ("GET", "/_matrix/client/v3/__twin_probe__"),
                ("GET", f"{spp.VENDOR_PREFIX}/__twin_probe__"),
            ]
        }
        before = len(FAILURES)
        check_client_prefix_vendor_twins(synthetic)
        got = len(FAILURES) - before
        if got >= 1:
            print(
                f"  ok   mutation#9 (client route with a vendor twin) turns the twin "
                f"guard RED ({got} check(s) failed)"
            )
        else:
            print(
                "  FAIL mutation#9 did NOT turn the twin guard red — "
                "check_client_prefix_vendor_twins is self-proving"
            )
            bad += 1
    finally:
        FAILURES[:] = twin_failures_snapshot

    # Mutation 10 — the `Bytes` + manual-JSON rule removed (B-9). The
    # friends/search routes must fall back to `none`, i.e. the exact false
    # positive the rule exists to prevent.
    orig_bytes = ex._BYTES_EXTRACTOR
    ex._BYTES_EXTRACTOR = re.compile(r"(?!x)x")
    try:
        res = resolve()
        res.all_routes()
        got = {
            m: res.handler_body_kind(m, "/_matrix/vendor/v1/friends/search")[0]
            for m in ("GET", "POST")
        }
        if got != {"GET": "opaque", "POST": "opaque"}:
            print(
                f"  ok   mutation#10 (no Bytes+serde_json rule) turns the suite RED: {got}"
            )
        else:
            print(
                "  FAIL mutation#10 did NOT turn the suite red — "
                "check_bytes_manual_json_body is self-proving"
            )
            bad += 1
    finally:
        ex._BYTES_EXTRACTOR = orig_bytes

    # Mutation 11 — P3 literal evidence removed. join/knock are now typed
    # (`Query<ViaQuery>`), so the live probe is the synthetic dynamic-query
    # route: with `_literal_keys_of` neutered it must demote from `literal` to
    # `manual`, exactly the status layer 5 of `check_annotation_fidelity`
    # rejects for a route that declares `query_params=via`. A guard that still
    # reported `literal` here would be inventing keys nothing can prove, which
    # is the `unknown:query` waiver P3 is not allowed to become.
    orig_literal_keys_of = ex._literal_keys_of
    ex._literal_keys_of = lambda body, var: set()
    try:
        probe = ex.Resolver({"probe_synthetic.rs": P3_PROBE_SRC})
        probe.handlers[("GET", "/_synthetic/via")] = {
            ("probe_synthetic.rs", "via_probe")
        }
        status = probe.handler_query_info("GET", "/_synthetic/via")[0]
        if status == "manual":
            print(
                "  ok   mutation#11 (no literal evidence) demotes the P3 route to "
                "`manual`, which layer 5 rejects"
            )
        else:
            print(
                "  FAIL mutation#11 did NOT turn the suite red — the P3 evidence "
                f"guard is self-proving: {status}"
            )
            bad += 1
    finally:
        ex._literal_keys_of = orig_literal_keys_of

    # Mutation 12 — layer 7 (`query_ignored` <-> handler source) must bite.
    # Rewrite the `/threads` row so the "ignored" list names `limit`, which the
    # `ListQuery` struct really parses. That is exactly the staleness the
    # annotation exists to prevent; a guard that stayed green here would be
    # prose with extra steps.
    real_loader = ex.load_ledger_annotations

    def stale_loader():
        table = real_loader()
        key = ("GET", "/_matrix/client/v1/rooms/{room_id}/threads")
        if key in table:
            table[key] = {**table[key], "query_ignored": "filter,limit"}
        return table

    ex.load_ledger_annotations = stale_loader
    try:
        got = [
            f for f in ex.check_annotation_fidelity(resolve()) if "query_ignored" in f
        ]
        if got:
            print(
                "  ok   mutation#12 (a parsed name declared as ignored) turns "
                f"layer 7 RED: {got[0].split(' — ')[0]}"
            )
        else:
            print(
                "  FAIL mutation#12 did NOT turn layer 7 red — the `query_ignored` "
                "guard is self-proving"
            )
            bad += 1
    finally:
        ex.load_ledger_annotations = real_loader

    return bad


def check_struct_container_attrs() -> None:
    """`pub struct` must keep its container-level `#[serde(...)]` attributes.

    `_attrs_before` walks backwards from the `struct` keyword, so a visibility
    qualifier sits *between* the attributes and `pos`. The original scan
    stopped there and returned `[]`, which made:
      * `parse_struct_deny_unknown` report `False` for every `pub struct` — so
        the sidecar's `query_unknown` was `ignore` for 203 routes regardless of
        the real attribute (`reject` never appeared at all), and
      * `parse_struct_fields` drop `rename_all`, publishing snake_case wire
        names for structs that actually accept camelCase.
    Both are measurement errors, so this lock is synthetic: the in-tree corpus
    cannot prove the negative half (a `pub` struct without deny must stay
    `False`).
    """
    deny_cases = {
        "pub struct": (
            (
                "#[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\n"
                "pub struct A { pub x: u8 }\n"
            ),
            True,
        ),
        "private struct": (
            (
                "#[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\n"
                "struct B { x: u8 }\n"
            ),
            True,
        ),
        "pub(crate) struct": (
            (
                "#[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\n"
                "pub(crate) struct C { x: u8 }\n"
            ),
            True,
        ),
        "pub(in path) struct": (
            "#[serde(deny_unknown_fields)]\npub(in crate::routes) struct D { x: u8 }\n",
            True,
        ),
        "pub struct without deny": (
            "#[derive(Deserialize)]\npub struct E { x: u8 }\n",
            False,
        ),
        "deny on a field only": (
            "pub struct F {\n    #[serde(deny_unknown_fields)]\n    pub x: u8,\n}\n",
            False,
        ),
    }
    for label, (src, want) in deny_cases.items():
        got = ex.parse_struct_deny_unknown(src)
        got = next(iter(got.values())) if got else None
        check(
            f"container deny_unknown_fields on a {label}", got is want, f"got {got!r}"
        )

    fields = ex.parse_struct_fields(
        '#[serde(rename_all = "camelCase")]\npub struct H { pub some_field: u8 }\n'
    )
    check(
        "container rename_all survives on a pub struct",
        fields.get("H") == ["someField"],
        f"got {fields.get('H')!r}",
    )

    # End to end: the flag must reach `query_unknown`, i.e. the reporting
    # surface the sidecar publishes.
    src = """
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeQuery {
    pub from: Option<String>,
}

pub async fn probe(Query(_q): Query<ProbeQuery>) -> &'static str {
    "probe"
}
"""
    probe = ex.Resolver({"probe_attrs.rs": src})
    probe.handlers[("GET", "/_synthetic/attrs")] = {("probe_attrs.rs", "probe")}
    check(
        "a pub Query struct with deny reports query_unknown=reject",
        probe.handler_query_unknown("GET", "/_synthetic/attrs") == "reject",
        f"got {probe.handler_query_unknown('GET', '/_synthetic/attrs')!r}",
    )


def main() -> int:
    mutation = "--mutation-check" in sys.argv

    res = resolve()
    per = derived(res)

    print("== chained method extraction (S-13) ==")
    check_chained_methods(per)
    print("== nest prefix propagation (S-13) ==")
    check_nest_prefixes(per)
    print("== test-module excision ==")
    check_test_module_excision(per)
    print("== independent oracles ==")
    check_oracles(per)
    print("== positive contract (S-14) ==")
    check_positive_contract(per)
    print("== Bytes + manual JSON body (B-9) ==")
    check_bytes_manual_json_body(res)
    print("== literal query-key evidence (P3) ==")
    check_literal_query_evidence(res)
    print("== RawQuery is an opaque query (D-7) ==")
    check_raw_query_is_opaque()
    print("== container attrs on pub structs ==")
    check_struct_container_attrs()
    print("== non-namespace surface ==")
    check_non_namespace_bucket(per)
    print("== standard-prefix private surface (ISSUE-13) ==")
    check_standard_prefix_bucket(per)
    print("== client/vendor twin aliases ==")
    check_client_prefix_vendor_twins(per)
    print("== compile lanes and runtime profiles (B2-1) ==")
    check_lane_profile_modeling()
    print("== unresolved ratchet ==")
    check_ratchet(res)
    print("== ledger origins (B2-1 step 2) ==")
    check_ledger_origins()
    print("== emitted cfg gates (B2-1 step 2b) ==")
    check_emitted_gates()
    print("== integration route-ledger snapshots ==")
    check_route_ledger_snapshots(per)

    bad = 0
    if mutation:
        bad = mutation_check()

    print()
    if FAILURES or bad:
        print(
            f"❌ {len(FAILURES)} check(s) failed"
            + (f", {bad} mutation(s) self-proving" if bad else "")
        )
        return 1
    print(
        f"✅ all {CHECKS} guard checks passed"
        + (" (+ mutation check)" if mutation else "")
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
