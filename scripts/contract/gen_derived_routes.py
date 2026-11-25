#!/usr/bin/env python3
"""Generate `synapse-web/src/routes/derived_routes.rs` from the route extractor.

B2-3 table-driven manifest: replaces ~120 hand-copied `*_route_manifest()` helpers.
Instead of restating routes, the generator emits ONE rank-tagged table that the
extractor proved reproduces all six committed fixtures (two lanes × three profiles).

Row model (proven; see the doc comment in the emitted file):
* every row carries a `#[cfg(...)]` feature gate — rustc does the per-lane
  filtering at compile time, so the same source builds both the default and the
  `all-extensions` SDK lanes;
* every row carries a profile rank (`Always` < `Worker` < `Oidc`);
* `derived_route_manifest` keeps rows with `rank <= profile_rank(flags)`, then
  de-duplicates by `(method, path)` retaining the highest rank. That reproduces
  the two `/.well-known/{openid-configuration,jwks.json}` OIDC-collision twins
  exactly (default lane → `oidc_fallback`, SDK lane → `oidc`).

Usage:
    python3 scripts/contract/gen_derived_routes.py
    python3 scripts/contract/gen_derived_routes.py --check      # drift gate (CI)
    python3 scripts/contract/gen_derived_routes.py --bootstrap  # route-change only

The generator refuses to emit unless the reconstructed table matches every fixture
in both lanes (see `verify_fixtures`).

`--bootstrap` exists because that refusal is circular when the ROUTE SURFACE itself
changes: the fixtures are rendered *from* these tables (`synapse_ledger_export` reads
`declared_ledger_all()`), so a genuine add/remove can never satisfy `verify_fixtures()`
until the tables are rewritten first. The route-change sequence is therefore:

    python3 scripts/contract/gen_derived_routes.py --bootstrap   # tables; check stays RED
    scripts/generate_sdk_ledger_fixtures.sh                      # SDK lane fixtures
    cargo run --bin synapse_ledger_export -- --profile=... ...    # golden lane fixtures
    python3 scripts/contract/gen_derived_routes.py --check        # certifies the pair

Only the final `--check` certifies the result; `--bootstrap` merely breaks the cycle,
which is why it prints the red fidelity report instead of hiding it, and why it is
mutually exclusive with `--check`.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import sys

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(SCRIPT_DIR))
_spec = importlib.util.spec_from_file_location(
    "extract_registered", os.path.join(SCRIPT_DIR, "extract_registered.py")
)
ex = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ex)

LANE_DEFAULT = "ledger_export"
LANE_SDK = "ledger_export_sdk"
OUT_DATA = os.path.join(
    ROOT, "synapse-web", "src", "routes", "derived_route_table.inc.rs"
)
OUT_DATA_ALWAYS = os.path.join(
    ROOT, "synapse-web", "src", "routes", "derived_route_table_always.inc.rs"
)
OUT_DATA_WORKER = os.path.join(
    ROOT, "synapse-web", "src", "routes", "derived_route_table_worker.inc.rs"
)
OUT_DATA_OIDC = os.path.join(
    ROOT, "synapse-web", "src", "routes", "derived_route_table_oidc.inc.rs"
)
OUT = os.path.join(ROOT, "synapse-web", "src", "routes", "derived_routes.rs")

PROFILES = ["default", "worker", "all"]
PROFILE_RANK = {"Always": 0, "Worker": 1, "Oidc": 2}
PROFILE_MAX_RANK = {"default": 0, "worker": 1, "all": 2}
ALLOWED = {
    "default": {""},
    "worker": {"", "worker_enabled"},
    "all": {"", "worker_enabled", "oidc_enabled"},
}

# ---------------------------------------------------------------------------
# Row model
# ---------------------------------------------------------------------------


def _build_lane(feats):
    srcs = ex.load_sources(feats)
    return ex.Resolver(srcs, feats, ex.mod_gated_files(dict(srcs)))


def _guard_label(cfg_set):
    """Map a `cfg_of` context to the closest profile guard name.

    The extractor stores raw predicate strings in `cfg_of`, but for the runtime
    filter we only need to know *which* feature flag is the narrowest one that
    enabled the row.  An unknown label falls back to the empty string `""`
    because *every* profile allows `""`; the tightest context still wins via
    `max(ok, key=len)`.
    """
    v = "".join(sorted(cfg_set))
    return {
        "worker_enabled": "worker_enabled",
        "worker_enabled+oidc": "worker_enabled+oidc",
        "oidc_enabled": "oidc_enabled",
    }.get(v, "")


def build_rows():
    lanes = ex.load_lanes()
    feats_sdk = frozenset(lanes[LANE_SDK])
    feats_gold = frozenset(lanes[LANE_DEFAULT])

    # 派生表描述的是**编译器能看到的全部注册面**，运行期是否注册由
    # `#[cfg(feature = "…")]` 决定。P4-2 把 `cas-sso` 从 `all-extensions` 移除后，
    # sdk lane 不再包含 CAS 行；若仍按 lane 建表，显式 `--features cas-sso`
    # 构建就会因为表里没有这些行而静默失效（路由永远不注册）。
    res_sdk = _build_lane(ex.all_declared_features())
    PROFS_SDK = ex.profile_sets(res_sdk)
    origins = ex.load_ledger_origins()
    annotations = ex.load_ledger_annotations()

    def label(t, prof):
        regs = res_sdk.registrars.get(t, set())
        active = {
            (f, fn) for (f, fn) in regs if res_sdk.gated.get(fn, "") in ALLOWED[prof]
        }
        return ex.resolve_label(t[1], active, origins)

    def gate_for(t, prof):
        ctxs = res_sdk.cfg_of.get(t, set()) or {frozenset()}
        ok = [c for c in ctxs if _guard_label(c) in ALLOWED[prof]]
        return max(ok, key=lambda c: (len(c), sorted(c))) if ok else frozenset()

    def row_profile(t):
        if t in PROFS_SDK["default"]:
            return "Always"
        if t in PROFS_SDK["worker"]:
            return "Worker"
        return "Oidc"

    def cfg_of(t):
        return frozenset(res_sdk.gate_of(t))

    def ann_for(t):
        return annotations.get((t[0], t[1]), {})

    def query_params_of(t):
        """The declared wire names, as a tuple (empty when unannotated)."""
        raw = ann_for(t).get("query_params")
        return tuple(raw.split(",")) if raw else ()

    rows = set()
    for t in PROFS_SDK["all"]:
        rp = row_profile(t)
        prof_name = {"Always": "default", "Worker": "worker", "Oidc": "all"}[rp]
        lbl = label(t, prof_name)
        if lbl is None:
            raise SystemExit(
                f"gen_derived_routes: undecidable label for {t} (profile={prof_name})"
            )
        cfg = cfg_of(t)
        ann = ann_for(t)
        rows.add(
            (
                t[0],
                t[1],
                lbl,
                cfg,
                PROFILE_RANK[rp],
                ann.get("auth"),
                ann.get("rate_limit_exempt", False),
                query_params_of(t),
            )
        )

    # Collision twins: same (method, path) served at a higher profile with a
    # different registered_by (the two /.well-known OIDC routes). Emit an extra
    # row at the higher rank, gated to the lane that actually compiles it.
    for rp, prof_h in (("Worker", "worker"), ("Oidc", "all")):
        for t in PROFS_SDK["all"]:
            if row_profile(t) != "Always":
                continue
            a = label(t, "default")
            b = label(t, prof_h)
            if a == b:
                continue
            cfg = gate_for(t, prof_h)
            ann = ann_for(t)
            rows.add(
                (
                    t[0],
                    t[1],
                    b,
                    cfg,
                    PROFILE_RANK[rp],
                    ann.get("auth"),
                    ann.get("rate_limit_exempt", False),
                    query_params_of(t),
                )
            )

    # Same-rank collision guard. The emitted `derived_route_manifest` de-dups by
    # `(method, path)` keeping the highest rank and *silently drops* the loser.
    # That silent drop is precisely how a route can go dead without anyone
    # noticing (the key_backup class of bug), and it also makes the runtime
    # `RouteLedger::validate()` duplicate branch structurally unreachable. Catch
    # it here at codegen time instead: two *different* registered_by labels
    # claiming the same `(method, path)` at the same rank is a genuine conflict.
    # The sanctioned `/.well-known` OIDC twin lives at a *different* rank
    # (`Always` vs `Oidc`), so it is unaffected.
    at_rank: dict[tuple[str, str, int], str] = {}
    for method, path, lbl, _cfg, rank, *_rest in rows:
        prev = at_rank.get((method, path, rank))
        if prev is not None and prev != lbl:
            raise SystemExit(
                f"gen_derived_routes: route conflict — {method} {path} is claimed "
                f"at rank {rank} by two modules: {prev!r} and {lbl!r}. The "
                f"(method, path) de-dup would silently drop one; fix the route "
                f"surface instead of letting a route disappear."
            )
        at_rank[(method, path, rank)] = lbl

    rows = sorted(rows, key=lambda r: (r[1], r[0], r[2], r[4], tuple(sorted(r[3]))))
    return rows, feats_gold, feats_sdk


# ---------------------------------------------------------------------------
# Self-verification: reconstruct each fixture's (method,path)->label from the
# rows exactly as the Rust code will, and compare against the committed files.
# ---------------------------------------------------------------------------


def reconstruct(rows, cfgset, prof):
    max_rank = PROFILE_MAX_RANK[prof]
    best = {}  # (m,p) -> (rank, label)
    for m, p, lbl, cfg, rank, _auth, _exempt, _query in rows:
        if cfg and not ex.cfg_all_allow(list(cfg), cfgset):
            continue
        if rank > max_rank:
            continue
        key = (m, p)
        if key in best and best[key][0] >= rank:
            continue
        best[key] = (rank, lbl)
    return {k: v[1] for k, v in best.items()}


def verify_fixtures(rows, feats_gold, feats_sdk):
    fails = []
    for lane, cfgset in ((LANE_DEFAULT, feats_gold), (LANE_SDK, feats_sdk)):
        for prof in PROFILES:
            fp = os.path.join(ROOT, "tests", "unit", "fixtures", lane, f"{prof}.json")
            with open(fp, encoding="utf-8") as fh:
                entries = json.load(fh)["entries"]
            want = {(e["method"], e["path"]): e["registered_by"] for e in entries}
            got = reconstruct(rows, cfgset, prof)
            if set(want) != set(got):
                fails.append(
                    f"{lane}/{prof}: tuple set mismatch (missing={sorted(set(want) - set(got))[:3]} extra={sorted(set(got) - set(want))[:3]})"
                )
                continue
            mism = {k: (got[k], want[k]) for k in want if got.get(k) != want[k]}
            if mism:
                fails.append(
                    f"{lane}/{prof}: label mismatch on {len(mism)} routes: {list(mism.items())[:3]}"
                )
    return fails


# ---------------------------------------------------------------------------
# Rust emission helpers
# ---------------------------------------------------------------------------

_METHOD = {
    "GET": "GET",
    "POST": "POST",
    "PUT": "PUT",
    "DELETE": "DELETE",
    "PATCH": "PATCH",
    "HEAD": "HEAD",
    "OPTIONS": "OPTIONS",
}
_RANK = {0: "RouteProfile::Always", 1: "RouteProfile::Worker", 2: "RouteProfile::Oidc"}


def _s(s):
    return json.dumps(s, ensure_ascii=False)


def _row_rust(row):
    """One push statement, wrapped in `#[cfg]` when the row is feature-gated."""
    method, path, lbl, cfg, rank, auth, exempt, query = row
    meth = f"axum::http::Method::{_METHOD[method]}"
    auth_s = f"            .with_auth({_s(auth)})\n" if auth else ""
    rate_s = "            .with_rate_limit_exempt(true)\n" if exempt else ""
    query_s = (
        "            .with_query_params(&["
        + ", ".join(_s(name) for name in query)
        + "])\n"
        if query
        else ""
    )
    push = (
        "    {\n"
        "        let e = RouteEntry::new(\n"
        f"            {meth},\n"
        f"            {_s(path)},\n"
        f"            {_s(lbl)},\n"
        "        )\n"
        f"{auth_s}{rate_s}{query_s}"
        "        ;\n"
        f"        rows.push(DerivedRoute {{ entry: e, rank: {_RANK[rank]} }});\n"
        "    }\n"
    )
    if cfg:
        preds = sorted(cfg)
        attr = (
            "#[cfg(all(" + ", ".join(preds) + "))]\n"
            if len(preds) > 1
            else f"#[cfg({preds[0]})]\n"
        )
        return attr + push
    return push


def _rustfmt(text):
    """Format `text` with the repo's rustfmt, or raise.

    A silent fallback is a trap: the hand-laid text is not rustfmt-shaped, so
    falling back emits unformatted source that `scripts/check_fmt_ratchet.sh`
    then reports as debt with no code change to explain it (that is exactly how
    999 diffs accumulated in the three `derived_route_table_*.inc.rs` files).
    Fail loudly instead.
    """
    import subprocess
    import tempfile

    with tempfile.NamedTemporaryFile(
        "w", suffix=".rs", dir=os.path.dirname(OUT) or ".", delete=False
    ) as fh:
        fh.write(text)
        tmp = fh.name
    try:
        proc = subprocess.run(
            ["rustfmt", "--edition", "2021", "--emit", "stdout", tmp],
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError as exc:
        raise RuntimeError(
            f"rustfmt is required to generate {os.path.basename(OUT)} but could not be executed: {exc}"
        ) from exc
    finally:
        os.unlink(tmp)

    if proc.returncode != 0 or not proc.stdout.strip():
        raise RuntimeError(
            f"rustfmt rejected the generated table:\n{proc.stderr.strip()}"
        )

    # `rustfmt --emit stdout` prefixes the result with the source path:
    #   <abs path>:
    #   <blank>
    #   <formatted source>
    out = proc.stdout.split("\n")
    i = 0
    while i < len(out) and (out[i].rstrip().endswith(".rs:") or not out[i].strip()):
        i += 1
    formatted = "\n".join(out[i:])
    if not formatted.strip():
        raise RuntimeError("rustfmt produced no source")
    return formatted


def emit_data_per_profile(rows):
    """Generate per-profile `all_derived_X_rows()` body including cfg blocks.

    Each body is normalised through `_rustfmt` — see `emit_group`.
    """
    # Row tuple: (method, path, label, cfg, profile_rank, auth, rate_limit_exempt)
    # profile_rank is PROFILE_RANK["Always"]=0 / "Worker"=1 / "Oidc"=2 (index 4)
    always_rows = [r for r in rows if r[4] == PROFILE_RANK["Always"]]
    worker_rows = [r for r in rows if r[4] == PROFILE_RANK["Worker"]]
    oidc_rows = [r for r in rows if r[4] == PROFILE_RANK["Oidc"]]

    def emit_group(group_rows, profile_name):
        """Generate the function body for a profile group.

        The body goes through `_rustfmt` for the same reason `emit()` does: the
        three `.inc.rs` files are inside the fmt ratchet's scan surface
        (`synapse-web/**/*.rs`), so hand-laid text here is fmt debt.
        """
        if not group_rows:
            # For empty groups, we still emit a stub that returns empty Vec
            return _rustfmt(
                f"fn all_derived_{profile_name}_rows() -> Vec<DerivedRoute> {{\n"
                f"    let mut rows: Vec<DerivedRoute> = Vec::with_capacity(0);\n"
                f"    rows\n"
                f"}}"
            )

        row_lines = "".join(_row_rust(r) for r in group_rows)
        return _rustfmt(f"""fn all_derived_{profile_name}_rows() -> Vec<DerivedRoute> {{
    let mut rows: Vec<DerivedRoute> = Vec::with_capacity({len(group_rows)});
{row_lines}    rows
}}""")

    return (
        emit_group(always_rows, "always"),
        emit_group(worker_rows, "worker"),
        emit_group(oidc_rows, "oidc"),
    )


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument(
        "--check",
        action="store_true",
        help="fail (exit 1) if the committed file differs",
    )
    ap.add_argument(
        "--bootstrap",
        action="store_true",
        help=(
            "write the tables even though the fixtures do not match yet. Use ONLY "
            "when the route surface itself changed: the fixtures are rendered FROM "
            "these tables, so a real add/remove can never satisfy verify_fixtures() "
            "until the tables are rewritten first. After bootstrapping you MUST "
            "re-export BOTH fixture lanes and re-run --check; that --check run is "
            "what certifies the pair. CI only ever runs --check."
        ),
    )
    args = ap.parse_args()
    if args.check and args.bootstrap:
        ap.error("--check and --bootstrap are mutually exclusive")

    rows, feats_gold, feats_sdk = build_rows()
    fails = verify_fixtures(rows, feats_gold, feats_sdk)
    if fails:
        if not args.bootstrap:
            print("gen_derived_routes: FIXTURE FIDELITY FAILED")
            for f in fails:
                print("  -", f)
            sys.exit(1)
        # Bootstrap: the red report is EXPECTED and is printed, not hidden — the
        # fixtures are downstream of this table, so they cannot match until it is
        # rewritten. The certifying step is the `--check` run after re-exporting.
        print(
            "gen_derived_routes: --bootstrap: fixture fidelity is RED (expected for a "
            f"route-surface change; {len(fails)} of {2 * len(PROFILES)} lanes/profiles):"
        )
        for f in fails:
            print("  -", f)
        print(
            "gen_derived_routes: --bootstrap: writing the tables anyway. You MUST now "
            "re-export BOTH fixture lanes (scripts/generate_sdk_ledger_fixtures.sh + the "
            "three golden `synapse_ledger_export` runs) and then re-run --check."
        )
    else:
        print(f"gen_derived_routes: table reproduces all {len(rows)} rows.")

    # Rows that only features *outside* the shipped SDK lane compile in.
    #
    # `build_rows()` uses `all_declared_features()` because the table must also
    # serve explicit `--features cas-sso` builds (P4-2 removed `cas-sso` from
    # `all-extensions`, so the SDK fixture is 970 while the source-visible
    # surface is 984 — see ROUTE_CONTRACT.md "route-table-sdk"). An
    # `--all-features` build (what CI's `--lib` step runs) compiles those extra
    # rows in, so the derived-manifest test must subtract exactly them before
    # comparing against the SDK fixture, or it compares two different surfaces.
    sdk_keys = set()
    for prof in PROFILES:
        sdk_keys |= set(reconstruct(rows, feats_sdk, prof))
    out_of_lane = [
        r
        for r in rows
        if r[3]
        and not ex.cfg_all_allow(list(r[3]), feats_sdk)
        and (r[0], r[1]) not in sdk_keys
    ]

    # Generate per-profile data files
    always_data, worker_data, oidc_data = emit_data_per_profile(rows)

    # Generate derived_routes.rs with includes for all three profiles.
    # Normalised through `_rustfmt` for the same reason the `.inc.rs` bodies are:
    # the header/test-module templates are hand-laid text, and the committed file
    # must stay byte-identical to what rustfmt produces.
    rs_content = _rustfmt(_generate_rs_header() + _generate_test_module(out_of_lane))

    outputs = {
        OUT_DATA_ALWAYS: always_data,
        OUT_DATA_WORKER: worker_data,
        OUT_DATA_OIDC: oidc_data,
        OUT: rs_content,
    }

    if args.check:
        # Drift gate. Must not write: `scripts/contract/check_route_contract.sh`
        # calls this in `--check` mode, and a "check" that silently regenerates
        # the tree can never fail (it made every drift pass) while also leaving
        # a dirty working tree behind.
        drifted = []
        for path, want in outputs.items():
            try:
                with open(path, encoding="utf-8") as fh:
                    have = fh.read()
            except OSError:
                have = None
            if have != want:
                drifted.append(path)
        if drifted:
            print("gen_derived_routes: DRIFT — regenerate and commit:")
            for path in drifted:
                print("  -", path)
            print("  Run: python3 scripts/contract/gen_derived_routes.py")
            sys.exit(1)
        print("gen_derived_routes: --check OK, generated tables match the extractor.")
        return

    for path, content in outputs.items():
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(content)
        print(f"gen_derived_routes: wrote {path}")


def _generate_rs_header():
    """Generate derived_routes.rs: the header (doc + types), the all_derived_rows
    aggregator that include!s the 3 per-profile .inc files, then the
    derived_route_manifest function and test module."""
    return """\
