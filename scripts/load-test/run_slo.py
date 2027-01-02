#!/usr/bin/env python3
"""生产级压测与 chaos 编排器（next-gen-e2ee-im-plan Top 10 #3，2027-01-02）。

用法（本地 dev 栈，需先用 dev-only 配置启动被测实例，见 docs/SLO_REPORT_2027-01-02.md）：

    python3 scripts/load-test/run_slo.py all \
        --base-url http://127.0.0.1:8008 \
        --result-dir artifacts/slo-local

场景：
  long-poll          N 个长轮询连接 + 发送方持续发消息，统计 sync/send P95 与错误率
  big-room           M 成员房间全员并发发送，统计 send P95、成员 sync 与可见事件数
  federation-backlog 注入 blackhole 远端成员后持续发送，验证本地 API 不被出站队列拖累，
                     并查询 federation_queue 积压深度
  chaos              docker pause/unpause Redis 与 PostgreSQL，探针记录故障期错误率与恢复时间

结果写入 <result-dir>/slo-summary.json，以及各场景/阶段的 k6 JSON 摘要。
依赖：python3（标准库）、k6、docker（chaos / federation 场景需要）。
"""

from __future__ import annotations

import argparse
import json
import os
import random
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT_DIR = Path(__file__).resolve().parent


def http_json(
    method: str,
    base_url: str,
    path: str,
    body: dict | None = None,
    token: str | None = None,
    timeout: float = 30.0,
) -> tuple[int, dict]:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(base_url.rstrip("/") + path, data=data, method=method)
    req.add_header("Accept", "application/json")
    if body is not None:
        req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read()
            return resp.status, json.loads(raw) if raw else {}
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        try:
            payload = json.loads(raw)
        except json.JSONDecodeError:
            payload = {"raw": raw.decode("utf-8", "replace")[:500]}
        return exc.code, payload


def register_user(base_url: str, prefix: str) -> dict:
    username = f"{prefix}_{random.randint(1, 2_147_483_647)}"[:40]
    status, body = http_json(
        "POST",
        base_url,
        "/_matrix/client/v3/register",
        {
            "username": username,
            "password": "SloProbe123!",
            "auth": {"type": "m.login.dummy"},
            "device_id": f"SLO_{random.randint(1000, 999999)}",
        },
    )
    if status != 200 or "access_token" not in body:
        raise RuntimeError(f"register failed: status={status} body={body}")
    return body


def create_room(base_url: str, token: str, name: str) -> str:
    status, body = http_json(
        "POST", base_url, "/_matrix/client/v3/createRoom", {"name": name}, token=token
    )
    if status != 200 or "room_id" not in body:
        raise RuntimeError(f"createRoom failed: status={status} body={body}")
    return body["room_id"]


