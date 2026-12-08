#!/usr/bin/env python3
import argparse
import json
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
MIGRATIONS_DIR = ROOT / "migrations"
EXCEPTIONS_FILE = ROOT / "scripts" / "schema_table_coverage_exceptions.txt"


def discover_source_dirs() -> list[pathlib.Path]:
    """Every Rust source root that can contain `sqlx` queries.

    This used to be a hard-coded ``[ROOT/"src", ROOT/"tests"]``. That was
    correct when all code lived in the root crate, but B4-5b moved the HTTP
    surface, business logic and persistence into workspace crates, leaving the
    root ``src/`` as a ~4k-line bootstrap. Measured at the time of this fix:
    265 `.rs` files under ``src/``+``tests/`` versus **735** under
    ``synapse-*/src`` — so the overwhelming majority of `sqlx` query strings
    were never checked, and a query naming a table that the migrations never
    create would pass this gate silently.

    Derived from the filesystem (any ``<crate>/Cargo.toml`` with a sibling
    ``src/``) rather than hard-coded again, so the next crate split cannot
    silently shrink the scan surface. Deliberately depth-1 so vendored crates
    (``vendor/pastey``) stay out.
    """
    dirs = [ROOT / "src", ROOT / "tests"]
    for manifest in sorted(ROOT.glob("*/Cargo.toml")):
        src = manifest.parent / "src"
        if src.is_dir():
            dirs.append(src)
    return dirs


SOURCE_DIRS = discover_source_dirs()

REF_PATTERNS = [
    re.compile(r"\bFROM\s+([a-z_][a-z0-9_]*)\b(?!\s*\()", re.IGNORECASE),
    re.compile(r"\bJOIN\s+([a-z_][a-z0-9_]*)\b(?!\s*\()", re.IGNORECASE),
    re.compile(r"\bINSERT\s+INTO\s+([a-z_][a-z0-9_]*)", re.IGNORECASE),
    re.compile(
        r"(?:^|[;(])\s*UPDATE\s+([a-z_][a-z0-9_]*)", re.IGNORECASE | re.MULTILINE
    ),
    re.compile(r"\bDELETE\s+FROM\s+([a-z_][a-z0-9_]*)", re.IGNORECASE),
]
SQL_LITERAL_PATTERNS = [
    re.compile(
        r"sqlx::query(?:_as|_scalar)?!?(?:::<[^>]+>)?\(\s*r#\"(.*?)\"#\s*[,)]",
        re.DOTALL,
    ),
    re.compile(
        r"sqlx::query(?:_as|_scalar)?!?(?:::<[^>]+>)?\(\s*r\"(.*?)\"\s*[,)]",
        re.DOTALL,
    ),
    re.compile(
        r'sqlx::query(?:_as|_scalar)?!?(?:::<[^>]+>)?\(\s*"((?:\\.|[^"\\])*)"\s*[,)]',
        re.DOTALL,
    ),
]
SQL_TRIGGER_PATTERN = re.compile(r"\b(SELECT|INSERT|UPDATE|DELETE)\b", re.IGNORECASE)
# CTE names must be excluded or every `FROM <cte>` looks like a missing table.
# `WITH RECURSIVE` was not matched, so widening the scan surface to the workspace
# crates immediately reported `dag_walk` (a real recursive CTE in
# synapse-storage/src/event/dag.rs) as an undefined table. The optional
# `(col, ...)` group covers `WITH x(a, b) AS (`.
# `AS MATERIALIZED (` / `AS NOT MATERIALIZED (` (data-modifying CTEs in
# burn_after_read and the DAG walk) must also be recognised: without the
# optional `MATERIALIZED` the CTE name leaked through and was reported as an
# undefined table (`doomed`, `lock`, `referenced`).
CTE_PATTERN = re.compile(
    r"(?:WITH(?:\s+RECURSIVE)?|,)\s*([a-z_][a-z0-9_]*)\s*(?:\([^()]*\))?\s*AS\s+"
    r"(?:(?:NOT\s+)?MATERIALIZED\s+)?\(",
    re.IGNORECASE,
)
SQL_LINE_COMMENT_PATTERN = re.compile(r"--.*?(?=\n|$)")
SQL_BLOCK_COMMENT_PATTERN = re.compile(r"/\*.*?\*/", re.DOTALL)
EXTRACT_FROM_PATTERN = re.compile(
    r"\bEXTRACT\s*\(\s*[A-Z_]+\s+FROM\s+[^)]*\)",
    re.IGNORECASE,
)
DEF_PATTERNS = [
    re.compile(
        r"\bCREATE\s+TABLE(?:\s+IF\s+NOT\s+EXISTS)?\s+([a-z_][a-z0-9_]*)",
        re.IGNORECASE,
    ),
    re.compile(
        r"\bCREATE\s+(?:OR\s+REPLACE\s+)?VIEW\s+([a-z_][a-z0-9_]*)",
        re.IGNORECASE,
    ),
    re.compile(
        r"\bCREATE\s+(?:OR\s+REPLACE\s+)?MATERIALIZED\s+VIEW\s+([a-z_][a-z0-9_]*)",
        re.IGNORECASE,
    ),
]
IGNORED_REFS = {
    # sqlx's own bookkeeping table, created by `sqlx::migrate!`; it is not part of
    # the project baseline in `migrations/`, so it can never appear in `defs`.
    # Documented as such in synapse-storage/src/migration_checks.rs.
    "_sqlx_migrations",
    "information_schema",
    "lateral",
    "pg_indexes",
    "pg_stat_activity",
    "pg_stat_database",
    "pg_stat_user_tables",
    "set",
    "values",
}