//! GENERATED by `scripts/contract/gen_derived_routes.py` — DO NOT EDIT.
//!
//! Route manifest table derived from the real `.route(...)` surface (see the
//! extractor in `scripts/contract/extract_registered.py`). This replaces the
//! ~120 hand-copied `*_route_manifest()` helpers: instead of restating routes,
//! the compiler filters this table by `#[cfg]` and `derived_route_manifest`
//! filters it by the runtime [`ProfileFlags`] ceiling, then de-duplicates by
//! `(method, path)` keeping the highest rank.
//!
//! ## Row model
//!
//! * `RouteProfile` is a monotonic feature ceiling. `default` builds expose
//!   `Always`; `worker_enabled` adds `Worker`; `oidc_enabled` adds `Oidc`.
//!   `derived_route_manifest` keeps every row with `rank <= flags.rank()`.
//! * The two `/.well-known/{openid-configuration,jwks.json}` routes appear
//!   twice — once `Always` (label `oidc_fallback`) and once `Oidc`
//!   (label `oidc`, gated `#[cfg(feature = "builtin-oidc")]`). In the SDK
//!   lane both compile and the dedup keeps the higher-rank `oidc`; in the
//!   default lane the `Oidc` twin is cfg-stripped and `oidc_fallback` wins.
//!   That is exactly what the committed fixtures record.
//!
//! ## Regenerate
//!
//! ```text
//! python3 scripts/contract/gen_derived_routes.py
//! ```
//!
//! The generator refuses to emit unless this table reproduces all six fixtures
//! in `tests/unit/fixtures/{ledger_export,ledger_export_sdk}/` byte-equivalently
//! by `(method, path, registered_by)`, so editing it by hand is pointless — the
//! next regeneration overwrites it.
//!
//! ## Split structure
//!
//! The route table is split by `RouteProfile` into three `.inc.rs` files:
//! - `derived_route_table_always.inc.rs` — rows served in every profile
//! - `derived_route_table_worker.inc.rs` — rows gated on `worker_enabled`
//! - `derived_route_table_oidc.inc.rs`  — rows gated on `oidc_enabled`
//!
//! Each file defines `fn all_derived_*_rows()`. The aggregator
//! `all_derived_rows()` include!s all three.