def run_k6(
    args: argparse.Namespace,
    script_name: str,
    env_overrides: dict[str, object],
    result_path: Path,
    timeout: int = 300,
) -> dict:
    if result_path.exists():
        result_path.unlink()
    env = os.environ.copy()
    env.update(
        {
            "BASE_URL": args.base_url,
            "RESULT_FILE": str(result_path),
            "K6_NO_USAGE_REPORT": "true",
        }
    )
    for key, value in env_overrides.items():
        if value is not None:
            env[key] = str(value)
    cmd = [args.k6_bin, "run", "--quiet", str(SCRIPT_DIR / script_name)]
    proc = subprocess.run(
        cmd,
        env=env,
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if not result_path.exists():
        raise RuntimeError(
            f"k6 did not produce {result_path}: rc={proc.returncode}\n"
            f"stdout:\n{proc.stdout[-2000:]}\nstderr:\n{proc.stderr[-2000:]}"
        )
    summary = json.loads(result_path.read_text(encoding="utf-8"))
    summary["k6_exit_code"] = proc.returncode
    summary["passed"] = proc.returncode == 0
    return summary


def psql(args: argparse.Namespace, sql: str) -> str:
    proc = subprocess.run(
        [
            "docker",
            "exec",
            args.postgres_container,
            "psql",
            "-U",
            args.db_user,
            "-d",
            args.db_name,
            "-v",
            "ON_ERROR_STOP=1",
            "-Atc",
            sql,
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"psql failed rc={proc.returncode}: {proc.stderr.strip()[:500]}"
        )
    return proc.stdout.strip()


def sql_literal(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"


def scenario_long_poll(args: argparse.Namespace, scenario_dir: Path) -> dict:
    return run_k6(
        args,
        "slo_long_poll.js",
        {
            "LONG_POLL_VUS": args.long_poll_vus,
            "SENDER_VUS": args.sender_vus,
            "DURATION": args.duration,
            "LONG_POLL_TIMEOUT_MS": args.long_poll_timeout_ms,
            "SEND_INTERVAL_MS": args.send_interval_ms,
        },
        scenario_dir / "long-poll.json",
        timeout=600,
    )


def scenario_big_room(args: argparse.Namespace, scenario_dir: Path) -> dict:
    return run_k6(
        args,
        "slo_big_room.js",
        {
            "ROOM_MEMBERS": args.room_members,
            "SEND_ITERS": args.send_iters,
            "SEND_INTERVAL_MS": args.send_interval_ms,
        },
        scenario_dir / "big-room.json",
        timeout=900,
    )


def ensure_blackhole_host(args: argparse.Namespace) -> None:
    if not args.app_container:
        return
    probe = "grep -q 'blackhole.example' /etc/hosts"
    patch = "echo '192.0.2.1 blackhole.example' >> /etc/hosts"
    subprocess.run(
        [
            "docker",
            "exec",
            "-u",
            "0",
            args.app_container,
            "sh",
            "-c",
            f"{probe} || {patch}",
        ],
        check=True,
        capture_output=True,
        text=True,
        timeout=30,
    )


def scenario_federation_backlog(args: argparse.Namespace, scenario_dir: Path) -> dict:
    user = register_user(args.base_url, "slo_fed")
    token = user["access_token"]
    room_id = create_room(args.base_url, token, "slo-federation-backlog")
    ensure_blackhole_host(args)

    now_ms = "CAST(EXTRACT(EPOCH FROM NOW()) * 1000 AS BIGINT)"
    psql(
        args,
        "INSERT INTO users (user_id, username, created_ts) "
        "VALUES ('@remote:blackhole.example', 'blackhole_remote', "
        f"{now_ms}) ON CONFLICT (user_id) DO NOTHING",
    )
    event_id = f"$seed_remote_{random.randint(1, 2_147_483_647)}"
    psql(
        args,
        "INSERT INTO room_memberships "
        "(room_id, user_id, membership, joined_ts, sender, event_id, event_type) "
        f"VALUES ({sql_literal(room_id)}, '@remote:blackhole.example', 'join', {now_ms}, "
        f"'@remote:blackhole.example', {sql_literal(event_id)}, 'm.room.member')",
    )

    pending_before = int(
        psql(
            args,
            "SELECT count(*) FROM federation_queue "
            "WHERE destination = 'blackhole.example' AND status = 'pending'",
        )
        or "0"
    )
    summary = run_k6(
        args,
        "slo_federation_backlog.js",
        {
            "TOKEN": token,
            "ROOM_ID": room_id,
            "FED_MESSAGES": args.fed_messages,
            "SEND_INTERVAL_MS": args.send_interval_ms,
        },
        scenario_dir / "federation-backlog.json",
        timeout=300,
    )
    time.sleep(2)
    pending_after = int(
        psql(
            args,
            "SELECT count(*) FROM federation_queue "
            "WHERE destination = 'blackhole.example' AND status = 'pending'",
        )
        or "0"
    )
    summary["room_id"] = room_id
    summary["backlog_pending_before"] = pending_before
    summary["backlog_pending_after"] = pending_after
    summary["backlog_delta"] = pending_after - pending_before
    return summary


def wait_healthy(base_url: str, deadline_s: float = 30.0) -> float | None:
    started = time.monotonic()
    while time.monotonic() - started < deadline_s:
        try:
            status, _ = http_json("GET", base_url, "/health", timeout=2.0)
            if status == 200:
                return round(time.monotonic() - started, 2)
        except Exception:
            pass
        time.sleep(0.25)
    return None


def run_probe(
    args: argparse.Namespace,
    scenario_dir: Path,
    token: str,
    room_id: str,
    phase: str,
    duration: str,
) -> dict:
    return run_k6(
        args,
        "slo_probe.js",
        {
            "TOKEN": token,
            "ROOM_ID": room_id,
            "DURATION": duration,
            "PROBE_TIMEOUT_MS": args.probe_timeout_ms,
            "PHASE": phase,
            "VUS": args.probe_vus,
            "SLEEP_MS": args.probe_sleep_ms,
        },
        scenario_dir / f"chaos-{phase}.json",
        timeout=180,
    )


def inject_container_fault(
    args: argparse.Namespace,
    scenario_dir: Path,
    token: str,
    room_id: str,
    name: str,
    container: str,
) -> dict:
    paused_at = time.monotonic()
    subprocess.run(
        ["docker", "pause", container],
        check=True,
        capture_output=True,
        text=True,
        timeout=30,
    )
    try:
        time.sleep(0.5)
        fault_probe = run_probe(
            args, scenario_dir, token, room_id, f"{name}_fault", args.probe_duration
        )
        fault_seconds = round(time.monotonic() - paused_at, 2)
    finally:
        subprocess.run(
            ["docker", "unpause", container],
            check=True,
            capture_output=True,
            text=True,
            timeout=30,
        )
    health_deadline = 120.0 if name == "redis" else 60.0
    recovery_seconds = wait_healthy(args.base_url, deadline_s=health_deadline)
    recovery_probe = run_probe(
        args, scenario_dir, token, room_id, f"{name}_recovery", args.probe_duration
    )
    return {
        "container": container,
        "fault_seconds": fault_seconds,
        "fault_probe": fault_probe,
        "health_recovery_seconds": recovery_seconds,
        "recovery_probe": recovery_probe,
    }


def scenario_chaos(args: argparse.Namespace, scenario_dir: Path) -> dict:
    user = register_user(args.base_url, "slo_chaos")
    token = user["access_token"]
    room_id = create_room(args.base_url, token, "slo-chaos-probe")
    phases = {
        "baseline": run_probe(
            args, scenario_dir, token, room_id, "baseline", args.probe_duration
        ),
        "redis": inject_container_fault(
            args, scenario_dir, token, room_id, "redis", args.redis_container
        ),
        "db": inject_container_fault(
            args, scenario_dir, token, room_id, "db", args.postgres_container
        ),
        "s3": {
            "status": "not_run",
            "reason": "本地参考栈未启用 S3/对象存储依赖；staging 需配置 S3 故障注入目标后执行",
        },
    }
    return {"room_id": room_id, "phases": phases}


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "scenarios",
        nargs="+",
        choices=["long-poll", "big-room", "federation-backlog", "chaos", "all"],
        help="要执行的场景（all = 全部）",
    )
    parser.add_argument(
        "--base-url", default=os.environ.get("BASE_URL", "http://127.0.0.1:8008")
    )
    parser.add_argument(
        "--result-dir", default=os.environ.get("RESULT_DIR", "artifacts/slo-local")
    )
    parser.add_argument("--k6-bin", default=os.environ.get("K6_BIN", "k6"))
    parser.add_argument(
        "--redis-container", default=os.environ.get("REDIS_CONTAINER", "synapse-redis")
    )
    parser.add_argument(
        "--postgres-container",
        default=os.environ.get("POSTGRES_CONTAINER", "synapse-postgres"),
    )
    parser.add_argument("--app-container", default=os.environ.get("APP_CONTAINER", ""))
    parser.add_argument("--db-user", default=os.environ.get("DB_USER", "synapse"))
    parser.add_argument("--db-name", default=os.environ.get("DB_NAME", "synapse"))
    parser.add_argument(
        "--long-poll-vus", type=int, default=int(os.environ.get("LONG_POLL_VUS", "20"))
    )
    parser.add_argument(
        "--sender-vus", type=int, default=int(os.environ.get("SENDER_VUS", "2"))
    )
    parser.add_argument("--duration", default=os.environ.get("DURATION", "20s"))
    parser.add_argument(
        "--long-poll-timeout-ms",
        type=int,
        default=int(os.environ.get("LONG_POLL_TIMEOUT_MS", "10000")),
    )
    parser.add_argument(
        "--room-members", type=int, default=int(os.environ.get("ROOM_MEMBERS", "30"))
    )
    parser.add_argument(
        "--send-iters", type=int, default=int(os.environ.get("SEND_ITERS", "5"))
    )
    parser.add_argument(
        "--send-interval-ms",
        type=int,
        default=int(os.environ.get("SEND_INTERVAL_MS", "100")),
    )
    parser.add_argument(
        "--fed-messages", type=int, default=int(os.environ.get("FED_MESSAGES", "20"))
    )
    parser.add_argument(
        "--probe-duration", default=os.environ.get("PROBE_DURATION", "5s")
    )
    parser.add_argument(
        "--probe-timeout-ms",
        type=int,
        default=int(os.environ.get("PROBE_TIMEOUT_MS", "3000")),
    )
    parser.add_argument(
        "--probe-vus", type=int, default=int(os.environ.get("PROBE_VUS", "2"))
    )
    parser.add_argument(
        "--probe-sleep-ms",
        type=int,
        default=int(os.environ.get("PROBE_SLEEP_MS", "100")),
    )
    return parser


def main() -> int:
    parser = build_parser()
    args = parser.parse_args()
    selected = args.scenarios
    if "all" in selected:
        selected = ["long-poll", "big-room", "federation-backlog", "chaos"]

    result_dir = Path(args.result_dir)
    if not result_dir.is_absolute():
        result_dir = REPO_ROOT / result_dir
    result_dir.mkdir(parents=True, exist_ok=True)

    runners = {
        "long-poll": scenario_long_poll,
        "big-room": scenario_big_room,
        "federation-backlog": scenario_federation_backlog,
        "chaos": scenario_chaos,
    }
    results: dict[str, object] = {
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "base_url": args.base_url,
        "scenarios": {},
    }
    for name in selected:
        scenario_dir = result_dir / name
        scenario_dir.mkdir(parents=True, exist_ok=True)
        print(f"[run_slo] running {name} ...", file=sys.stderr, flush=True)
        results["scenarios"][name] = runners[name](args, scenario_dir)

    summary_path = result_dir / "slo-summary.json"
    summary_path.write_text(
        json.dumps(results, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(f"[run_slo] wrote {summary_path}", file=sys.stderr)
    print(json.dumps(results, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