def write_json_report(output_path: str | None, payload: dict) -> None:
    if not output_path or output_path == "-":
        print(json.dumps(payload, ensure_ascii=False, indent=2))
        return
    path = pathlib.Path(output_path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


def read_exceptions() -> set[str]:
    if not EXCEPTIONS_FILE.exists():
        return set()
    return {
        line.strip()
        for line in EXCEPTIONS_FILE.read_text().splitlines()
        if line.strip() and not line.strip().startswith("#")
    }


def collect_references() -> dict[str, set[str]]:
    refs: dict[str, set[str]] = {}
    scanned = 0
    for source_dir in SOURCE_DIRS:
        if not source_dir.exists():
            continue
        for path in source_dir.rglob("*.rs"):
            scanned += 1
            text = path.read_text()
            sql_literals: list[str] = []
            for string_pattern in SQL_LITERAL_PATTERNS:
                sql_literals.extend(
                    literal
                    for literal in string_pattern.findall(text)
                    if SQL_TRIGGER_PATTERN.search(literal)
                )

            for literal in sql_literals:
                literal = SQL_BLOCK_COMMENT_PATTERN.sub(" ", literal)
                literal = SQL_LINE_COMMENT_PATTERN.sub(" ", literal)
                literal = EXTRACT_FROM_PATTERN.sub(" ", literal)
                cte_names = {
                    match.group(1).lower() for match in CTE_PATTERN.finditer(literal)
                }
                for pattern in REF_PATTERNS:
                    for match in pattern.finditer(literal):
                        table = match.group(1).lower()
                        if (
                            table in IGNORED_REFS
                            or table in cte_names
                            or table.startswith("pg_")
                        ):
                            continue
                        refs.setdefault(table, set()).add(str(path.relative_to(ROOT)))
    # A scan surface that silently shrank is the exact failure this gate was
    # blind to; make "nothing was scanned" loud rather than reporting a pass.
    if scanned == 0:
        print(
            "::error::check_schema_table_coverage: no .rs files found under any of: "
            + ", ".join(str(d.relative_to(ROOT)) for d in SOURCE_DIRS),
            file=sys.stderr,
        )
        raise SystemExit(2)
    return refs


def collect_definitions() -> set[str]:
    defs: set[str] = set()
    for path in MIGRATIONS_DIR.rglob("*.sql"):
        text = path.read_text()
        for pattern in DEF_PATTERNS:
            defs.update(match.group(1).lower() for match in pattern.finditer(text))
    return defs


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Validate referenced tables have schema coverage"
    )
    parser.add_argument(
        "--json-report",
        nargs="?",
        const="-",
        help="Write a structured JSON report to a file, or '-' to print to stdout.",
    )
    args = parser.parse_args()

    refs = collect_references()
    defs = collect_definitions()
    exceptions = read_exceptions()
    missing = sorted(
        table for table in refs if table not in defs and table not in exceptions
    )
    ignored = sorted(
        table for table in refs if table in exceptions and table not in defs
    )

    if args.json_report is not None:
        failures = [
            {
                "migration_id": None,
                "domain": "schema_table_coverage",
                "table": table,
                "column_or_index": None,
                "query_or_test_name": None,
                "failure_class": "schema_missing",
                "reproduce_command": "python3 scripts/check_schema_table_coverage.py",
                "locations": sorted(refs[table]),
            }
            for table in missing
        ]
        report = {
            "tool": "check_schema_table_coverage",
            "status": "fail" if missing else "pass",
            "referenced_tables": len(refs),
            "schema_tables": len(defs),
            "missing": failures,
            "ignored": [
                {
                    "table": table,
                    "locations": sorted(refs[table]),
                }
                for table in ignored
            ],
        }
        write_json_report(args.json_report, report)

    if missing:
        print("Missing schema coverage for referenced tables:")
        for table in missing:
            locations = ", ".join(sorted(refs[table]))
            print(f"- {table}: {locations}")
        return 1

    if ignored:
        print("Known schema coverage exceptions:")
        for table in ignored:
            locations = ", ".join(sorted(refs[table]))
            print(f"- {table}: {locations}")

    print(
        f"Schema table coverage passed: {len(refs)} referenced tables checked, {len(defs)} schema tables found."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