// reason: 路由表（含 `include!` 进来的三张表）按规格原样保留长数字/路径字面量，不为人读性改写规格值
#![allow(clippy::unreadable_literal)]

use super::route_ledger::RouteEntry;
use super::route_module::ProfileFlags;

/// Monotonic feature ceiling a row belongs to.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum RouteProfile {
    /// Served in every profile.
    Always = 0,
    /// Served only when `worker_enabled`.
    Worker = 1,
    /// Served only when `oidc_enabled`.
    Oidc = 2,
}

/// A manifest row: the route plus the lowest profile that surfaces it.
pub struct DerivedRoute {
    /// The route entry itself.
    pub entry: RouteEntry,
    /// Minimum profile rank at which this row is live.
    pub rank: RouteProfile,
}

impl ProfileFlags {
    /// The feature ceiling for this flag combination, as a [`RouteProfile`].
    pub fn rank(&self) -> RouteProfile {
        if self.oidc_enabled {
            RouteProfile::Oidc
        } else if self.worker_enabled {
            RouteProfile::Worker
        } else {
            RouteProfile::Always
        }
    }
}

/// Project the live `AppState` flags onto the feature-ceiling rank.
pub fn rank_for_flags(flags: &ProfileFlags) -> RouteProfile {
    flags.rank()
}

