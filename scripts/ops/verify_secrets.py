#!/usr/bin/env python3
"""校验固定密钥清单与运行文件（只输出 id/状态，绝不输出密钥值）。"""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_MANIFEST = ROOT / "docker" / "config" / "secrets-manifest.json"
PLACEHOLDER_TOKENS = ("CHANGE_ME", "__REQUIRED_", "__PROVISIONED_", "your-")


def fail(message: str) -> None:
    print(f"[secrets] FAIL: {message}", file=sys.stderr)


def check_file(entry: dict, base_dir: Path) -> int:
    path = base_dir / entry["file"]
    secret_id = entry["id"]
    if not path.is_file():
        fail(f"missing fixed secret file for id={secret_id}: {path}")
        return 1
    mode = path.stat().st_mode & 0o777
    max_mode = int(str(entry.get("max_mode", "0600")), 8)
    if mode & ~max_mode:
        fail(
            f"permissions too open for id={secret_id} (max {max_mode:04o}): {oct(mode)}"
        )
        return 1
    try:
        text = path.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        fail(f"secret file is not UTF-8 text for id={secret_id}")
        return 1
    value = text.strip()
    if not value:
        fail(f"secret file is empty for id={secret_id}")
        return 1
    upper = value.upper()
    if any(token.upper() in upper for token in PLACEHOLDER_TOKENS):
        fail(f"secret still contains placeholder for id={secret_id}")
        return 1
    min_length = int(entry.get("min_length", 1))
    if len(value) < min_length:
        fail(f"secret too short for id={secret_id} (min_length={min_length})")
        return 1
    must_contain = entry.get("must_contain")
    if must_contain and must_contain not in value:
        fail(f"secret content missing required marker for id={secret_id}")
        return 1
    return 0


def check_turn_consistency(secret_path: Path, coturn_conf: Path) -> int:
    if not coturn_conf.is_file():
        fail(f"coturn config file is missing: {coturn_conf}")
        return 1
    if not secret_path.is_file():
        fail(f"TURN shared secret file is missing: {secret_path}")
        return 1
    expected = secret_path.read_text(encoding="utf-8").strip()
    lines = coturn_conf.read_text(encoding="utf-8", errors="ignore").splitlines()
    for raw in lines:
        line = raw.strip()
        if not line:
            continue
        if line.startswith("#"):
            if (
                line
                == "# tjg-secret-ref: turn_shared_secret=/run/secrets/turn_shared_secret"
            ):
                entrypoint = coturn_conf.with_name("turnserver-entrypoint.sh")
                if not entrypoint.is_file():
                    fail(
                        "coturn entrypoint missing for secret-ref mode: turnserver-entrypoint.sh"
                    )
                    return 1
                script = entrypoint.read_text(encoding="utf-8", errors="ignore")
                if (
                    "/run/secrets/turn_shared_secret" not in script
                    or "static-auth-secret=" not in script
                ):
                    fail(
                        "coturn entrypoint does not render static-auth-secret from /run/secrets/turn_shared_secret"
                    )
                    return 1
                return 0
            continue
        if line.startswith("static-auth-secret="):
            actual = line.split("=", 1)[1].strip()
            if actual != expected:
                fail(
                    "TURN shared secret mismatch between runtime secret file and coturn config (values redacted)"
                )
                return 1
            return 0
        if line.startswith("static-auth-secret-file="):
            ref = Path(line.split("=", 1)[1].strip())
            if not ref.is_file():
                fail(f"coturn static-auth-secret-file is missing: {ref}")
                return 1
            if ref.read_text(encoding="utf-8").strip() != expected:
                fail(
                    "TURN shared secret mismatch between runtime secret file and coturn secret file (values redacted)"
                )
                return 1
            return 0
    fail("coturn config has no static-auth-secret entry or tjg-secret-ref marker")
    return 1


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", default=str(DEFAULT_MANIFEST))
    parser.add_argument(
        "--secrets-dir", default=str(ROOT / "docker" / "deploy" / "secrets")
    )
    parser.add_argument(
        "--data-dir", default=str(ROOT / "docker" / "deploy" / "synapse-data")
    )
    parser.add_argument("--coturn-conf", default="")
    parser.add_argument("--ssl-dir", default=str(ROOT / "docker" / "deploy" / "ssl"))
    parser.add_argument(
        "--prometheus-auth-dir",
        default=str(ROOT / "docker" / "deploy" / "prometheus" / "auth"),
    )
    args = parser.parse_args()

    manifest = json.loads(Path(args.manifest).read_text(encoding="utf-8"))
    entries = manifest.get("secrets", [])
    if not entries:
        fail("secrets manifest has no entries")
        return 1

    secrets_dir = Path(args.secrets_dir)
    data_dir = Path(args.data_dir)
    ssl_dir = Path(args.ssl_dir)
    prometheus_auth_dir = Path(args.prometheus_auth_dir)
    failures = 0
    checked = 0
    for entry in entries:
        scope = entry.get("scope", "runtime")
        if scope == "app_data":
            base_dir = data_dir
        elif scope == "pki":
            base_dir = ssl_dir
        elif scope == "observability":
            base_dir = prometheus_auth_dir
        else:
            base_dir = secrets_dir
        checked += 1
        failures += check_file(entry, base_dir)

    for entry in entries:
        if entry.get("id") == "turn_shared_secret":
            if not args.coturn_conf:
                fail(
                    "turn_shared_secret is in the manifest but --coturn-conf was not provided"
                )
                return 1
            failures += check_turn_consistency(
                secrets_dir / entry["file"], Path(args.coturn_conf)
            )

    if failures:
        fail(f"{failures} check(s) failed (checked={checked}, values redacted)")
        return 1
    print(f"[secrets] OK: checked {checked} fixed secret entries (values redacted)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
