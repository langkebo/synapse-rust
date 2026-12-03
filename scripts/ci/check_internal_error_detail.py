#!/usr/bin/env python3
"""Internal-error detail leak ratchet (N3 of BACKEND_REMAINING_ISSUES_2026-12-02 §3.1).

`ApiError::internal(format!("...{e}"))` has two problems:

1. it interpolates the raw underlying error (sqlx / IO / crypto) into `message`,
   and `message` **is** serialised into the client response body — so a database
   or filesystem detail reaches the caller. `ApiError`'s Internal responses are
   expected to be masked ("An internal error occurred"), and the real detail is
   meant to travel in `cause`, which is `#[serde(skip)]`;
2. it discards the error as a diagnostic: nothing is logged with structured
   fields and `std::error::Error::source()` returns `None`.

N3 migrated every occurrence to `ApiError::internal_with_cause(context, err)`
(which logs the cause and keeps it out of the response body). This gate freezes
that: the count may only go DOWN.

Same one-way semantics as `scripts/ci/check_trait_ratchet.py`: the number may
only decrease. If a legitimate new site appears, use `internal_with_cause` /
`internal_with_context` (or `std::io::Error::other(...)` as the cause) instead
of re-introducing the `format!` form.

Baseline: scripts/ci/internal_error_detail_baseline  (COUNT=<n>)

Usage:
    python3 scripts/ci/check_internal_error_detail.py           # gate
    python3 scripts/ci/check_internal_error_detail.py --update  # rewrite baseline
"""

from __future__ import annotations

import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
BASELINE = ROOT / "scripts" / "ci" / "internal_error_detail_baseline"

# Production source roots. `tests/` is deliberately NOT scanned: test-only
# helpers are fixtures, not client-facing error construction.
ROOTS = [
    "synapse-common/src",
    "synapse-cache/src",
    "synapse-storage/src",
    "synapse-e2ee/src",
    "synapse-federation/src",
    "synapse-services/src",
    "synapse-web/src",
    "synapse-test-utils/src",
    "src",
]
EXCLUDED = (
    "/target/",
    "/.claude/",
    "/tests/element-web-harness/artifacts/",
    "/artifacts/",
)

# `ApiError::internal(format!(...))`, possibly split across lines between the
# call parenthesis and the macro. Matches `crate::ApiError::internal(...)` too,
# because the prefix is not anchored.
DETAIL_RE = re.compile(r"ApiError::internal\s*\(\s*format!")


def count() -> int:
    total = 0
    for root in ROOTS:
        for dirpath, _dirnames, filenames in os.walk(ROOT / root):
            if any(marker in dirpath + "/" for marker in EXCLUDED):
                continue
            for name in filenames:
                if not name.endswith(".rs"):
                    continue
                text = (Path(dirpath) / name).read_text(
                    encoding="utf-8", errors="replace"
                )
                total += len(DETAIL_RE.findall(text))
    return total


def read_baseline() -> int:
    values: dict[str, int] = {}
    for line in BASELINE.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if "=" in line:
            key, _, value = line.partition("=")
            values[key.strip()] = int(value.strip())
    return values["COUNT"]


def main() -> int:
    total = count()
    if "--update" in sys.argv:
        # Rewrite ONLY the `COUNT=` value line, keeping every comment verbatim
        # (same discipline as check_trait_ratchet.py: the dated reasons are the
        # record of why the number moved).
        lines = BASELINE.read_text(encoding="utf-8").splitlines(keepends=True)
        out: list[str] = []
        replaced = False
        for line in lines:
            if line.strip().partition("=")[0].strip() == "COUNT" and not replaced:
                out.append(f"COUNT={total}\n")
                replaced = True
            else:
                out.append(line)
        if not replaced:
            print(
                f"FAIL: baseline {BASELINE} is missing `COUNT=`; refusing to rewrite it",
                file=sys.stderr,
            )
            return 1
        BASELINE.write_text("".join(out), encoding="utf-8")
        print(f"internal_error_detail: baseline updated to COUNT={total}")
        return 0

    base = read_baseline()
    print(f"internal_error_detail: COUNT={total} (baseline {base})")

    if total > base:
        print(
            f"FAIL: `ApiError::internal(format!(...))` count increased by {total - base} "
            f"({base} -> {total}); use `internal_with_cause` / `internal_with_context` "
            "so the raw error stays out of the response body and is kept as the cause",
            file=sys.stderr,
        )
        return 1
    if total < base:
        print(
            f"OK: decreased (baseline {base} -> {total}); "
            "tighten the baseline: python3 scripts/ci/check_internal_error_detail.py --update"
        )
    else:
        print("OK: internal-error detail sites at baseline")
    return 0


if __name__ == "__main__":
    sys.exit(main())