// Per-profile route manifests — each includes its subset of routes.
include!("derived_route_table_always.inc.rs");
include!("derived_route_table_worker.inc.rs");
include!("derived_route_table_oidc.inc.rs");

/// Combined manifest that aggregates all profiles.
/// `derived_route_manifest` calls this to get the full list of rows.
fn all_derived_rows() -> Vec<DerivedRoute> {
    let mut rows: Vec<DerivedRoute> = Vec::with_capacity(1500);
    rows.extend(all_derived_always_rows());
    rows.extend(all_derived_worker_rows());
    rows.extend(all_derived_oidc_rows());
    rows
}

/// Profile-driven manifest. Keep rows at or below the flag ceiling, then
/// de-duplicate by `(method, path)` keeping the highest rank. Output is sorted
/// by `(path, method, registered_by)` for byte-stable diffs.
pub fn derived_route_manifest(flags: &ProfileFlags) -> Vec<RouteEntry> {
    let max_rank = rank_for_flags(flags);
    let mut best: std::collections::HashMap<(String, String), RouteProfile> =
        std::collections::HashMap::new();
    let mut kept: std::collections::HashMap<(String, String), RouteEntry> =
        std::collections::HashMap::new();
    for DerivedRoute { entry, rank } in all_derived_rows() {
        if rank > max_rank {
            continue;
        }
        let key = (entry.method.as_str().to_string(), entry.path.to_string());
        if let Some(prev) = best.get(&key) {
            if *prev >= rank {
                continue;
            }
        }
        best.insert(key.clone(), rank);
        kept.insert(key, entry);
    }
    let mut out: Vec<RouteEntry> = kept.into_values().collect();
    out.sort_by(|a, b| {
        a.path
            .cmp(b.path)
            .then_with(|| a.method.as_str().cmp(b.method.as_str()))
            .then_with(|| {
                a.registered_by.cmp(b.registered_by)
            })
    });
    out
}
"""


def _out_of_lane_fn(out_of_lane):
    """Emit `out_of_sdk_lane()` for the derived-manifest test.

    These are the routes that only features declared *outside* the shipped
    `all-extensions` set compile in (today: `cas-sso`, whose 14 rows are the
    documented 984-vs-970 widening in ROUTE_CONTRACT.md). Each insertion is
    wrapped in the row's own `#[cfg]`, so an `all-extensions` build emits an
    empty set (those rows are not compiled at all) while an `--all-features`
    build subtracts exactly them before comparing with the SDK fixture.
    """
    blocks = []
    for method, path, _label, cfg, _rank, _auth, _exempt, _query in out_of_lane:
        preds = sorted(cfg)
        attr = (
            "#[cfg(all(" + ", ".join(preds) + "))]\n"
            if len(preds) > 1
            else f"#[cfg({preds[0]})]\n"
        )
        blocks.append(
            f"    {attr}    {{\n"
            f"        rows.insert(({_s(method)}, {_s(path)}));\n"
            "    }\n"
        )
    return (
        "    /// Rows compiled in only by non-shipped features (P4-2: `cas-sso`).\n"
        "    ///\n"
        "    /// The SDK fixtures are rendered from `all-extensions`; an\n"
        "    /// `--all-features` build serves these extra rows, so the comparison\n"
        "    /// below must drop them first (984 source-visible vs 970 shipped).\n"
        "    fn out_of_sdk_lane() -> std::collections::HashSet<(&'static str, &'static str)> {\n"
        "        #[allow(unused_mut)]\n"
        "        let mut rows: std::collections::HashSet<(&'static str, &'static str)> =\n"
        "            std::collections::HashSet::new();\n"
        f"{''.join(blocks)}"
        "        rows\n"
        "    }\n"
    )


def _generate_test_module(out_of_lane):
    """Generate the test module for derived_routes.rs."""
    fixtures_dir = 'concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/unit/fixtures")'
    return f"""
#[cfg(test)]
mod derived_manifest_tests {{
    use super::*;
    use crate::routes::ledger_export::LedgerArtifact;
    use crate::routes::route_module::ProfileFlags as PFlags;
    use std::collections::HashMap;

{_out_of_lane_fn(out_of_lane)}
    fn parse_fixture(bytes: &[u8]) -> Vec<(String, String, String)> {{
        let art: LedgerArtifact = serde_json::from_slice(bytes).unwrap();
        art.entries.into_iter().map(|e| (e.method, e.path, e.registered_by)).collect()
    }}

    macro_rules! assert_derived_matches {{
        ($profile:ident, $fixture:expr) => {{
            let flags = match stringify!($profile) {{
                "DEFAULT" => PFlags {{ oidc_enabled: false, worker_enabled: false, saml_enabled: false }},
                "WORKER"  => PFlags {{ oidc_enabled: false, worker_enabled: true, saml_enabled: false }},
                "ALL"     => PFlags {{ oidc_enabled: true, worker_enabled: true, saml_enabled: false }},
                _ => unreachable!(),
            }};
            let got = derived_route_manifest(&flags);
            // Strip rows that only non-shipped features compile in (see
            // `out_of_sdk_lane` above): the fixtures describe the shipped
            // `all-extensions` surface, not the `--all-features` one.
            let out_of_lane = out_of_sdk_lane();
            let got: Vec<_> = got
                .into_iter()
                .filter(|e| !out_of_lane.contains(&(e.method.as_str(), e.path)))
                .collect();
            let want = parse_fixture(include_bytes!($fixture));
            assert_eq!(got.len(), want.len(), "{{}} profile entry count mismatch", stringify!($profile));
            let mut got_map: HashMap<(String, String, String), ()> = HashMap::new();
            for e in &got {{
                got_map.insert((e.method.as_str().to_string(), e.path.to_string(), e.registered_by.to_string()), ());
            }}
            for (method, path, registered_by) in want {{
                let key = (method.clone(), path.clone(), registered_by.clone());
                assert!(
                    got_map.contains_key(&key),
                    "{{}} profile missing row: {{}} {{}} {{}}",
                    stringify!($profile),
                    method,
                    path,
                    registered_by
                );
            }}
        }};
    }}

    // Default build → ledger_export fixtures.
    #[cfg(not(any(
        feature = "all-extensions",
        feature = "voice-extended",
        feature = "saml-sso",
        feature = "cas-sso",
        feature = "voip-tracking",
        feature = "server-notifications",
        feature = "privacy-ext",
        feature = "builtin-oidc",
    )))]
    #[test]
    fn default_profile_matches_fixture() {{
        assert_derived_matches!(
            DEFAULT,
            concat!({fixtures_dir}, "/ledger_export/default.json")
        );
    }}

    #[cfg(not(any(
        feature = "all-extensions",
        feature = "voice-extended",
        feature = "saml-sso",
        feature = "cas-sso",
        feature = "voip-tracking",
        feature = "server-notifications",
        feature = "privacy-ext",
        feature = "builtin-oidc",
    )))]
    #[test]
    fn worker_profile_matches_fixture() {{
        assert_derived_matches!(
            WORKER,
            concat!({fixtures_dir}, "/ledger_export/worker.json")
        );
    }}

    #[cfg(not(any(
        feature = "all-extensions",
        feature = "voice-extended",
        feature = "saml-sso",
        feature = "cas-sso",
        feature = "voip-tracking",
        feature = "server-notifications",
        feature = "privacy-ext",
        feature = "builtin-oidc",
    )))]
    #[test]
    fn all_profile_matches_fixture() {{
        assert_derived_matches!(
            ALL,
            concat!({fixtures_dir}, "/ledger_export/all.json")
        );
    }}

    // SDK / all-extensions build → ledger_export_sdk fixtures.
    #[cfg(feature = "all-extensions")]
    #[test]
    fn sdk_default_profile_matches_fixture() {{
        assert_derived_matches!(
            DEFAULT,
            concat!({fixtures_dir}, "/ledger_export_sdk/default.json")
        );
    }}

    #[cfg(feature = "all-extensions")]
    #[test]
    fn sdk_worker_profile_matches_fixture() {{
        assert_derived_matches!(
            WORKER,
            concat!({fixtures_dir}, "/ledger_export_sdk/worker.json")
        );
    }}

    #[cfg(feature = "all-extensions")]
    #[test]
    fn sdk_all_profile_matches_fixture() {{
        assert_derived_matches!(
            ALL,
            concat!({fixtures_dir}, "/ledger_export_sdk/all.json")
        );
    }}
}}
"""


if __name__ == "__main__":
    main()
