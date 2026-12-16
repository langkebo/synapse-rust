#!/usr/bin/env python3
"""
=============================================================================
Synapse-Rust 全量 API 路由健康测试执行器
=============================================================================

特性：
  1. 自动遍历全部已定义 API 路由（来自 RouteLedger 导出的路由清单 JSON，
     覆盖 client-server / admin / federation / vendor 等全部路由）
  2. 逐路由发送请求，记录 HTTP 状态码、响应耗时、响应体结构与内容
  3. 自动校验（2026-12-14 收紧，详见 classify_verdict 文档）：
       - 状态码是否符合预期（自动学习端点是否需要认证）
       - **写端点匿名 2xx = FAIL**（鉴权缺失；公开写端点须 force_public 显式申报）
       - **405 = FAIL**（方法不允许 = handler 接线错误）；4xx 缺 errcode = WARN
       - **跨账号越权 = FAIL**：user_b 的 token 读 user_a 的私有资源必须 403
       - 响应体 JSON 字段完整性 + 类型正确性（expectations.yaml 精确规则）
       - 关键业务异常值（如 /health 必须 healthy、versions 不能为空）
  4. 写路由默认带 token 探测（authed-write），会留下持久副作用的端点由
     AUTH_WRITE_UNSAFE_* 排除表跳过；prod 环境强制关闭
  5. 汇总报告：通过/失败统计、失败接口详细信息（URL/参数/实际vs预期差异）、
     整体接口健康度评分、认证/写路由/越权三类覆盖率（JSON + Markdown + HTML）
  6. 支持配置基础 URL、认证 Token、环境变量与命令行参数，
     便于在 dev / test / prod 多环境运行
  7. 用例分层：--tier 可裁剪运行范围（L0 冒烟 / L1 匿名全量 / L2 认证读 /
     L3 认证写 / L4 语义），报告按层给出结果。L0~L3 只判「状态码 + errcode」，
     L4 用真实资源验证成功路径的响应形状与行为（见 semantic_checks.py）
  8. 数据隔离与趋势：每次运行给有状态的占位参数追加 run_nonce；运行摘要
     落 report_dir/history/history.jsonl，下次运行对比出「新增失败 / 已修复」

用法示例：
    # 使用 config.yaml 默认配置（https://matrix.test）
    python3 run_api_tests.py

    # 指定环境与地址
    python3 run_api_tests.py --env prod --base-url https://example.com

    # 手动指定 token（跳过自动登录）；写探测默认已开启
    python3 run_api_tests.py --token "syt_xxx"

    # 只做匿名探测（关闭写探测）：config.yaml 设 allow_write: false
    # 或 API_TEST_ALLOW_WRITE=0 python3 run_api_tests.py

    # 默认即用 cargo **现导出**最新路由清单（首次较慢）；也可显式给出清单文件
    python3 run_api_tests.py --ledger /path/to/ledger.json

    # 只测某个模块（registered_by 过滤，如 admin）
    python3 run_api_tests.py --only-module admin

    # 只跑冒烟 + 匿名全量（CI 提交门禁；不发起认证/写探测）
    python3 run_api_tests.py --tier l0 --tier l1

退出码：0 = 无 FAIL；1 = 存在 FAIL；2 = 运行错误
=============================================================================
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import hmac
import json
import os
import re
import struct
import subprocess
import sys
import time
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

import requests
import yaml

# ---------------------------------------------------------------------------
# 常量
# ---------------------------------------------------------------------------
SCRIPT_DIR = Path(__file__).resolve().parent
PROJECT_ROOT = SCRIPT_DIR.parent.parent
DEFAULT_CONFIG = SCRIPT_DIR / "config.yaml"
DEFAULT_EXPECTATIONS = SCRIPT_DIR / "expectations.yaml"

VERDICT_PASS = "PASS"
VERDICT_WARN = "WARN"
VERDICT_FAIL = "FAIL"
VERDICT_SKIP = "SKIP"

# 需要认证的端点的典型响应码（自动学习也使用同样集合）
AUTH_REJECT_CODES = {401, 403}
# 只有这两种 errcode 能证明「token 本身无效/缺失」。
# 403 M_FORBIDDEN 是权限语义（非成员访问房间、占位符资源不存在、账号被停用等），
# 在全量探测里占很大比例；把它一并算作「认证降级」会让覆盖门禁恒假报警。
TOKEN_INVALID_ERRCODES = {"M_UNKNOWN_TOKEN", "M_MISSING_TOKEN"}
# 路由存活但语义 4xx（占位符资源不存在 / 参数校验失败）→ 视为可用。
#
# 2026-12-14 收紧：405（方法不允许）已移出本集合。路由清单声明了该方法，请求却
# 得到「方法不允许」，只可能是 handler 接线错误（挂错方法 / 被同名路由覆盖），
# 不是占位符资源导致的语义错误；此前算 PASS 等于给接线回归开绿灯。
# 404 仍在本集合内，但**只有响应体带 Matrix errcode 时才判 PASS**：裸 404
# （无 errcode）说明请求没落到任何 handler，即路由未注册 / 前缀不匹配。
ACCEPTABLE_4XX = {400, 404, 406, 409, 410, 422}
# 方法不允许：一律视为接线错误（见上）
METHOD_NOT_ALLOWED = 405
# 写操作（默认只做匿名探测，防止数据副作用）
WRITE_METHODS = {"POST", "PUT", "PATCH", "DELETE"}
SAFE_METHODS = {"GET", "HEAD", "OPTIONS"}

ENV_OVERRIDES = {
    "env": "API_TEST_ENV",
    "base_url": "API_TEST_BASE_URL",
    "auth_token": "API_TEST_TOKEN",
    "verify_tls": "API_TEST_VERIFY_TLS",
    "timeout": "API_TEST_TIMEOUT",
    "concurrency": "API_TEST_CONCURRENCY",
    "allow_write": "API_TEST_ALLOW_WRITE",
}


# ---------------------------------------------------------------------------
# 数据结构
# ---------------------------------------------------------------------------
@dataclass
class ProbeSpec:
    """单个请求探测（匿名 / 认证）的定义。"""

    label: str  # anonymous | authed
    method: str
    url: str  # 已实例化的完整 URL（不含 base_url）
    body: str | None = None
    is_write: bool = False
    # 用例分层：L0 冒烟（关键公开端点）/ L1 匿名全量 / L2 认证读 / L3 认证写。
    # `--tier` 可只跑其中若干层（如 CI 提交门禁只跑 L0,L1）。
    tier: str = "L1"


@dataclass
class ProbeResult:
    """单个探测的执行结果。"""

    spec: ProbeSpec
    verdict: str = VERDICT_FAIL
    http_status: int | None = None
    duration_ms: float = 0.0
    content_type: str = ""
    body: str = ""
    parsed_json: Any | None = None
    checks: list[str] = field(default_factory=list)  # 人类可读的校验说明
    issues: list[str] = field(default_factory=list)  # 失败/警告原因
    error: str | None = None  # 连接错误等
    # 本探测**实际**是否带了访问令牌。
    #
    # 存在的理由（2026-10-10）：报告此前只记录「写探测开/关」，于是**认证完全失败、
    # 全部降级为匿名探测**时，评分口径毫无变化 —— 1016/1016、健康度 100/100、
    # exit 0，而实际只是"匿名访问被正确拒绝"，跟接口功能正确性无关。
    # 这是典型的「不会失败的门禁」：看起来恒绿，实则什么都没验证。
    # 现在把"是否真的带上了 token"变成一等数据，认证覆盖率随之可计算、可门禁。
    used_token: bool = False


@dataclass
class CaseResult:
    """一条路由的测试结果（含一个或多个探测）。"""

    method: str
    path: str
    registered_by: str
    probes: list[ProbeResult] = field(default_factory=list)

    @property
    def verdict(self) -> str:
        """端点级判定：最差探测决定。SKIP 优先，其次 FAIL，再 WARN，最后 PASS。"""
        if not self.probes:
            return VERDICT_SKIP
        order = {VERDICT_FAIL: 0, VERDICT_WARN: 1, VERDICT_PASS: 2, VERDICT_SKIP: 3}
        return min(self.probes, key=lambda p: order.get(p.verdict, 0)).verdict

    @property
    def max_duration_ms(self) -> float:
        return max((p.duration_ms for p in self.probes), default=0.0)

    def all_issues(self) -> list[str]:
        out: list[str] = []
        for p in self.probes:
            for i in p.issues:
                out.append(f"[{p.label} {p.spec.method}] {i}")
        return out


# ---------------------------------------------------------------------------
# 配置加载
# ---------------------------------------------------------------------------
def load_yaml(path: Path) -> dict:
    if not path.exists():
        return {}
    with open(path, "r", encoding="utf-8") as f:
        return yaml.safe_load(f) or {}


def _coerce_bool(v: Any) -> bool:
    if isinstance(v, bool):
        return v
    return str(v).strip().lower() in {"1", "true", "yes", "on"}


def _apply_credential_override(
    cfg: dict, section: str, field_name: str, env: str
) -> None:
    """SEC-02: 凭据可由环境变量注入，仓库里不再存放口令字面量。"""
    raw = os.environ.get(env)
    if raw is None:
        return
    section_cfg = cfg.get(section)
    if not isinstance(section_cfg, dict):
        section_cfg = {}
        cfg[section] = section_cfg
    section_cfg[field_name] = raw


def load_config(cli: argparse.Namespace) -> dict:
    cfg = load_yaml(DEFAULT_CONFIG)
    # 环境变量覆盖
    for key, env in ENV_OVERRIDES.items():
        if os.environ.get(env) is not None:
            raw = os.environ[env]
            cfg[key] = (
                _coerce_bool(raw) if key in {"verify_tls", "allow_write"} else raw
            )
    # README 已文档化的凭据变量此前并未接线，导致 config.yaml 只能写死口令（SEC-02）。
    _apply_credential_override(cfg, "auth", "username", "API_TEST_USER")
    _apply_credential_override(cfg, "auth", "password", "API_TEST_PASSWORD")
    _apply_credential_override(cfg, "admin", "username", "API_TEST_ADMIN_USER")
    _apply_credential_override(cfg, "admin", "password", "API_TEST_ADMIN_PASSWORD")
    # 命令行覆盖
    if cli.env:
        cfg["env"] = cli.env
    if cli.base_url:
        cfg["base_url"] = cli.base_url.rstrip("/")
    if cli.token:
        cfg["auth_token"] = cli.token
    if cli.verify_tls is not None:
        cfg["verify_tls"] = cli.verify_tls
    if cli.timeout:
        cfg["timeout"] = float(cli.timeout)
    if cli.concurrency:
        cfg["concurrency"] = int(cli.concurrency)
    if cli.allow_write:
        cfg["allow_write"] = True
    if cli.ledger:
        cfg["ledger_path"] = cli.ledger
    if cli.report_dir:
        cfg["report_dir"] = cli.report_dir
    # 归一化
    cfg.setdefault("verify_tls", True)
    cfg.setdefault("timeout", 10.0)
    cfg.setdefault("concurrency", 8)
    cfg.setdefault("request_delay", 0.0)
    cfg.setdefault("max_response_bytes", 4096)
    # 写探测（authed-write）默认开启：只做匿名探测时，写路由的鉴权完全没有被
    # 正向验证过（「匿名 401 = PASS」）。副作用风险由 AUTH_WRITE_UNSAFE_* 排除表
    # 兜底；prod 环境仍强制关闭（见本函数末尾）。
    # 关闭方式：config.yaml 里 `allow_write: false`，或 API_TEST_ALLOW_WRITE=0。
    cfg.setdefault("allow_write", True)
    cfg.setdefault("path_params", {})
    # 用例分层：--tier 可重复；未指定或包含 all → 运行全部分层
    _tiers = {t.upper() for t in (getattr(cli, "tier", None) or [])}
    cfg["tiers"] = set(TIER_ALL) if (not _tiers or "ALL" in _tiers) else _tiers
    # TLS 校验目标：True=系统信任库；也可为字符串（CA bundle 路径）
    # 自动探测 mkcert 根 CA（开发/测试环境常用 mkcert 签发受信证书）
    if cfg.get("verify_tls") is True:
        mkcert_ca = _find_mkcert_ca()
        if mkcert_ca:
            cfg["verify_tls"] = mkcert_ca
    # prod 环境强制禁止写探测
    if cfg.get("env") == "prod":
        cfg["allow_write"] = False
    return cfg


def _find_mkcert_ca() -> str | None:
    """定位 mkcert 根 CA（rootCA.pem），供 requests 校验自签/本地 CA 证书。"""
    candidates: list[Path] = []
    caroot = os.environ.get("MKCERT_CAROOT")
    if caroot:
        candidates.append(Path(caroot) / "rootCA.pem")
    try:
        proc = subprocess.run(
            ["mkcert", "-CAROOT"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if proc.returncode == 0:
            candidates.append(Path(proc.stdout.strip()) / "rootCA.pem")
    except (FileNotFoundError, subprocess.SubprocessError):
        pass
    # macOS 常见位置兜底
    candidates.append(
        Path.home() / "Library" / "Application Support" / "mkcert" / "rootCA.pem"
    )
    for c in candidates:
        if c.exists():
            return str(c)
    return None


# ---------------------------------------------------------------------------
# 路由清单加载（RouteLedger 导出 JSON）
# ---------------------------------------------------------------------------
def export_ledger(profile: str = "default") -> Path | None:
    """调用 cargo 编译并运行 synapse_ledger_export，返回导出 JSON 路径。

    使用与 `deploy.sh --all`（all-extensions）部署镜像一致的 features，
    确保 ledger 覆盖全部已编译路由（含 server-notifications / beacons /
    voip-tracking / privacy-ext / builtin-oidc）。
    """
    features = "all-extensions"
    out = (
        SCRIPT_DIR
        / "reports"
        / f"ledger_{profile}_{datetime.now(tz=timezone.utc).astimezone().strftime('%Y%m%d_%H%M%S')}.json"
    )
    out.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        "cargo",
        "run",
        "--quiet",
        "--no-default-features",
        "--features",
        features,
        "--bin",
        "synapse_ledger_export",
        "--",
        f"--profile={profile}",
        f"--output={out}",
    ]
    print(f"[ledger] 编译并导出路由清单（首次较慢）：{' '.join(cmd)}")
    t0 = time.time()
    proc = subprocess.run(
        cmd,
        cwd=str(PROJECT_ROOT),
        capture_output=True,
        text=True,
        timeout=3600,
        check=False,
    )
    if proc.returncode != 0:
        print(
            f"[ledger] 导出失败（exit={proc.returncode}）：\n{proc.stderr[-2000:]}",
            file=sys.stderr,
        )
        return None
    print(f"[ledger] 导出完成（{time.time() - t0:.1f}s）：{out}")
    return out


def resolve_ledger(cfg: dict) -> Path | None:
    """解析**显式**指定的路由清单（`config.yaml#ledger_path` 或 `--ledger`）。

    ⚠️ 刻意**没有**「回退到提交进仓库的某份 ledger」这一分支：`scripts/api_test/ledger.json`
    曾经就是那种默认值，冻结在 2026-08-12（1043 条）却仍被 4 个脚本当输入 ——
    本地跑出来的结论自成一体、却是过期的（见 `docs/前缀命名空间治理方案-2026-10-08.md` §13.35）。
    清单只有两个合法来源：① 本进程现导出（`export_ledger`）；② 调用方显式给出的路径。
    """
    raw = cfg.get("ledger_path")
    if not raw or str(raw).strip().lower() == "auto":
        return None
    p = Path(str(raw))
    if not p.is_absolute():
        p = (SCRIPT_DIR / p).resolve()
    if not p.exists():
        raise FileNotFoundError(f"指定的路由清单不存在：{p}")
    return p


def load_ledger(path: Path) -> list[dict]:
    with open(path, "r", encoding="utf-8") as f:
        data = json.load(f)
    entries = data.get("entries") or data.get("routes") or []
    print(f"[ledger] 加载路由清单：{path.name}（{len(entries)} 条 (method, path)）")
    return entries


# ---------------------------------------------------------------------------
# 路径实例化
# ---------------------------------------------------------------------------
PLACEHOLDER_PATTERN = re.compile(r"\{([^}]+)\}")
GENERIC_VALUE = "apitest-placeholder"

# 参数名 → 值（与 config.yaml path_params 合并，这里提供启发式兜底）
DEFAULT_PARAM_VALUES: dict[str, str] = {
    "user_id": "@testuser1:matrix.test",
    "user": "testuser1",
    "user_name": "testuser1",
    "room_id": "!apitest-nosuchroom:matrix.test",
    "room": "!apitest-nosuchroom:matrix.test",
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
    "sender": "@testuser1:matrix.test",
    "thread_id": "$apitest-nosuchevent:matrix.test",
    "token": "apitest-token-0000",
    "id": "apitest-0000",
    "name": "apitest-name",
    "network_id": "apitest-network",
    "appservice_id": "apitest-as",
}


def instantiate_path(path: str, param_values: dict[str, str]) -> tuple[str, str | None]:
    """把 /rooms/{room_id}/messages 实例化为可请求路径。

    返回 (url, error)。无法实例化时 error 非空（如未知参数、参数值含非法字符）。
    """

    def repl(m: re.Match) -> str:
        name = m.group(1)
        val = param_values.get(name, DEFAULT_PARAM_VALUES.get(name, GENERIC_VALUE))
        # 参数值必须无空格/斜杠/花括号，避免污染路径结构
        if re.search(r"[\s/{}\\]", val):
            raise ValueError(f"参数 {{{name}}} 的值不安全：{val!r}")
        return val

    try:
        return PLACEHOLDER_PATTERN.sub(repl, path), None
    except ValueError as e:
        return path, str(e)


# ---------------------------------------------------------------------------
# 自动登录
# ---------------------------------------------------------------------------
def login_with_credentials(
    base_url: str, verify: Any, timeout: float, username: str, password: str
) -> tuple[str | None, str | None, str | None]:
    """用指定凭据登录，返回 (access_token, user_id, error)。

    越权矩阵需要两个**不同账号**的 token 与 user_id，因此不能复用只返回 token 的
    `auto_login`。
    """
    payload = {
        "type": "m.login.password",
        "identifier": {"type": "m.id.user", "user": username},
        "password": password,
    }
    try:
        resp = requests.post(
            f"{base_url}/_matrix/client/v3/login",
            json=payload,
            timeout=timeout,
            verify=verify,
        )
        if resp.status_code == 200:
            data = resp.json() or {}
            token = data.get("access_token")
            if token:
                return token, data.get("user_id"), None
            return None, None, f"登录返回 200 但缺少 access_token：{resp.text[:200]}"
        return None, None, f"登录失败 HTTP {resp.status_code}：{resp.text[:200]}"
    except requests.RequestException as e:
        return None, None, f"登录请求异常：{e}"


def auto_login(
    cfg: dict, base_url: str, verify: Any, timeout: float
) -> tuple[str | None, str | None]:
    """尝试用普通用户凭据登录获取 token。返回 (token, error)。"""
    username = (cfg.get("auth") or {}).get("username")
    password = (cfg.get("auth") or {}).get("password")
    if not username or not password:
        return None, "未配置 auth.username/password"
    token, _user_id, err = login_with_credentials(
        base_url, verify, timeout, username, password
    )
    return token, err


def whoami(
    base_url: str, verify: Any, timeout: float, token: str
) -> tuple[str | None, str | None]:
    """用 access_token 查 whoami，返回 (user_id, error)。"""
    try:
        resp = requests.get(
            f"{base_url}/_matrix/client/v3/account/whoami",
            headers={"Authorization": f"Bearer {token}"},
            timeout=timeout,
            verify=verify,
        )
        if resp.status_code == 200:
            return (resp.json() or {}).get("user_id"), None
        return None, f"whoami 失败 HTTP {resp.status_code}"
    except requests.RequestException as e:
        return None, f"whoami 请求异常：{e}"


def _prepare_cross_account(
    cfg: dict, base_url: str, verify: Any, timeout: float
) -> tuple[str | None, str | None, str | None]:
    """准备跨账号越权矩阵，返回 (user_b token, user_a user_id, error)。

    矩阵只需要两样东西：**user_b 的 token** 和 **user_a 的 user_id**
    （被访问的资源归属方）。每个配置项都支持三种来源，优先级从高到低：
      1. test_users.*.auth_token / user_id（config.yaml 直接指定）
      2. 环境变量 API_TEST_USER_B_TOKEN / API_TEST_USER_A_ID
      3. username + password 登录（user_a 的 user_id 取自登录响应或 whoami）
    这样在**密码登录被禁用**的部署里也能跑越权矩阵，只要提供 token。
    """
    users = cfg.get("test_users") or {}
    user_a = users.get("user_a") or {}
    user_b = users.get("user_b") or {}

    token_b = user_b.get("auth_token") or os.environ.get("API_TEST_USER_B_TOKEN")
    user_b_id: str | None = None
    if not token_b:
        if not user_b.get("username") or not user_b.get("password"):
            return None, None, "未配置 test_users.user_b（auth_token 或用户名/口令）"
        token_b, user_b_id, err = login_with_credentials(
            base_url, verify, timeout, user_b["username"], user_b["password"]
        )
        if not token_b:
            return None, None, f"user_b 登录失败：{err}"
    if not user_b_id:
        user_b_id, _err = whoami(base_url, verify, timeout, token_b)

    user_a_id = user_a.get("user_id") or os.environ.get("API_TEST_USER_A_ID")
    if not user_a_id:
        if not user_a.get("username") or not user_a.get("password"):
            return None, None, "未配置 test_users.user_a（user_id 或用户名/口令）"
        _token_a, user_a_id, err = login_with_credentials(
            base_url, verify, timeout, user_a["username"], user_a["password"]
        )
        if not user_a_id:
            return None, None, f"user_a 登录失败：{err}"

    if user_b_id and user_b_id == user_a_id:
        return None, None, "user_a 与 user_b 解析为同一账号，无法构造越权矩阵"
    return token_b, user_a_id, None


def auto_login_admin(
    cfg: dict, base_url: str, verify: Any, timeout: float
) -> tuple[str | None, str | None]:
    admin_cfg = cfg.get("admin") or {}
    # 优先使用直接注入的 admin token（配置 admin.auth_token 或环境变量 API_TEST_ADMIN_TOKEN）
    preset = admin_cfg.get("auth_token") or os.environ.get("API_TEST_ADMIN_TOKEN") or ""
    if preset:
        return preset, None
    username = admin_cfg.get("username")
    password = admin_cfg.get("password")
    if not username or not password:
        return (
            None,
            "未配置 admin.password（请设置环境变量 API_TEST_ADMIN_PASSWORD，或配置 admin.auth_token）",
        )
    payload = {
        "type": "m.login.password",
        "identifier": {"type": "m.id.user", "user": username},
        "password": password,
    }
    # 部署默认对 admin 强制 MFA（ADMIN_MFA_REQUIRED=true）：登录需附带当前 TOTP
    mfa_secret = _load_admin_mfa_secret(cfg)
    if mfa_secret:
        payload["mfa_code"] = _generate_totp(mfa_secret)
    try:
        resp = requests.post(
            f"{base_url}/_matrix/client/v3/login",
            json=payload,
            timeout=timeout,
            verify=verify,
        )
        if resp.status_code == 200:
            token = (resp.json() or {}).get("access_token")
            if token:
                return token, None
            return None, "admin 登录返回 200 但缺少 access_token"
        return None, f"admin 登录失败 HTTP {resp.status_code}"
    except requests.RequestException as e:
        return None, f"admin 登录请求异常：{e}"


# ---------------------------------------------------------------------------
# 管理员 MFA（TOTP）支持
# ---------------------------------------------------------------------------
# 部署默认对 admin 强制 MFA（ADMIN_MFA_REQUIRED=true）。除登录需带 mfa_code 外，
# 敏感 admin 操作还需请求头 x-admin-mfa-code（当前 TOTP）。服务端判定见
# synapse-web/src/utils/admin_auth.rs::is_sensitive_admin_request：
#   写方法（POST/PUT/PATCH/DELETE）一律敏感；
#   读方法仅 /v1/security、/v1/server、/v1/media/quarantine 前缀，
#   以及**响应体含凭据**的 /v1/registration_tokens（SEC-05）敏感。
# 此处复刻该判定，并对敏感读端点自动附带 TOTP，覆盖这层 MFA。
ADMIN_MFA_SECRET_ENV = "API_TEST_ADMIN_MFA_SECRET"
DEPLOY_ENV_FILE = PROJECT_ROOT / "docker" / "deploy" / ".env"
_SENSITIVE_ADMIN_READ_PREFIXES = (
    "/_synapse/admin/v1/security",
    "/_synapse/admin/v1/server",
    "/_synapse/admin/v1/media/quarantine",
    "/_synapse/admin/v1/registration_tokens",
)


def _load_admin_mfa_secret(cfg: dict) -> str | None:
    """定位 admin MFA 共享密钥（base32）。优先级：环境变量 > config > deploy/.env。"""
    secret = os.environ.get(ADMIN_MFA_SECRET_ENV) or ""
    if not secret:
        secret = (cfg.get("admin") or {}).get("mfa_secret") or ""
    if not secret and DEPLOY_ENV_FILE.exists():
        for line in DEPLOY_ENV_FILE.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if line.startswith("ADMIN_MFA_SHARED_SECRET="):
                secret = line.split("=", 1)[1].strip().strip('"').strip("'")
                break
    secret = secret.strip()
    return secret or None


def _decode_base32_secret(secret: str) -> bytes:
    """复刻服务端 decode_base32_secret：忽略空格与 -，= 截断，非法字符则回退原始字节。"""
    bits = 0
    bit_count = 0
    output = bytearray()
    for ch in secret:
        if ch in (" ", "-"):
            continue
        if ch == "=":
            break
        up = ch.upper()
        if "A" <= up <= "Z":
            value = ord(up) - ord("A")
        elif "2" <= ch <= "7":
            value = (ord(ch) - ord("2")) + 26
        else:
            return secret.encode("utf-8")
        bits = (bits << 5) | value
        bit_count += 5
        while bit_count >= 8:
            bit_count -= 8
            output.append((bits >> bit_count) & 0xFF)
            bits &= (1 << bit_count) - 1
    if not output:
        return secret.encode("utf-8")
    return bytes(output)


def _generate_totp(secret: str, at_time: float | None = None) -> str:
    """按 RFC 6238 生成 6 位 TOTP（HMAC-SHA1、30s 步长），与服务端算法一致。"""
    key = _decode_base32_secret(secret)
    step = int((time.time() if at_time is None else at_time) // 30)
    digest = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    offset = digest[19] & 0x0F
    binary = (
        ((digest[offset] & 0x7F) << 24)
        | (digest[offset + 1] << 16)
        | (digest[offset + 2] << 8)
        | digest[offset + 3]
    )
    return f"{binary % 1_000_000:06d}"


def _is_sensitive_admin_endpoint(method: str, url: str) -> bool:
    """复刻服务端 is_sensitive_admin_request：写方法一律敏感；读方法按前缀判定。"""
    if method.upper() in WRITE_METHODS:
        return True
    return url.startswith(_SENSITIVE_ADMIN_READ_PREFIXES)


# ---------------------------------------------------------------------------
# 测试计划生成
# ---------------------------------------------------------------------------
# 认证方式不适用 bearer token 的端点前缀：
#   - federation 路由需联邦签名认证（X-Matrix 签名），非 bearer
#   - appservice 路由需 as_token（hs_token），非用户 token
#   - download_signed 需签名 URL（MSC3916）
#   - external webhook 路由使用自定义头鉴权（webhook_auth_guard），非 bearer
# 这些端点只做匿名探测（验证路由存活 + 鉴权边界），不做 authed 探测。
AUTH_BEARER_INAPPLICABLE_PREFIXES = (
    "/_matrix/federation/",
    "/_synapse/federation/",
    "/_matrix/app/",
    "/_matrix/media/v3/download_signed",
    "/_synapse/external/",
)

# 会话/账户破坏性写端点：携带 token 探测会终止当前会话或销毁账户状态，
# 导致同一次运行中后续所有带 token 的探测连锁返回 401（自我污染 token）。
# 这类端点只做匿名探测（仍可验证鉴权边界），不做 authed-write 探测。
AUTH_WRITE_DESTRUCTIVE_ROUTES = {
    ("POST", "/_matrix/client/v3/logout"),
    ("POST", "/_matrix/client/v3/logout/all"),
    ("POST", "/_matrix/client/v1/account/deactivate"),
    ("POST", "/_matrix/client/v1/account/password"),
    ("POST", "/_matrix/client/v3/account/deactivate"),
    ("POST", "/_matrix/client/v3/account/password"),
    ("POST", "/_matrix/client/v3/delete_devices"),
    ("DELETE", "/_matrix/client/v3/devices/{device_id}"),
    ("POST", "/_matrix/client/v3/refresh"),
}

# ---- 写探测的副作用排除表（deny-list）----
#
# 2026-12-14 起写探测默认开启（dev/test），因此必须逐族排除「空 body 也会留下
# 持久副作用」的写路由。只排 logout / 改密这类**显式破坏性**端点远远不够：
# 实测 `POST /createRoom` 会真实建房、`PUT /profile/{user_id}/displayname` 会改
# 显示名、`POST /pushers` 会注册推送器，而 `/_matrix/vendor/v1/*`、
# `/_synapse/admin/*` 几乎全是写业务状态的端点。
#
# 判定口径：**宁可漏测，不可改数据**。命中下列前缀/片段的路由只做匿名探测
# （仍验证「匿名被 401/403 拒绝」），不做 authed-write 探测。
#
# 未命中的写路由基本都是「占位符资源作用域」（`/rooms/{room_id}/send/...` 等）：
# 空 body + 确定性不存在的 room_id/event_id 只会得到 404/403，不会落库 ——
# 这正是「写路由鉴权被正向验证」那部分覆盖率的来源。
AUTH_WRITE_UNSAFE_PREFIXES = (
    "/_synapse/",  # admin / worker / room_summary / federation 内部写端点
    "/_matrix/vendor/",  # 业务扩展 API：建房/好友/空间/语音/组件，空 body 也可能落库
    "/_matrix/media/",  # 媒体上传/删除：写入对象存储并产生真实文件
    "/_matrix/app/",  # appservice 事务：写事务会向 AS 重放事件
    "/_matrix/federation/",  # 联邦事务（本就不做 bearer 探测，这里双保险）
)

AUTH_WRITE_UNSAFE_MARKERS = (
    "/account/",  # 3PID 绑定、改密、停用账户、访客升级
    "account_data",  # 覆盖用户/房间级 account data
    "createRoom",  # 空 body 也会真实建房间
    "register",  # 注册 / 访客注册 / 验证码：创建账号
    "login",  # 登录会新建设备与 access token
    "logout",  # 终止当前会话（自我污染 token）
    "refresh",  # 轮换 token，使当前 token 立即失效
    "delete_devices",  # 批量删除设备（不可逆）
    "devices",  # 改设备显示名 / 删设备
    "/keys/",  # 上传设备密钥/签名/备份会污染 E2EE 状态
    "room_keys",  # 密钥备份写入
    "/profile/",  # 改显示名 / 头像 / 扩展资料字段
    "/presence/",  # 在线状态
    "pushers",  # 推送器：可能触发真实推送
    "pushrules",  # 推送规则写入
    "filter",  # 每次调用都会新增一条 filter 记录
    "tags",  # 房间标签
    "typing",  # 输入状态
    "sendToDevice",  # 向设备队列投递事件
    "directory/",  # 房间别名/目录写入（全局命名空间）
    "rendezvous",  # 三方 rendezvous 会话
    "rtc/",  # 语音/视频 token 与会议状态
    "upload",  # 媒体/附件上传（含 chunk 系列）
    "openid/",  # 签发 openid token
    "dehydrated_device",  # 创建/删除脱水设备
    "notifications",  # 通知 ack 会改变通知状态
    "upgrade",  # 房间升级（不可逆）
    "appservice",  # AS 代理/事务
    "proxy",  # AS 代理透传
    "/admin/",  # client 命名空间下的 admin 写端点
)

# 跨账号越权探测：只对「按 {user_id} 隔离的私有读端点」发起。
#
# 语义：用 user_b 的 token 去读 user_a 的私有数据（account_data / filter / tags）。
# 期望被 403 拒绝；一旦返回 2xx 就说明**归属校验缺失**（横向越权）。
# 只做读方法：写方法会在 body 校验阶段先短路，测不到归属检查，还可能真写数据。
CROSS_ACCOUNT_USER_SCOPE = re.compile(
    r"^/_matrix/client/(?:v3|r0|v1)/user/\{user_id\}/"
)


def _write_probe_is_safe(method: str, path: str) -> bool:
    """该写路由能否安全地做「带 token 的空 body 探测」（无持久副作用）。

    path 是**路由模板**（含 `{room_id}` 等占位符），不是实例化后的 URL。
    """
    method = method.upper()
    if method not in WRITE_METHODS:
        return False
    if (method, path) in AUTH_WRITE_DESTRUCTIVE_ROUTES:
        return False
    if path.startswith(AUTH_WRITE_UNSAFE_PREFIXES):
        return False
    return not any(marker in path for marker in AUTH_WRITE_UNSAFE_MARKERS)


# ---------------------------------------------------------------------------
# 用例分层（tier）
# ---------------------------------------------------------------------------
# 全量探测约 1400+ 次，单次运行受服务端限流约束，不适合放进「每次提交」的门禁。
# 分层后可按成本-收益裁剪：
#   L0 冒烟    —— 精选关键公开端点（健康检查 / versions / login / well-known /
#                 capabilities），无 token 也能跑，适合最频繁的门禁；
#   L1 匿名全量 —— 所有路由的匿名探测（鉴权边界 + 路由存活 + 无 5xx）；
#   L2 认证读  —— 带 token 的安全方法探测 + 跨账号越权矩阵；
#   L3 认证写  —— 带 token 的写方法探测（受 AUTH_WRITE_UNSAFE_* 排除表约束）；
#   L4 语义    —— 用真实资源（建房 / invite-only 房间 / 上传媒体）验证成功路径的
#                 响应形状与行为是否满足外部规范（见 semantic_checks.py）。
#
# L0~L3 的判据都是「状态码 + errcode」：占位符资源返回 4xx 即 PASS，成功路径的
# 响应体基本不被读到；而 expectations.yaml 的 baseline 段又是从实现自己录的。于是
# 「形状本身就是缺陷」的问题（count 形状、total 语义、force join 不 force）在
# L0~L3 里**原理上不可见**，健康度会长期停在 99.9%。L4 用来补这个盲区：
# 断言的是 Matrix / Synapse 的外部规范与语义不变式，不是实现的自证。
# L4 会产生持久副作用（测试房间/媒体），prod 环境自动跳过。
TIER_ALL = ("L0", "L1", "L2", "L3", "L4")
TIER_LABELS = {
    "L0": "冒烟（精选关键公开端点）",
    "L1": "匿名全量（鉴权边界 / 路由存活）",
    "L2": "认证读（安全方法 + 越权矩阵）",
    "L3": "认证写（写方法鉴权）",
    "L4": "语义（真实资源 + 规范断言）",
}
# L0 冒烟路由：只认可匿名访问的关键入口。命中 = 一次运行就能判断
# 「服务是否活着、客户端能否发现登录方式」，失败时无需等全量跑完。
SMOKE_PATH_PREFIXES = (
    "/health",
    "/_health",
    "/_matrix/client/versions",
    "/_matrix/client/v3/versions",
    "/_matrix/client/r0/versions",
    "/_matrix/client/v3/login",
    "/_matrix/client/r0/login",
    "/_matrix/client/v3/capabilities",
    "/_matrix/client/r0/capabilities",
    "/_matrix/client/v3/version",
    "/_matrix/client/r0/version",
    "/.well-known/matrix/",
)


def _is_smoke_route(method: str, path: str) -> bool:
    """该路由是否属于 L0 冒烟集（只对安全方法生效）。"""
    if method not in SAFE_METHODS:
        return False
    return path == "/" or path.startswith(SMOKE_PATH_PREFIXES)


# ---------------------------------------------------------------------------
# 运行级数据隔离（run nonce）
# ---------------------------------------------------------------------------
# config.yaml 的 path_params 是**全局静态**模板：并发/重跑都会复用同一批占位值
# （同一个 filter_id、同一个 txn_id），既可能命中上一次运行的残留数据，也让两次
# 运行的结果不可区分。这里在每次运行给「有状态的占位参数」追加 run_nonce 后缀，
# 使本次运行产生的资源名与历史运行天然隔离。
#
# 刻意**不**改 user_id / room_id / room_alias / sender / user / tag / scope /
# server_name / media_id：这些要么是鉴权主体、要么是真实存在的资源/枚举值，
# 篡改后会从「占位符 4xx」变成「参数非法」或改变权限语义。
RUN_SCOPED_PARAMS = (
    "event_id",
    "thread_id",
    "txn_id",
    "transaction_id",
    "filter_id",
    "device_id",
    "token",
    "id",
    "name",
    "key_name",
)

# Matrix ID 形如 `@local:domain` / `!room:domain` / `$event:domain` / `#alias:domain`
_MATRIX_ID_RE = re.compile(r"^([@!#$])([^:]*):(.+)$")


def _apply_run_isolation(param_values: dict, nonce: str) -> tuple[dict, list[str]]:
    """给有状态的占位参数追加本次运行的 nonce，返回 (新字典, 实际改动的键)。

    Matrix ID 把 nonce 插在 localpart（冒号前），保持 sigil 与 domain 合法；
    其余参数直接追加 `-<nonce>` 后缀。nonce 只含十六进制与连字符，不含
    空格/斜杠/花括号，`instantiate_path` 的安全性检查仍然通过。
    """
    isolated = dict(param_values)
    changed: list[str] = []
    for key in RUN_SCOPED_PARAMS:
        raw = param_values.get(key)
        if not isinstance(raw, str) or not raw:
            continue
        m = _MATRIX_ID_RE.match(raw)
        if m:
            sigil, localpart, domain = m.groups()
            isolated[key] = f"{sigil}{localpart}-{nonce}:{domain}"
        else:
            isolated[key] = f"{raw}-{nonce}"
        changed.append(key)
    return isolated, changed


def build_plan(entries: list[dict], cfg: dict) -> tuple[list[CaseResult], list[str]]:
    """为每条路由生成探测计划。返回 (cases, skipped_reasons)。

    SKIP 语义（2026-12-14 补齐）：被跳过的路由**仍然进入 cases 并计为 SKIP**，
    不再从统计里消失。此前占位符实例化失败的路由被直接 `continue` 掉，
    路由清单与报告口径不一致（total 偏小、跳过原因为空），也无法审计。
    """
    cases: list[CaseResult] = []
    skipped: list[str] = []
    param_values = cfg.get("path_params") or {}
    # 数据隔离：静态模板值在每次运行时追加 run_nonce，避免与历史运行/并发运行
    # 复用同一批资源名（见 _apply_run_isolation 注释）。
    if cfg.get("run_nonce"):
        param_values, _ = _apply_run_isolation(param_values, cfg["run_nonce"])
    allow_write = bool(cfg.get("allow_write"))
    token = cfg.get("_token")
    tiers = set(cfg.get("tiers") or TIER_ALL)
    tier_label = ", ".join(t for t in TIER_ALL if t in tiers)
    overrides = (load_yaml(DEFAULT_EXPECTATIONS) or {}).get("overrides") or {}

    def add_skip(method: str, path: str, registered_by: str, reason: str) -> None:
        case = CaseResult(method=method, path=path, registered_by=registered_by)
        # tier="-"：SKIP 归因于「未运行」而不是某一分层，避免污染 L1 的分层结果
        # （否则 L0-only 运行会显示「L1 匿名全量 955 跳过」，误读成全量失败）。
        probe = ProbeResult(
            spec=ProbeSpec(label="skipped", method=method, url="", tier="-")
        )
        probe.verdict = VERDICT_SKIP
        probe.issues.append(reason)
        case.probes.append(probe)
        cases.append(case)
        skipped.append(f"{method} {path} — {reason}")

    for e in entries:
        method = (e.get("method") or "GET").upper()
        path = e.get("path") or ""
        registered_by = e.get("registered_by") or "unknown"

        skip_reason = (overrides.get(f"{method} {path}") or {}).get("skip")
        if skip_reason:
            add_skip(method, path, registered_by, str(skip_reason))
            continue

        url, err = instantiate_path(path, param_values)
        if err:
            add_skip(method, path, registered_by, f"路径无法实例化：{err}")
            continue

        specs: list[ProbeSpec] = []
        is_write = method in WRITE_METHODS
        bearer_inapplicable = url.startswith(AUTH_BEARER_INAPPLICABLE_PREFIXES)

        # 1) 匿名探测（所有路由，验证「鉴权边界 + 路由存活 + 无 5xx」）
        #    关键公开端点归入 L0 冒烟层，其余匿名探测归入 L1。
        specs.append(
            ProbeSpec(
                label="anonymous",
                method=method,
                url=url,
                body="{}" if is_write and method not in {"DELETE"} else None,
                is_write=False,
                tier="L0" if _is_smoke_route(method, path) else "L1",
            )
        )

        # 2) 认证探测（无副作用方法：GET/HEAD；管理员端点使用 admin token）
        #    对 bearer 不适用的端点跳过（federation 签名 / appservice token）
        if method in SAFE_METHODS and token and not bearer_inapplicable:
            specs.append(
                ProbeSpec(
                    label="authed",
                    method=method,
                    url=url,
                    body=None,
                    is_write=False,
                    tier="L2",
                )
            )

        # 3) 写操作认证探测（默认开启；空 body 预期 4xx）
        #    跳过 bearer 不适用端点，以及会留下持久副作用的端点（见排除表）
        if (
            is_write
            and allow_write
            and token
            and not bearer_inapplicable
            and _write_probe_is_safe(method, path)
        ):
            specs.append(
                ProbeSpec(
                    label="authed-write",
                    method=method,
                    url=url,
                    body="{}" if method != "DELETE" else None,
                    is_write=True,
                    tier="L3",
                )
            )

        # 4) 跨账号越权探测：user_b 的 token 读 user_a 的私有资源，期望 403
        cross_token = cfg.get("_cross_token")
        cross_user_id = cfg.get("_cross_user_id")
        if (
            cross_token
            and cross_user_id
            and method in SAFE_METHODS
            and not bearer_inapplicable
            and CROSS_ACCOUNT_USER_SCOPE.match(path)
        ):
            cross_url, cross_err = instantiate_path(
                path, {**param_values, "user_id": cross_user_id}
            )
            if not cross_err:
                specs.append(
                    ProbeSpec(
                        label="cross-account",
                        method=method,
                        url=cross_url,
                        tier="L2",
                    )
                )

        # 分层过滤：只保留被选中的层。某路由的探测全被裁掉时，仍以 SKIP 形式
        # 进入 cases 并写明原因，避免「路由清单条数 ≠ 报告总数」的口径漂移。
        chosen = [s for s in specs if s.tier in tiers]
        if not chosen:
            add_skip(
                method,
                path,
                registered_by,
                "分层过滤：本次仅运行 "
                f"{tier_label}，该路由探测层（{', '.join(sorted({s.tier for s in specs}))}）被排除",
            )
            continue

        case = CaseResult(method=method, path=path, registered_by=registered_by)
        for spec in chosen:
            case.probes.append(ProbeResult(spec=spec))
        cases.append(case)

    return cases, skipped


# ---------------------------------------------------------------------------
# 请求执行
# ---------------------------------------------------------------------------
def _build_headers(
    probe: ProbeSpec, token: str | None, extra: dict[str, str] | None = None
) -> dict[str, str]:
    headers = {"User-Agent": "synapse-rust-api-test/1.0"}
    if probe.body is not None:
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if extra:
        headers.update(extra)
    return headers


# 429 退避重试上限：限流桶按秒补充，1~2 次退避足以吸收集群式并发探测的突发。
MAX_429_RETRIES = 2


def _retry_after_seconds(resp, attempt: int) -> float:
    raw = resp.headers.get("Retry-After")
    try:
        delay = float(raw)
    except (TypeError, ValueError):
        delay = float(attempt)
    return max(0.2, min(delay, 3.0))


def execute_probe(
    probe: ProbeSpec,
    cfg: dict,
    token: str | None,
    extra_headers: dict[str, str] | None = None,
) -> ProbeResult:
    res = ProbeResult(spec=probe)
    base_url = cfg["base_url"]
    # verify_tls: True=系统信任库 | False=跳过校验 | str=CA bundle 路径
    verify = cfg.get("verify_tls", True)
    timeout = float(cfg.get("timeout"))
    max_bytes = int(cfg.get("max_response_bytes"))

    url = f"{base_url}{probe.url}"
    attempt = 0
    while True:
        t0 = time.monotonic()
        try:
            resp = requests.request(
                probe.method,
                url,
                headers=_build_headers(probe, token, extra_headers),
                data=probe.body,
                timeout=timeout,
                verify=verify,
                allow_redirects=False,
            )
        except requests.exceptions.SSLError as e:
            res.error = f"TLS 校验失败（可用 --no-verify-tls 或配置 verify_tls=false 关闭）：{type(e).__name__}"
            break
        except requests.exceptions.Timeout:
            res.error = f"请求超时（>{timeout}s）"
            break
        except requests.exceptions.ConnectionError as e:
            res.error = f"连接失败：{type(e).__name__}"
            break
        except requests.exceptions.RequestException as e:
            res.error = f"请求异常：{e}"
            break
        res.duration_ms = (time.monotonic() - t0) * 1000
        res.http_status = resp.status_code
        res.content_type = resp.headers.get("Content-Type", "")
        # JSON 必须从**完整响应体**解析：只留 max_bytes 给报告存储，若拿截断后的
        # 文本去 json.loads，任何超过上限的响应（/sync 实测 >8KB）都会被判成
        # 「200 但 body 不是合法 JSON」，让结构校验变成永不通过的门禁。
        full = resp.content.decode("utf-8", errors="replace")
        res.body = full[:max_bytes]
        # 尝试解析 JSON
        ct = res.content_type.lower()
        stripped = full.lstrip()
        if "json" in ct or stripped.startswith(("{", "[")):
            try:
                res.parsed_json = json.loads(full)
            except json.JSONDecodeError:
                res.parsed_json = None
                res.checks.append("响应非合法 JSON")
        # 429 是限流器按设计的拒绝，不代表端点不可用：按 Retry-After 有界退避后重试
        # （限流桶按秒补充，集群式并发探测会瞬间打满 burst；不重试会把正常限流
        # 误报成「可用性存疑」）。重试仍 429 时保持 WARN 判定。
        if res.http_status == 429 and attempt < MAX_429_RETRIES:
            attempt += 1
            delay = _retry_after_seconds(resp, attempt)
            res.checks.append(
                f"429 限流，按 Retry-After 退避 {delay:.1f}s 后重试（第 {attempt} 次）"
            )
            time.sleep(delay)
            continue
        break
    return res


# ---------------------------------------------------------------------------
# 校验
# ---------------------------------------------------------------------------
def _status_is_success(status: int) -> bool:
    return 200 <= status < 300


def _status_is_5xx(status: int | None) -> bool:
    return status is not None and 500 <= status < 600


def _json_type_name(v: Any) -> str:
    if v is None:
        return "null"
    if isinstance(v, bool):
        return "bool"
    if isinstance(v, int):
        return "integer"
    if isinstance(v, float):
        return "number"
    if isinstance(v, str):
        return "string"
    if isinstance(v, list):
        return "array"
    if isinstance(v, dict):
        return "object"
    return type(v).__name__


def validate_schema(result: ProbeResult, rule: dict, method: str, path: str) -> None:
    """按 expectations.yaml schemas 规则校验响应体。"""
    # 状态码
    exp_status = rule.get("status")
    if exp_status is not None and result.http_status != exp_status:
        result.issues.append(
            f"状态码不符合预期：实际 {result.http_status}，期望 {exp_status}"
        )
        return
    # 没写 `status` 的规则只描述**成功响应**的结构（例如占位符房间必然 403 的
    # `/rooms/{roomId}/messages`）：4xx/5xx 交给 classify_verdict 判定，
    # 不能拿成功体结构去要求错误体，否则规则会把正常的越权拒绝误判成 FAIL。
    if exp_status is None and not _status_is_success(result.http_status):
        return
    # 纯文本匹配
    if "expect_body_text" in rule:
        if result.body.strip() != rule["expect_body_text"]:
            result.issues.append(
                f"响应体文本不符：实际 {result.body.strip()[:120]!r}，期望 {rule['expect_body_text']!r}"
            )
        return
    # JSON 结构
    if result.parsed_json is None:
        if result.http_status is not None and _status_is_success(result.http_status):
            result.issues.append("200/2xx 响应但 body 不是合法 JSON")
        return
    exp_type = rule.get("type")
    if exp_type and _json_type_name(result.parsed_json) != exp_type:
        result.issues.append(
            f"顶层 JSON 类型不符：实际 {_json_type_name(result.parsed_json)}，期望 {exp_type}"
        )
        return
    # 字段存在 + 类型（P1-9：支持嵌套对象，fields 的值可以是字符串类型名，
    # 也可以是 {type, fields, non_empty} 的子规则）
    _validate_fields(result.parsed_json, rule.get("fields") or {}, "", result)
    # 非空约束
    _validate_non_empty(result.parsed_json, rule.get("non_empty") or [], "", result)


def _validate_fields(
    data: object, fields: dict, prefix: str, result: ProbeResult
) -> None:
    for fname, spec in fields.items():
        path = f"{prefix}{fname}"
        if not isinstance(data, dict):
            result.issues.append(f"顶层不是对象，无法校验字段 {path!r}")
            continue
        if fname not in data:
            result.issues.append(f"缺少字段 {path!r}（期望 {_spec_type(spec)}）")
            continue
        actual = _json_type_name(data[fname])
        expected = _spec_type(spec)
        # JSON 没有独立的 integer 类型：`number` 规则必须同时接受整数
        # （`total_room_count_estimate` 实测是 integer，写 number 才是规范意图）。
        type_ok = actual == expected or {actual, expected} == {"integer", "number"}
        if not type_ok:
            result.issues.append(
                f"字段 {path!r} 类型不符：实际 {actual}，期望 {expected}"
            )
            continue
        if isinstance(spec, dict):
            _validate_fields(data[fname], spec.get("fields") or {}, f"{path}.", result)
            _validate_non_empty(
                data[fname], spec.get("non_empty") or [], f"{path}.", result
            )


def _validate_non_empty(
    data: object, names: list[str], prefix: str, result: ProbeResult
) -> None:
    if not isinstance(data, dict):
        return
    for fname in names:
        value = data.get(fname)
        if isinstance(value, (list, dict, str)) and len(value) == 0:
            result.issues.append(f"字段 {prefix}{fname!r} 不允许为空")


def _spec_type(spec: object) -> str | None:
    if isinstance(spec, str):
        return spec
    if isinstance(spec, dict):
        value = spec.get("type")
        return value if isinstance(value, str) else None
    return None


def apply_override_checks(
    result: ProbeResult, override: dict, method: str, path: str
) -> None:
    """应用 overrides 规则中的显式期望。"""
    if "expect_status" in override:
        exp = override["expect_status"]
        if result.http_status not in exp:
            result.issues.append(
                f"状态码不符合预期：实际 {result.http_status}，期望其中之一 {exp}"
            )
    if "expect_json_field" in override:
        for k, v in override["expect_json_field"].items():
            actual = (
                (result.parsed_json or {}).get(k)
                if isinstance(result.parsed_json, dict)
                else None
            )
            if actual != v:
                result.issues.append(
                    f"业务字段 {k!r} 异常：实际 {actual!r}，期望 {v!r}"
                )
    if (
        "expect_body_text" in override
        and result.body.strip() != override["expect_body_text"]
    ):
        result.issues.append(
            f"响应体文本不符：实际 {result.body.strip()[:120]!r}，期望 {override['expect_body_text']!r}"
        )


def _extract_errcode(result: ProbeResult) -> str | None:
    """从响应体中提取 Matrix errcode。"""
    if isinstance(result.parsed_json, dict):
        return result.parsed_json.get("errcode")
    return None


def _probe_errcode(probe: ProbeResult) -> str:
    """取探测响应的 errcode（无则空串），用于识别 token 失效。"""
    code = _extract_errcode(probe)
    return code if isinstance(code, str) else ""


def classify_verdict(result: ProbeResult, override: dict, rule: dict) -> str:
    """根据探测结果判定 PASS/WARN/FAIL。

    自动学习规则（2026-12-14 收紧后）：
      - 连接层错误 / 5xx / 405              → FAIL
      - 写路由匿名 2xx                      → FAIL（鉴权缺失；公开写端点须显式 force_public）
      - 匿名探测 401/403                    → PASS（鉴权边界正确，端点需认证）
      - 匿名探测 2xx（安全方法）            → PASS（公开端点可用）
      - 404 且响应体无 errcode              → WARN（裸 404：疑似路由未注册/未接线）
      - 其它 4xx 但无 errcode               → WARN（错误响应体不合规）
      - 认证探测 2xx                        → PASS
      - 认证探测 403 + M_FORBIDDEN + error  → PASS（业务权限拒绝，占位符资源属预期）
      - 认证探测 401 + M_FORBIDDEN          → WARN（状态码与 errcode 语义错配）
      - 认证探测 401/403 + token 类 errcode → FAIL（token 无效/过期）
      - 其它 401/403                        → WARN（无法确认权限语义还是鉴权异常）
      - 越权探测 2xx                        → FAIL（user_b 读到了 user_a 的私有资源）
      - 越权探测 403 + M_FORBIDDEN + error  → PASS（归属校验生效）
      - 越权探测其它 4xx                    → WARN（归属校验前已短路，未真正验证）
      - 429                                 → WARN（触发限流）
      - HEAD                                → 只按状态码判定（无响应体可取 errcode）

    关键设计：**没有任何一条规则允许"匿名访问写端点成功"**。此前的自动学习会把
    「某条写路由掉了鉴权中间件、匿名返回 200」学习成「公开端点」并判 PASS，使鉴权
    回归反向固化成基线（删掉鉴权反而更绿）。现在公开写端点必须在 expectations.yaml
    里 `force_public: true` 显式申报，否则匿名 2xx 一律 FAIL。
    """
    label = result.spec.label
    status = result.http_status
    method = (result.spec.method or "").upper()

    # 显式规则优先
    if override and (
        "expect_status" in override
        or "expect_body_text" in override
        or "expect_json_field" in override
    ):
        if result.issues:
            return VERDICT_FAIL
        return VERDICT_PASS
    if rule and "status" in rule:
        if result.issues:
            return VERDICT_FAIL
        return VERDICT_PASS

    # 连接错误
    if result.error is not None:
        return VERDICT_FAIL
    if status is None:
        return VERDICT_FAIL

    # 5xx
    if _status_is_5xx(status):
        result.issues.append(f"服务端错误 HTTP {status}（5xx 视为接口故障）")
        return VERDICT_FAIL

    # 405：路由清单声明了该方法，请求却得到「方法不允许」→ 接线错误，一律 FAIL
    if status == METHOD_NOT_ALLOWED:
        result.issues.append(
            "HTTP 405：路由清单声明了该方法却返回「方法不允许」，"
            "属 handler 接线错误（挂错方法/被同名路由覆盖）"
        )
        return VERDICT_FAIL

    # 429 限流
    if status == 429:
        result.checks.append("触发限流（429），可用性存疑")
        return VERDICT_WARN

    errcode = _extract_errcode(result)
    error_msg = (
        result.parsed_json.get("error")
        if isinstance(result.parsed_json, dict)
        else None
    )

    # HEAD 没有响应体：errcode / error 描述这类**取自体**的判据对它天然不可满足，
    # 套用同一套规则只会造出永远摘不掉的 WARN（同一路径 GET 判 PASS、HEAD 判 WARN，
    # 就是「两个规则来源不对称」最典型的症状）。HEAD 只按状态码判定，
    # 响应体层面的合规性交给同一路径的 GET 探测负责。
    if method == "HEAD":
        if (
            _status_is_success(status)
            or status in ACCEPTABLE_4XX
            or status in AUTH_REJECT_CODES
        ):
            result.checks.append(f"HEAD 无响应体，只按状态码判定（HTTP {status}）")
            return VERDICT_PASS
        result.issues.append(f"HEAD 出现未预期状态码 {status}")
        return VERDICT_WARN

    if label == "cross-account":
        # 越权矩阵：用 user_b 的 token 读 user_a 的私有资源。
        # 这里**只有两种好结局**：403 + M_FORBIDDEN(+error)。2xx 等于越权成功。
        if _status_is_success(status):
            result.issues.append(
                f"跨账号越权：user_b 的 token 成功访问了 user_a 的私有资源"
                f"（HTTP {status}），归属校验缺失"
            )
            return VERDICT_FAIL
        if status == 403 and errcode == "M_FORBIDDEN":
            if not error_msg:
                result.issues.append(
                    "403 M_FORBIDDEN 缺少 error 描述：无法确认是归属校验拦截"
                )
                return VERDICT_WARN
            result.checks.append(
                f"跨账号越权被拒绝（403 {errcode}：{str(error_msg)[:60]}），隔离正确"
            )
            return VERDICT_PASS
        if status in AUTH_REJECT_CODES:
            if errcode in ("M_UNKNOWN_TOKEN", "M_MISSING_TOKEN"):
                result.issues.append(
                    f"跨账号探测所用 user_b token 无效（{status} {errcode}），越权未被验证"
                )
                return VERDICT_FAIL
            result.issues.append(
                f"跨账号探测被 {status} 拒绝（errcode={errcode or '缺失'}），"
                "无法确认是归属校验而非鉴权异常"
            )
            return VERDICT_WARN
        if status in ACCEPTABLE_4XX:
            result.issues.append(
                f"越权探测返回 {status}（errcode={errcode or '缺失'}）：请求在归属校验"
                "之前已短路，横向越权未被真正验证"
            )
            return VERDICT_WARN
        result.issues.append(f"越权探测出现未预期状态码 {status}")
        return VERDICT_WARN

    if label == "anonymous":
        # force_public：标注为公开的端点却拒绝匿名访问 → 疑点（WARN）
        if override.get("force_public") and status in AUTH_REJECT_CODES:
            result.issues.append("配置为公开端点，但匿名请求被 401/403 拒绝")
            return VERDICT_WARN
        if status in AUTH_REJECT_CODES:
            result.checks.append("鉴权边界正确（未带 token 被 401/403 拒绝）")
            return VERDICT_PASS
        if _status_is_success(status):
            # 写路由匿名 2xx = 鉴权中间件缺失/被绕过。这是本工具此前最大的盲区：
            # 自动学习会把「掉了鉴权」学习成「公开端点」并判 PASS。
            if method in WRITE_METHODS:
                if override.get("force_public"):
                    result.checks.append("显式申报的公开写端点，匿名 2xx 属预期")
                    return VERDICT_PASS
                result.issues.append(
                    f"写端点匿名访问返回 {status}：鉴权中间件缺失或被绕过"
                    "（若确为公开端点，请在 expectations.yaml 显式声明 force_public）"
                )
                return VERDICT_FAIL
            result.checks.append("公开端点响应 2xx")
            return VERDICT_PASS
        if status == 404 and errcode is None:
            result.issues.append(
                "HTTP 404 且响应体无 Matrix errcode：裸 404 说明请求未落到任何 "
                "handler（路由未注册/前缀不匹配），而非占位符资源不存在"
            )
            return VERDICT_WARN
        if status in ACCEPTABLE_4XX:
            if errcode is None:
                result.issues.append(f"错误响应缺少 Matrix errcode（HTTP {status}）")
                return VERDICT_WARN
            result.checks.append(
                f"路由存活（占位符资源/参数导致 {status} {errcode}，属预期）"
            )
            return VERDICT_PASS
        result.issues.append(f"匿名探测出现未预期状态码 {status}")
        return VERDICT_WARN

    if label in ("authed", "authed-write"):
        if _status_is_success(status):
            if label == "authed-write":
                result.checks.append("写操作返回 2xx（注意：真实写入可能发生）")
            else:
                result.checks.append("认证成功且响应 2xx")
            return VERDICT_PASS
        if status in AUTH_REJECT_CODES:
            if errcode == "M_FORBIDDEN":
                # 403 + M_FORBIDDEN + error 描述：业务权限拒绝（非成员访问房间数据、
                # 占位符资源不存在等），属预期。缺 error 描述则无法与「鉴权异常」区分。
                if status == 401:
                    result.issues.append(
                        "401 配 M_FORBIDDEN：状态码与 errcode 语义错配"
                        "（401 应为 M_UNKNOWN_TOKEN / M_MISSING_TOKEN）"
                    )
                    return VERDICT_WARN
                if not error_msg:
                    result.issues.append(
                        "403 M_FORBIDDEN 缺少 error 描述：无法区分业务拒绝与鉴权异常"
                    )
                    return VERDICT_WARN
                result.checks.append(
                    f"业务权限拒绝（{errcode}：{str(error_msg)[:60]}），"
                    "占位符资源/权限不足属预期"
                )
                return VERDICT_PASS
            if errcode in ("M_UNKNOWN_TOKEN", "M_MISSING_TOKEN"):
                result.issues.append(
                    f"认证探测被 {status} 拒绝（{errcode}：token 无效）"
                )
                return VERDICT_FAIL
            # M_UIA_REQUIRED / M_UNAUTHORIZED 及其它：无法确认是 token 问题还是
            # 权限语义 → 存疑。注意这里**不能**放宽成 PASS：UIA 成功路径本应有
            # 独立用例覆盖（见 api_uia_flow_tests），否则等于用白名单消警告。
            result.checks.append(
                f"认证探测被 {status} 拒绝（errcode={errcode or '未知'}），"
                "可能为权限语义而非 token 问题，标记为存疑"
            )
            return VERDICT_WARN
        if status == 404 and errcode is None:
            result.issues.append(
                "HTTP 404 且响应体无 Matrix errcode：裸 404 说明请求未落到任何 "
                "handler（路由未注册/前缀不匹配）"
            )
            return VERDICT_WARN
        if status in ACCEPTABLE_4XX:
            if errcode is None:
                result.issues.append(f"错误响应缺少 Matrix errcode（HTTP {status}）")
                return VERDICT_WARN
            result.checks.append(
                f"认证成功，占位符资源返回 {status}（{errcode}，属预期）"
            )
            return VERDICT_PASS
        result.issues.append(f"认证探测出现未预期状态码 {status}")
        return VERDICT_WARN

    return VERDICT_WARN


# ---------------------------------------------------------------------------
# 评分
# ---------------------------------------------------------------------------
VERDICT_SCORE = {VERDICT_PASS: 1.0, VERDICT_WARN: 0.5, VERDICT_FAIL: 0.0}


def score_grade(score: float) -> str:
    if score >= 95:
        return "优秀"
    if score >= 90:
        return "良好"
    if score >= 80:
        return "一般"
    if score >= 60:
        return "较差"
    return "危险"


# ---------------------------------------------------------------------------
# 报告生成
# ---------------------------------------------------------------------------
def build_report(
    cases: list[CaseResult],
    cfg: dict,
    ledger_meta: dict,
    skipped: list[str],
    started_at: str,
    duration_total: float,
) -> dict:
    # P0-5（2026-12-14）：分母统一含 SKIP。
    #
    # 此前 SKIP 被从分母里剔除，于是「跳过」不会拉低通过率与健康度 —— 跳过越多，
    # 分数越好看，而 SKIP 恰恰是「这条路由没被验证」的信号。现在 SKIP 按 0 分计入
    # 分母，并在报告里单列；报告头、模块表、历史趋势都使用同一分母，避免两份
    # 百分比对不上。
    counted = cases
    by_v = {
        VERDICT_PASS: sum(1 for c in cases if c.verdict == VERDICT_PASS),
        VERDICT_WARN: sum(1 for c in cases if c.verdict == VERDICT_WARN),
        VERDICT_FAIL: sum(1 for c in cases if c.verdict == VERDICT_FAIL),
        VERDICT_SKIP: sum(1 for c in cases if c.verdict == VERDICT_SKIP),
    }
    score = (
        sum(VERDICT_SCORE.get(c.verdict, 0.0) for c in counted) / len(counted) * 100
        if counted
        else 0.0
    )

    # ---- 认证覆盖率（一等指标）----
    #
    # 语义：**本应**带 token 的探测里，实际带上了多少。
    # 分母取 `authed` / `authed-write` 两类探测（它们的设计意图就是已认证访问），
    # 分子取其中 `used_token == True` 的。匿名探测不计入分母 —— 匿名访问成功
    # 不是"认证覆盖"。
    #
    # 为什么必须显式存在：认证一旦失败（登录被限流/锁定、token 过期），
    # 所有 authed 探测会静默塌缩成匿名 401 探测，而评分与退出码**毫无变化** ——
    # 报告会给出「100/100 优秀」。2026-10-10 实测正是如此（登录被 IP 锁定，
    # retry_after 900s，报告仍满分）。有了这个指标，退化就无处可藏。
    authed_probes = [
        p for c in cases for p in c.probes if p.spec.label in ("authed", "authed-write")
    ]
    authed_with_token = [p for p in authed_probes if p.used_token]
    auth_coverage = (
        round(len(authed_with_token) / len(authed_probes) * 100, 1)
        if authed_probes
        else None
    )
    # 只统计"带上了 token"是不够的：token 可能是**无效/过期/被吊销**的 ——
    # 此时覆盖率名义上仍是 100%，但每个 authed 探测都吃 401，等于什么都没验证。
    #
    # 注意不能把 403 算进来（2026-12-14 修正）：403 M_FORBIDDEN 是**权限语义**，
    # 对 `/admin/*`、他人的 user 资源等端点来说是 authed 探测的**正常**结果，
    # 本仓实测 47% 的 authed 探测返回 403 —— 用 401/403 合并统计会让门禁在 token
    # 完全健康时误报"认证降级"。真正的失效信号只有 401 + token 类 errcode。
    authed_token_invalid = [
        p
        for p in authed_with_token
        if p.http_status == 401 and _probe_errcode(p) in TOKEN_INVALID_ERRCODES
    ]
    token_invalid_rate = (
        round(len(authed_token_invalid) / len(authed_with_token) * 100, 1)
        if authed_with_token
        else None
    )

    # ---- 认证覆盖率的第二个维度：写路由是否被认证验证过 ----
    #
    # 报表里的「认证覆盖率 100%」只覆盖安全方法（GET/HEAD）。写路由（POST/PUT/
    # PATCH/DELETE）此前默认只有匿名探测，即写路由的鉴权与功能都没有被正向验证过。
    # 2026-12-14 起写探测默认开启，但**只对无副作用的写路由**开启（见
    # AUTH_WRITE_UNSAFE_* 排除表）；因此分母取「可安全探测的写路由」——
    # 把被有意排除的破坏性端点算进分母，会让覆盖率永远不可能达标。
    authed_safe = [p for p in authed_probes if p.spec.label == "authed"]
    authed_write = [p for p in authed_probes if p.spec.label == "authed-write"]
    # L4 语义用例不是「路由清单里的一条路由」，而是场景；把它们算进写路由覆盖率
    # 的分母/分子会让口径失真（它们没有 authed-write 探测），因此这里排除。
    write_routes = [
        c for c in cases if c.method in WRITE_METHODS and c.registered_by != "semantic"
    ]
    # L3 未选中时（如 CI 只跑 L0,L1），写探测被分层裁剪，覆盖率应为 N/A 而不是
    # 0% —— 否则报告会长期挂着一条「写路由认证缺口」，掩盖真正的回归信号。
    tiers = set(cfg.get("tiers") or TIER_ALL)
    write_probe_enabled = "L3" in tiers
    write_routes_probeable = (
        [c for c in write_routes if _write_probe_is_safe(c.method, c.path)]
        if write_probe_enabled
        else []
    )
    write_routes_authed = [
        c
        for c in write_routes_probeable
        if any(p.spec.label == "authed-write" and p.used_token for p in c.probes)
    ]
    write_auth_coverage = (
        round(len(write_routes_authed) / len(write_routes_probeable) * 100, 1)
        if write_routes_probeable
        else None
    )
    # 跨账号越权矩阵：PASS 的语义是「越权被 403 M_FORBIDDEN 拒绝」
    cross_probes = [
        p for c in cases for p in c.probes if p.spec.label == "cross-account"
    ]
    cross_blocked = [p for p in cross_probes if p.verdict == VERDICT_PASS]

    # ---- 分层结果 ----
    # 按**探测**而非路由统计：同一条路由可能同时有 L0 匿名与 L2 认证探测，
    # 只有探测级口径才能说清「这一层的质量如何」。
    by_tier: dict[str, dict[str, int]] = {
        t: {
            "total": 0,
            VERDICT_PASS: 0,
            VERDICT_WARN: 0,
            VERDICT_FAIL: 0,
            VERDICT_SKIP: 0,
        }
        for t in TIER_ALL
    }
    for c in cases:
        for p in c.probes:
            bucket = by_tier.get(p.spec.tier)
            if bucket is None:
                continue
            bucket["total"] += 1
            if p.verdict in VERDICT_SCORE or p.verdict == VERDICT_SKIP:
                bucket[p.verdict] += 1

    failures = []
    for c in cases:
        if c.verdict == VERDICT_FAIL:
            for p in c.probes:
                if p.verdict == VERDICT_FAIL:
                    failures.append(
                        {
                            "method": c.method,
                            "path": c.path,
                            "registered_by": c.registered_by,
                            "probe": p.spec.label,
                            "url": p.spec.url,
                            "request": {
                                "method": p.spec.method,
                                "body": p.spec.body,
                            },
                            "actual": {
                                "http_status": p.http_status,
                                "duration_ms": round(p.duration_ms, 1),
                                "content_type": p.content_type,
                                "body": p.body,
                                "error": p.error,
                            },
                            "expected": {
                                "http_status": (
                                    "2xx 或占位符 4xx"
                                    if p.spec.label != "anonymous"
                                    else "2xx / 401-403（鉴权）/ 占位符 4xx"
                                ),
                                "diff": p.issues,
                            },
                        }
                    )

    warns = []
    for c in cases:
        if c.verdict == VERDICT_WARN:
            for p in c.probes:
                if p.verdict == VERDICT_WARN:
                    warns.append(
                        {
                            "method": c.method,
                            "path": c.path,
                            "registered_by": c.registered_by,
                            "http_status": p.http_status,
                            "issues": p.checks + p.issues,
                        }
                    )

    # 按模块（registered_by）统计
    from collections import defaultdict

    by_module: dict[str, dict[str, int]] = defaultdict(
        lambda: {VERDICT_PASS: 0, VERDICT_WARN: 0, VERDICT_FAIL: 0, VERDICT_SKIP: 0}
    )
    for c in cases:
        by_module[c.registered_by][c.verdict] += 1
    modules = [
        {"module": m, **counts}
        for m, counts in sorted(by_module.items(), key=lambda kv: -sum(kv[1].values()))
    ]

    # 耗时统计
    durations = [c.max_duration_ms for c in cases if c.probes]
    dur = {
        "avg_ms": round(sum(durations) / len(durations), 1) if durations else 0.0,
        "max_ms": round(max(durations), 1) if durations else 0.0,
        "p95_ms": (
            round(sorted(durations)[int(len(durations) * 0.95)], 1)
            if len(durations) >= 20
            else None
        ),
    }

    slowest = sorted(
        [
            {
                "method": c.method,
                "path": c.path,
                "duration_ms": round(c.max_duration_ms, 1),
            }
            for c in cases
            if c.probes and c.verdict != VERDICT_SKIP
        ],
        key=lambda x: -x["duration_ms"],
    )[:10]

    return {
        "meta": {
            "tool": "run_api_tests.py",
            "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "started_at": started_at,
            "duration_total_s": round(duration_total, 1),
            "env": cfg.get("env"),
            "base_url": cfg.get("base_url"),
            "ledger": ledger_meta,
            "verify_tls": cfg.get("verify_tls"),
            "timeout_s": cfg.get("timeout"),
            "concurrency": cfg.get("concurrency"),
            "allow_write": bool(cfg.get("allow_write")),
            # 本次运行实际启用的分层（决定报告可比较性）
            "tiers": [t for t in TIER_ALL if t in tiers],
            # 运行级数据隔离：nonce 与被打上后缀的占位参数（便于回溯请求）
            "run_nonce": cfg.get("run_nonce"),
            "isolation_params": [
                k for k in RUN_SCOPED_PARAMS if k in (cfg.get("path_params") or {})
            ],
        },
        "summary": {
            "total": len(cases),
            "passed": by_v[VERDICT_PASS],
            "warned": by_v[VERDICT_WARN],
            "failed": by_v[VERDICT_FAIL],
            "skipped": by_v[VERDICT_SKIP],
            "pass_rate": (
                round(by_v[VERDICT_PASS] / len(counted) * 100, 1) if counted else 0.0
            ),
            "health_score": round(score, 1),
            "grade": score_grade(score),
            "probe_requests": sum(len(c.probes) for c in cases),
            "duration": dur,
            # 认证覆盖率：见上文计算处的长注释。None 表示"没有任何需要认证的探测"。
            "auth_coverage": auth_coverage,
            "authed_probes": len(authed_probes),
            "authed_probes_with_token": len(authed_with_token),
            "authed_token_invalid": len(authed_token_invalid),
            "token_invalid_rate": token_invalid_rate,
            # 安全方法（GET/HEAD）与写方法（POST/PUT/PATCH/DELETE）分开报告：
            # 合并成一个 100% 会掩盖「489 条写路由零认证验证」。
            "authed_safe_probes": len(authed_safe),
            "authed_safe_with_token": len([p for p in authed_safe if p.used_token]),
            "authed_write_probes": len(authed_write),
            "authed_write_with_token": len([p for p in authed_write if p.used_token]),
            "write_routes_total": len(write_routes),
            "write_routes_probeable": len(write_routes_probeable),
            "write_routes_authed": len(write_routes_authed),
            "write_routes_excluded": len(write_routes)
            - len([c for c in write_routes if _write_probe_is_safe(c.method, c.path)]),
            "write_auth_coverage": write_auth_coverage,
            "write_probe_enabled": write_probe_enabled,
            # 分层结果（探测级口径，见 by_tier 计算处注释）
            "by_tier": by_tier,
            # 跨账号越权矩阵：cross_account_blocked / cross_account_probes
            "cross_account_probes": len(cross_probes),
            "cross_account_blocked": len(cross_blocked),
            "cross_account_failed": len(
                [p for p in cross_probes if p.verdict == VERDICT_FAIL]
            ),
            "user_token_obtained": bool(cfg.get("_token")),
            "admin_token_obtained": bool(cfg.get("_admin_token")),
        },
        "modules": modules,
        "failures": failures,
        "warnings": warns,
        "skipped_reasons": skipped,
        "slowest": slowest,
        "cases": [
            {
                "method": c.method,
                "path": c.path,
                "registered_by": c.registered_by,
                "verdict": c.verdict,
                "duration_ms": round(c.max_duration_ms, 1),
                "probes": [
                    {
                        "label": p.spec.label,
                        "verdict": p.verdict,
                        "http_status": p.http_status,
                        "duration_ms": round(p.duration_ms, 1),
                        "content_type": p.content_type,
                        "checks": p.checks,
                        "issues": p.issues,
                        "error": p.error,
                    }
                    for p in c.probes
                ],
            }
            for c in cases
        ],
    }


def _render_auth_coverage(s: dict) -> str:
    """把认证覆盖率渲染成人类可读字符串（报告里的一等指标）。

    2026-12-14 起拆成两段：安全方法 + 写方法。合并成单一百分比会把
    「写路由只有匿名探测」掩盖成「100% 全覆盖」。
    """
    safe_total = s.get("authed_safe_probes", 0)
    safe_token = s.get("authed_safe_with_token", 0)
    if not safe_total:
        safe = "N/A（本次无安全方法认证探测）"
    else:
        safe_cov = round(safe_token / safe_total * 100, 1)
        mark = "✅" if safe_cov >= 100.0 else ("⚠️" if safe_cov > 0 else "❌")
        safe = f"{mark} {safe_cov}%（{safe_token}/{safe_total}）"
    return f"安全方法 {safe}｜{_render_write_auth_coverage(s)}"


def _render_write_auth_coverage(s: dict) -> str:
    """写路由（POST/PUT/PATCH/DELETE）的认证验证覆盖率。"""
    cov = s.get("write_auth_coverage")
    if cov is None:
        if not s.get("write_probe_enabled", True):
            return "写方法 N/A（本次未运行 L3 写探测分层）"
        return "写方法 N/A（无可安全探测的写路由）"
    mark = "✅" if cov >= 100.0 else ("⚠️" if cov > 0 else "❌")
    return (
        f"{mark} 写方法 {cov}%"
        f"（{s.get('write_routes_authed', 0)}/{s.get('write_routes_probeable', 0)} 条"
        f"可安全探测的写路由带 token；另 {s.get('write_routes_excluded', 0)} 条因副作用排除）"
    )


def _render_cross_account(s: dict) -> str:
    """跨账号越权矩阵的拦截率（PASS = 越权被 403 M_FORBIDDEN 拒绝）。"""
    total = s.get("cross_account_probes", 0)
    if not total:
        return "N/A（未启用跨账号越权矩阵）"
    blocked = s.get("cross_account_blocked", 0)
    cov = round(blocked / total * 100, 1)
    mark = "✅" if cov >= 100.0 else ("⚠️" if cov > 0 else "❌")
    return f"{mark} {cov}%（{blocked}/{total} 次越权被 403 拒绝）"


# ---------------------------------------------------------------------------
# 运行历史与趋势
# ---------------------------------------------------------------------------
# 单次报告只能回答「现在是否正常」，回答不了「是不是比上次更差」：
# 健康度从 100 掉到 92 时，是本次改动引入的回归，还是上次就已存在？
# 这里把每次运行的摘要追加到 report_dir/history/history.jsonl，
# 下一次运行读最后一条做 diff（新增失败 / 已修复 / 新增警告 / 模块变化）。
HISTORY_DIRNAME = "history"
HISTORY_FILENAME = "history.jsonl"
MAX_TREND_ITEMS = 20


def history_path(report_dir: Path) -> Path:
    return report_dir / HISTORY_DIRNAME / HISTORY_FILENAME


def load_history(report_dir: Path) -> dict | None:
    """读取上一次运行的摘要记录；无历史 / 全部行损坏时返回 None。"""
    path = history_path(report_dir)
    if not path.exists():
        return None
    last: dict | None = None
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError:
        return None
    for line in lines:
        line = line.strip()
        if not line:
            continue
        try:
            rec = json.loads(line)
        except json.JSONDecodeError:
            continue  # 历史文件是外部可变输入：坏行跳过，不阻断本次报告
        if isinstance(rec, dict):
            last = rec
    return last


def write_history(report_dir: Path, report: dict) -> None:
    """把本次运行摘要追加到 history.jsonl（供下一次运行做趋势对比）。"""
    s = report["summary"]
    m = report["meta"]
    rec = {
        "generated_at": m.get("generated_at"),
        "env": m.get("env"),
        "base_url": m.get("base_url"),
        "tiers": m.get("tiers"),
        "run_nonce": m.get("run_nonce"),
        "health_score": s.get("health_score"),
        "pass_rate": s.get("pass_rate"),
        "total": s.get("total"),
        "passed": s.get("passed"),
        "warned": s.get("warned"),
        "failed": s.get("failed"),
        "skipped": s.get("skipped"),
        # 失败/警告键集用于算「新增」与「已修复」；同一路由可能有多条失败探测，
        # 因此把 probe 一并写进键里，避免互相覆盖。
        "failed_keys": [
            f"{f['method']} {f['path']} ({f['probe']})" for f in report["failures"]
        ],
        "warned_keys": [f"{w['method']} {w['path']}" for w in report["warnings"]],
        "modules": {
            mod["module"]: {
                VERDICT_PASS: mod[VERDICT_PASS],
                VERDICT_WARN: mod[VERDICT_WARN],
                VERDICT_FAIL: mod[VERDICT_FAIL],
                VERDICT_SKIP: mod[VERDICT_SKIP],
            }
            for mod in report["modules"]
        },
    }
    path = history_path(report_dir)
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "a", encoding="utf-8") as f:
        f.write(json.dumps(rec, ensure_ascii=False) + "\n")


def attach_trend(report: dict, prev: dict | None) -> dict:
    """对比上一次运行，写入 report["trend"]（无历史时仍给出明确原因）。"""
    s = report["summary"]
    m = report["meta"]
    if not prev:
        report["trend"] = {
            "available": False,
            "reason": "无历史运行记录（本次即基线，下次运行起可对比）",
        }
        return report["trend"]

    cur_failed = {
        f"{f['method']} {f['path']} ({f['probe']})" for f in report["failures"]
    }
    prev_failed = set(prev.get("failed_keys") or [])
    cur_warned = {f"{w['method']} {w['path']}" for w in report["warnings"]}
    prev_warned = set(prev.get("warned_keys") or [])

    cur_mods = {mod["module"]: mod for mod in report["modules"]}
    module_deltas: list[dict] = []
    for name, old in (prev.get("modules") or {}).items():
        new = cur_mods.get(name)
        if not new:
            continue
        old_total = sum(
            old.get(k, 0)
            for k in (VERDICT_PASS, VERDICT_WARN, VERDICT_FAIL, VERDICT_SKIP)
        )
        new_total = (
            new[VERDICT_PASS]
            + new[VERDICT_WARN]
            + new[VERDICT_FAIL]
            + new[VERDICT_SKIP]
        )
        if not old_total or not new_total:
            continue
        delta_failed = new[VERDICT_FAIL] - int(old.get(VERDICT_FAIL, 0))
        delta_rate = round(
            new[VERDICT_PASS] / new_total * 100
            - int(old.get(VERDICT_PASS, 0)) / old_total * 100,
            1,
        )
        if delta_failed or abs(delta_rate) >= 0.1:
            module_deltas.append(
                {
                    "module": name,
                    "delta_pass_rate": delta_rate,
                    "delta_failed": delta_failed,
                    "failed": new[VERDICT_FAIL],
                }
            )
    module_deltas.sort(key=lambda x: (x["delta_failed"], x["delta_pass_rate"]))

    prev_score = float(prev.get("health_score") or 0.0)
    prev_rate = float(prev.get("pass_rate") or 0.0)
    prev_tiers = prev.get("tiers")
    report["trend"] = {
        "available": True,
        "previous_at": prev.get("generated_at"),
        "previous_env": prev.get("env"),
        "previous_tiers": prev_tiers,
        "prev_score": prev.get("health_score"),
        "score_delta": round(s["health_score"] - prev_score, 1),
        "prev_pass_rate": prev.get("pass_rate"),
        "pass_rate_delta": round(s["pass_rate"] - prev_rate, 1),
        "prev_failed": prev.get("failed"),
        "failed_delta": s["failed"] - int(prev.get("failed") or 0),
        "new_failures": sorted(cur_failed - prev_failed),
        "fixed": sorted(prev_failed - cur_failed),
        "new_warnings": sorted(cur_warned - prev_warned),
        "resolved_warnings": sorted(prev_warned - cur_warned),
        "module_deltas": module_deltas,
        # 分层/环境/目标不一致时，分数差可能只是口径差，报告里必须提示
        "comparable": (
            (prev_tiers or []) == (m.get("tiers") or [])
            and prev.get("env") == m.get("env")
            and prev.get("base_url") == m.get("base_url")
        ),
    }
    return report["trend"]


def _render_trend_line(report: dict) -> str:
    """一行趋势摘要（CLI 输出用）。"""
    tr = report.get("trend") or {}
    if not tr.get("available"):
        return tr.get("reason") or "无历史运行记录"
    parts = [
        f"健康度 {tr.get('prev_score')} → {report['summary']['health_score']}"
        f"（{tr.get('score_delta'):+}）",
        f"失败 {tr.get('prev_failed')} → {report['summary']['failed']}"
        f"（{tr.get('failed_delta'):+}）",
        f"新增失败 {len(tr.get('new_failures') or [])}",
        f"已修复 {len(tr.get('fixed') or [])}",
        f"新增警告 {len(tr.get('new_warnings') or [])}",
    ]
    if not tr.get("comparable", True):
        parts.append("⚠️ 分层/环境与上次不同，分数不可直接比较")
    return "；".join(parts)


def _render_tier_markdown(report: dict) -> list[str]:
    """分层结果表（Markdown 片段）。"""
    by_tier = report["summary"].get("by_tier") or {}
    if not by_tier:
        return []
    lines = [
        "## 分层结果",
        "",
        "| 分层 | 说明 | 探测数 | 通过 | 警告 | 失败 | 跳过 |",
        "| --- | --- | --- | --- | --- | --- | --- |",
    ]
    for tier in report["meta"].get("tiers") or TIER_ALL:
        row = by_tier.get(tier) or {}
        lines.append(
            f"| {tier} | {TIER_LABELS.get(tier, '-')} | {row.get('total', 0)} "
            f"| {row.get(VERDICT_PASS, 0)} | {row.get(VERDICT_WARN, 0)} "
            f"| {row.get(VERDICT_FAIL, 0)} | {row.get(VERDICT_SKIP, 0)} |"
        )
    enabled = ", ".join(report["meta"].get("tiers") or [])
    lines += ["", f"> 本次启用分层：{enabled}（未启用的层不产生请求）", ""]
    return lines


def _render_trend_markdown(report: dict) -> list[str]:
    """趋势小节（Markdown 片段）。"""
    tr = report.get("trend") or {}
    s = report["summary"]
    lines = ["## 趋势（对比上次运行）", ""]
    if not tr.get("available"):
        lines += [f"- {tr.get('reason') or '无历史运行记录'}", ""]
        return lines
    lines += [
        f"- **上次运行**: {tr.get('previous_at')}（环境 `{tr.get('previous_env')}`，"
        f"分层 {', '.join(tr.get('previous_tiers') or []) or '-'}）",
        f"- **健康度**: {tr.get('prev_score')} → {s['health_score']}"
        f"（{tr.get('score_delta'):+}）",
        f"- **通过率**: {tr.get('prev_pass_rate')}% → {s['pass_rate']}%"
        f"（{tr.get('pass_rate_delta'):+}）",
        f"- **失败数**: {tr.get('prev_failed')} → {s['failed']}（{tr.get('failed_delta'):+}）",
        f"- **新增失败** {len(tr.get('new_failures') or [])} 项｜"
        f"**已修复** {len(tr.get('fixed') or [])} 项｜"
        f"**新增警告** {len(tr.get('new_warnings') or [])} 项",
        "",
    ]
    if not tr.get("comparable", True):
        lines += [
            "> ⚠️ 上次运行的分层/环境/目标与本次不同，分数与通过率差可能只是口径差，"
            "请以「新增失败/已修复」列表为准。",
            "",
        ]
    if tr.get("new_failures"):
        lines += ["### 新增失败", ""]
        for key in (tr["new_failures"])[:MAX_TREND_ITEMS]:
            lines.append(f"- ❌ `{key}`")
        if len(tr["new_failures"]) > MAX_TREND_ITEMS:
            lines.append(f"- …… 另有 {len(tr['new_failures']) - MAX_TREND_ITEMS} 项")
        lines += [""]
    if tr.get("fixed"):
        lines += ["### 已修复", ""]
        for key in (tr["fixed"])[:MAX_TREND_ITEMS]:
            lines.append(f"- ✅ `{key}`")
        if len(tr["fixed"]) > MAX_TREND_ITEMS:
            lines.append(f"- …… 另有 {len(tr['fixed']) - MAX_TREND_ITEMS} 项")
        lines += [""]
    if tr.get("new_warnings"):
        lines += ["### 新增警告", ""]
        for key in (tr["new_warnings"])[:MAX_TREND_ITEMS]:
            lines.append(f"- ⚠️ `{key}`")
        if len(tr["new_warnings"]) > MAX_TREND_ITEMS:
            lines.append(f"- …… 另有 {len(tr['new_warnings']) - MAX_TREND_ITEMS} 项")
        lines += [""]
    if tr.get("module_deltas"):
        lines += [
            "### 模块变化",
            "",
            "| 模块 | 通过率变化 | 失败数变化 | 当前失败数 |",
            "| --- | --- | --- | --- |",
        ]
        for d in tr["module_deltas"]:
            lines.append(
                f"| {d['module']} | {d['delta_pass_rate']:+.1f}% "
                f"| {d['delta_failed']:+d} | {d['failed']} |"
            )
        lines += [""]
    return lines


def render_markdown(report: dict) -> str:
    s = report["summary"]
    m = report["meta"]
    lines = [
        "# Synapse-Rust API 全量测试报告",
        "",
        f"- **环境**: `{m['env']}`  |  **目标**: `{m['base_url']}`",
        f"- **生成时间**: {m['generated_at']}  |  **总耗时**: {m['duration_total_s']}s",
        f"- **路由清单**: {m.get('ledger', {}).get('name', '-')}（{m.get('ledger', {}).get('entry_count', '-')} 条）",
        f"- **并发**: {m['concurrency']}  |  **超时**: {m['timeout_s']}s  |  **写探测**: {'开启' if m['allow_write'] else '关闭（仅匿名 401 探测）'}",
        f"- **分层**: {', '.join(m.get('tiers') or [])}  |  **run_nonce**: "
        f"`{m.get('run_nonce') or '-'}`（隔离参数：{', '.join(m.get('isolation_params') or []) or '无'}）",
        f"- **认证覆盖率**: {_render_auth_coverage(s)}",
        "",
        "## 总体统计",
        "",
        "| 指标 | 值 |",
        "| --- | --- |",
        f"| 接口总数 | {s['total']} |",
        f"| ✅ 通过 | {s['passed']} |",
        f"| ⚠️ 警告 | {s['warned']} |",
        f"| ❌ 失败 | {s['failed']} |",
        f"| ⏭️ 跳过 | {s['skipped']} |",
        f"| 通过率 | {s['pass_rate']}%（分母含 SKIP） |",
        f"| **健康度评分** | **{s['health_score']} / 100（{s['grade']}）** |",
        f"| 请求总数 | {s['probe_requests']} 次 |",
        f"| 平均响应 | {s['duration']['avg_ms']}ms  |  最大 {s['duration']['max_ms']}ms |",
        f"| **认证覆盖率（安全方法）** | {_render_auth_coverage(s)} |",
        f"| **认证覆盖率（写方法）** | {_render_write_auth_coverage(s)} |",
        f"| **跨账号越权拦截** | {_render_cross_account(s)} |",
        "",
    ]
    # 分层结果：让读者先看到「这次只跑了哪几层」，再读评分
    lines += _render_tier_markdown(report)
    # P0-5：SKIP 不再是"不计入分母"的中性结果，而是显式的"未验证"信号。
    if s["skipped"]:
        lines += [
            (
                "> ⚠️ **本次有路由被跳过（SKIP）**："
                f"{s['skipped']} / {s['total']} 条未执行（见报告末尾 SKIP 列表）。"
                "SKIP 按 0 分计入通过率与健康度分母，因此「跳过」会拉低评分而不是掩盖评分。"
            ),
            "",
        ]
    # 认证覆盖率不是满分时的显式警告：此时"通过率/健康度"只反映匿名探测，
    # 不能据此判断接口功能正确性。把这句话直接写进报告，避免读者误读评分。
    if s.get("auth_coverage") is not None and s["auth_coverage"] < 100.0:
        lines += [
            (
                "> ⚠️ **本次认证覆盖率不足 100%**："
                f"应带 token 的探测共 {s['authed_probes']} 个，实际带上 token 的只有 "
                f"{s['authed_probes_with_token']} 个（user token={'有' if s['user_token_obtained'] else '无'}，"
                f"admin token={'有' if s['admin_token_obtained'] else '无'}）。"
            ),
            "> 未带 token 的探测退化为**匿名 401 探测** —— 它只能证明「匿名访问被正确拒绝」，",
            "> **不能**证明接口功能正确。上方的通过率与健康度分数只覆盖匿名部分，请勿据此判定可用性。",
            "",
        ]
    # 写路由认证验证缺口：可安全探测的写路由里仍有未被带 token 探测的。
    # 这行必须显式出现，否则"安全方法 100%"会被误读成"全部路由都验证过鉴权"。
    if s.get("write_auth_coverage") is not None and s["write_auth_coverage"] < 100.0:
        lines += [
            (
                "> ⚠️ **写路由认证验证缺口**："
                f"{s['write_routes_total']} 条写路由（POST/PUT/PATCH/DELETE）中，"
                f"{s['write_routes_probeable']} 条可安全探测、其中 {s['write_routes_authed']} 条"
                f"被带 token 探测过；另 {s['write_routes_excluded']} 条因副作用/签名鉴权被"
                "排除（见 `run_api_tests.py` 的 `AUTH_WRITE_UNSAFE_*`）。"
                "未探测部分的「通过」只等于「匿名访问被拒绝」。"
            ),
            "",
        ]
    # 越权矩阵出现 2xx（越权成功）或 token 无效时必须显式告警：
    # 这类问题在"匿名 401 = PASS"的口径下永远不会暴露。
    if s.get("cross_account_failed"):
        lines += [
            (
                "> ❌ **跨账号越权矩阵出现失败**："
                f"{s['cross_account_failed']} 个越权探测返回了 2xx 或 token 无效，"
                "意味着 user_b 的 token 能访问 user_a 的私有资源（横向越权）。"
            ),
            "",
        ]
    # 趋势小节：与上一次运行对比（新增失败 / 已修复 / 模块变化）
    lines += _render_trend_markdown(report)
    if s["failed"]:
        lines += [
            "## 失败接口详情",
            "",
            "| 方法 | 路径 | 模块 | 探测 | 状态码 | 差异说明 |",
            "| --- | --- | --- | --- | --- | --- |",
        ]
        for f in report["failures"]:
            diff = "; ".join(f["expected"]["diff"])[:200]
            lines.append(
                f"| {f['method']} | `{f['path']}` | {f['registered_by']} | {f['probe']} "
                f"| {f['actual']['http_status'] or f['actual']['error']} | {diff} |"
            )
        lines += [""]
    if s["warned"]:
        lines += [
            "## 警告接口",
            "",
            "| 方法 | 路径 | 模块 | 状态码 | 原因 |",
            "| --- | --- | --- | --- | --- |",
        ]
        for w in report["warnings"]:
            lines.append(
                f"| {w['method']} | `{w['path']}` | {w['registered_by']} | {w['http_status']} | {'; '.join(w['issues'])[:150]} |"
            )
        lines += [""]
    lines += [
        "## 按模块统计",
        "",
        "| 模块 | 总数 | 通过 | 警告 | 失败 | 跳过 |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for mod in report["modules"]:
        lines.append(
            f"| {mod['module']} | {mod[VERDICT_PASS] + mod[VERDICT_WARN] + mod[VERDICT_FAIL] + mod[VERDICT_SKIP]} "
            f"| {mod[VERDICT_PASS]} | {mod[VERDICT_WARN]} | {mod[VERDICT_FAIL]} | {mod[VERDICT_SKIP]} |"
        )
    if report["slowest"]:
        lines += [
            "",
            "## 最慢接口 TOP 10",
            "",
            "| 方法 | 路径 | 耗时(ms) |",
            "| --- | --- | --- |",
        ]
        for sl in report["slowest"]:
            lines.append(f"| {sl['method']} | `{sl['path']}` | {sl['duration_ms']} |")
    lines += ["", "---", "由 `scripts/api_test/run_api_tests.py` 生成"]
    return "\n".join(lines) + "\n"


def render_html(report: dict) -> str:
    s = report["summary"]
    m = report["meta"]
    score = s["health_score"]
    grade = s["grade"]
    # 环形评分图：conic-gradient
    ring = f"conic-gradient(#22c55e 0% {score}%, #e5e7eb {score}% 100%)"
    # 认证覆盖率不足时的显著横幅：防止读者把"匿名 401 全绿"误读为"接口功能正常"。
    _cov = s.get("auth_coverage")
    auth_banner = ""
    if _cov is not None and _cov < 100.0:
        auth_banner = (
            '<div class="card" style="border-color:#f59e0b;background:#fffbeb;margin-bottom:16px">'
            f"<b>⚠️ 认证覆盖率 {_cov}%</b> —— 应带 token 的探测 {s.get('authed_probes', 0)} 个，"
            f"实际带上 token 的仅 {s.get('authed_probes_with_token', 0)} 个"
            f"（user token={'有' if s.get('user_token_obtained') else '无'}，"
            f"admin token={'有' if s.get('admin_token_obtained') else '无'}）。"
            "<br>未带 token 的探测已退化为<b>匿名 401 探测</b>：它只能证明「匿名访问被正确拒绝」，"
            "<b>不能</b>证明接口功能正确。下方的通过率与健康度分数仅覆盖匿名部分，请勿据此判定可用性。"
            "</div>"
        )
    # 写路由认证验证缺口：安全方法 100% ≠ 全部路由都验证过鉴权。
    _wcov = s.get("write_auth_coverage")
    if _wcov is not None and _wcov < 100.0:
        auth_banner += (
            '<div class="card" style="border-color:#f59e0b;background:#fffbeb;margin-bottom:16px">'
            f"<b>⚠️ 写路由认证验证缺口 {_wcov}%</b> —— "
            f"{s.get('write_routes_total', 0)} 条写路由中 {s.get('write_routes_probeable', 0)} 条可安全探测、"
            f"其中 {s.get('write_routes_authed', 0)} 条被带 token 探测过；"
            f"另 {s.get('write_routes_excluded', 0)} 条因副作用/签名鉴权被排除。"
            "未验证的写路由「通过」只等于「匿名访问被拒绝」。"
            "</div>"
        )
    # 越权矩阵失败（2xx = 横向越权成功）：必须显著暴露
    if s.get("cross_account_failed"):
        auth_banner += (
            '<div class="card" style="border-color:#ef4444;background:#fef2f2;margin-bottom:16px">'
            f"<b>❌ 跨账号越权矩阵失败 {s.get('cross_account_failed')} 项</b> —— "
            "user_b 的 token 能访问 user_a 的私有资源（横向越权），详见失败接口表。"
            "</div>"
        )
    # 趋势横幅：与上一次运行对比，让「变差」在报告首页可见
    trend_banner = ""
    _tr = report.get("trend") or {}
    if _tr.get("available"):
        _delta = _tr.get("score_delta") or 0.0
        _new_fails = len(_tr.get("new_failures") or [])
        if _delta < 0 or _new_fails:
            _bd, _bg = "#ef4444", "#fef2f2"
        elif _delta > 0:
            _bd, _bg = "#16a34a", "#f0fdf4"
        else:
            _bd, _bg = "#e5e7eb", "#f9fafb"
        trend_banner = (
            f'<div class="card" style="border-color:{_bd};background:{_bg};margin-bottom:16px">'
            f"<b>趋势（对比 {escape_html(str(_tr.get('previous_at')))}）</b> —— "
            f"健康度 {_tr.get('prev_score')} → {s['health_score']}（{_delta:+}）｜"
            f"失败 {_tr.get('prev_failed')} → {s['failed']}（{_tr.get('failed_delta'):+}）｜"
            f"新增失败 {_new_fails} 项｜已修复 {len(_tr.get('fixed') or [])} 项｜"
            f"新增警告 {len(_tr.get('new_warnings') or [])} 项"
            + (
                "<br>⚠️ 上次运行的分层/环境与本次不同，分数差可能只是口径差。"
                if not _tr.get("comparable", True)
                else ""
            )
            + "</div>"
        )
    else:
        trend_banner = (
            '<div class="card" style="margin-bottom:16px">'
            f"<b>趋势</b> —— {escape_html(str(_tr.get('reason') or '无历史运行记录'))}"
            "</div>"
        )
    fail_rows = ""
    for f in report["failures"]:
        diff = escape_html("; ".join(f["expected"]["diff"]))
        body = escape_html(f["actual"]["body"])[:300]
        fail_rows += f"""
        <tr>
          <td><span class="badge">{f["method"]}</span></td>
          <td><code>{escape_html(f["path"])}</code><div class="sub">{escape_html(f["registered_by"])}</div></td>
          <td>{f["probe"]}</td>
          <td class="st">{f["actual"]["http_status"] or "CONN"}</td>
          <td class="diff">{diff}<div class="sub">{body}</div></td>
        </tr>"""
    warn_rows = ""
    for w in report["warnings"][:20]:
        warn_rows += f"""
        <tr>
          <td><span class="badge">{w["method"]}</span></td>
          <td><code>{escape_html(w["path"])}</code><div class="sub">{escape_html(w["registered_by"])}</div></td>
          <td class="st">{w["http_status"]}</td>
          <td>{escape_html("; ".join(w["issues"]))}</td>
        </tr>"""
    mod_rows = ""
    for mod in report["modules"]:
        total = (
            mod[VERDICT_PASS]
            + mod[VERDICT_WARN]
            + mod[VERDICT_FAIL]
            + mod[VERDICT_SKIP]
        )
        rate = mod[VERDICT_PASS] / total * 100 if total else 0
        mod_rows += f"""
        <tr>
          <td>{escape_html(mod["module"])}</td>
          <td>{total}</td>
          <td class="ok">{mod[VERDICT_PASS]}</td>
          <td class="warn">{mod[VERDICT_WARN]}</td>
          <td class="bad">{mod[VERDICT_FAIL]}</td>
          <td><div class="bar"><div style="width:{rate:.0f}%"></div></div><span class="pct">{rate:.0f}%</span></td>
        </tr>"""
    slow_rows = ""
    for sl in report["slowest"]:
        slow_rows += f'<tr><td><span class="badge">{sl["method"]}</span></td><td><code>{escape_html(sl["path"])}</code></td><td>{sl["duration_ms"]}ms</td></tr>'

    return f"""<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Synapse-Rust API 测试报告</title>
<style>
  :root {{ --bg:#f6f7f9; --card:#fff; --line:#e5e7eb; --text:#111827; --muted:#6b7280;
          --ok:#16a34a; --warn:#d97706; --bad:#dc2626; --accent:#2563eb; }}
  * {{ box-sizing:border-box; margin:0; padding:0; }}
  body {{ background:var(--bg); color:var(--text); font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",
         "PingFang SC","Hiragino Sans GB","Microsoft YaHei",sans-serif; padding:32px 16px; }}
  .wrap {{ max-width:1100px; margin:0 auto; }}
  h1 {{ font-size:22px; margin-bottom:4px; }}
  .meta {{ color:var(--muted); font-size:13px; margin-bottom:24px; }}
  .grid {{ display:grid; grid-template-columns:280px 1fr; gap:24px; margin-bottom:24px; }}
  @media (max-width:800px) {{ .grid {{ grid-template-columns:1fr; }} }}
  .card {{ background:var(--card); border:1px solid var(--line); border-radius:12px; padding:20px; }}
  .ring {{ width:150px; height:150px; border-radius:50%; background:var(--ring,{ring});
           display:flex; align-items:center; justify-content:center; margin:0 auto 12px; }}
  .ring-inner {{ width:110px; height:110px; border-radius:50%; background:#fff;
                 display:flex; flex-direction:column; align-items:center; justify-content:center; }}
  .score {{ font-size:34px; font-weight:800; }}
  .grade {{ font-size:14px; color:var(--muted); }}
  .stats {{ display:grid; grid-template-columns:repeat(4,1fr); gap:12px; }}
  .stat {{ text-align:center; padding:14px 6px; background:var(--card); border:1px solid var(--line); border-radius:12px; }}
  .stat .num {{ font-size:28px; font-weight:700; }}
  .stat .lbl {{ font-size:12px; color:var(--muted); margin-top:2px; }}
  .ok {{ color:var(--ok); }} .warn {{ color:var(--warn); }} .bad {{ color:var(--bad); }}
  table {{ width:100%; border-collapse:collapse; font-size:13px; }}
  th {{ text-align:left; color:var(--muted); font-weight:600; padding:8px 10px; border-bottom:2px solid var(--line); }}
  td {{ padding:8px 10px; border-bottom:1px solid var(--line); vertical-align:top; }}
  tr:hover td {{ background:#f9fafb; }}
  code {{ background:#f3f4f6; padding:1px 6px; border-radius:4px; font-size:12px; word-break:break-all; }}
  .badge {{ display:inline-block; min-width:52px; text-align:center; background:#eef2ff; color:#4338ca;
            border-radius:6px; padding:1px 6px; font-size:11px; font-weight:600; }}
  .sub {{ color:var(--muted); font-size:11px; margin-top:2px; word-break:break-all; }}
  .diff {{ color:var(--bad); }}
  .bar {{ display:inline-block; width:70px; height:8px; background:#e5e7eb; border-radius:4px; vertical-align:middle; }}
  .bar > div {{ height:100%; background:var(--ok); border-radius:4px; }}
  .pct {{ font-size:11px; color:var(--muted); margin-left:6px; }}
  h2 {{ font-size:16px; margin:24px 0 10px; }}
  .card + h2 {{ margin-top:32px; }}
  footer {{ margin-top:28px; color:var(--muted); font-size:12px; text-align:center; }}
</style>
</head>
<body><div class="wrap">
  <h1>Synapse-Rust API 全量测试报告</h1>
  <div class="meta">
    环境 <b>{m["env"]}</b> · 目标 <b>{m["base_url"]}</b> · 生成 {m["generated_at"]} ·
    总耗时 {m["duration_total_s"]}s · 并发 {m["concurrency"]} ·
    写探测 {"开启" if m["allow_write"] else "关闭"} · TLS 校验 {"开启" if m["verify_tls"] else "关闭"}
    · 分层 {", ".join(m.get("tiers") or [])} · run_nonce <code>{escape_html(str(m.get("run_nonce") or "-"))}</code>
    · <b>认证覆盖率 {_render_auth_coverage(s)}</b>
    · <b>越权拦截 {_render_cross_account(s)}</b>
  </div>
  {auth_banner}
  {trend_banner}
  <div class="grid">
    <div class="card" style="text-align:center">
      <div class="ring"><div class="ring-inner"><div class="score">{score}</div><div class="grade">{grade}</div></div></div>
      <div style="font-size:12px;color:var(--muted)">接口健康度评分（满分 100）</div>
    </div>
    <div class="stats">
      <div class="stat"><div class="num">{s["total"]}</div><div class="lbl">接口总数</div></div>
      <div class="stat"><div class="num ok">{s["passed"]}</div><div class="lbl">✅ 通过（{(s["passed"] / s["total"] * 100 if s["total"] else 0):.1f}%）</div></div>
      <div class="stat"><div class="num warn">{s["warned"]}</div><div class="lbl">⚠️ 警告</div></div>
      <div class="stat"><div class="num bad">{s["failed"]}</div><div class="lbl">❌ 失败</div></div>
    </div>
  </div>
  <div class="stats" style="grid-template-columns:repeat(4,1fr)">
    <div class="stat"><div class="num">{s["probe_requests"]}</div><div class="lbl">实际请求数</div></div>
    <div class="stat"><div class="num">{s["duration"]["avg_ms"]}ms</div><div class="lbl">平均响应时间</div></div>
    <div class="stat"><div class="num">{s["duration"]["max_ms"]}ms</div><div class="lbl">最大响应时间</div></div>
    <div class="stat"><div class="num">{s["skipped"]}</div><div class="lbl">跳过（无法构造 URL）</div></div>
  </div>

  <h2>❌ 失败接口（{s["failed"]}）</h2>
  <div class="card"><table>
    <tr><th>方法</th><th>路径 / 模块</th><th>探测</th><th>实际状态</th><th>差异说明 / 实际响应</th></tr>
    {fail_rows or '<tr><td colspan="5" style="color:var(--ok)">🎉 无失败接口</td></tr>'}
  </table></div>

  <h2>⚠️ 警告接口（{s["warned"]}，最多显示 20 条）</h2>
  <div class="card"><table>
    <tr><th>方法</th><th>路径 / 模块</th><th>状态</th><th>原因</th></tr>
    {warn_rows or '<tr><td colspan="4">无</td></tr>'}
  </table></div>

  <h2>按模块（registered_by）统计</h2>
  <div class="card"><table>
    <tr><th>模块</th><th>总数</th><th>通过</th><th>警告</th><th>失败</th><th>通过率</th></tr>
    {mod_rows}
  </table></div>

  <h2>最慢接口 TOP 10</h2>
  <div class="card"><table>
    <tr><th>方法</th><th>路径</th><th>耗时</th></tr>
    {slow_rows}
  </table></div>

  <footer>由 scripts/api_test/run_api_tests.py 生成 · RouteLedger 路由清单驱动</footer>
</div></body></html>
"""


def escape_html(s: str) -> str:
    if not s:
        return ""
    return (
        s.replace("&", "&amp;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
        .replace('"', "&quot;")
    )


# ---------------------------------------------------------------------------
# 判定口径自检（离线，不依赖网络与服务器）
# ---------------------------------------------------------------------------
def _run_self_test() -> int:
    """断言"让缺陷暴露"的元规则本身没有退化，并证明 SKIP 规则真实生效。

    P0-1/2/3/5 改的都是判定口径：它们一旦退化，报告会重新变成"恒绿的假门禁"，
    而任何接口用例都无法发现——因为接口没有坏，是尺子坏了。因此这里用最小
    fixture 直接测尺子，`--self-test` 可离线运行（CI 不需要起服务）。
    """
    import tempfile

    global DEFAULT_EXPECTATIONS

    results: list[tuple[str, bool, str]] = []

    def check(name: str, ok: bool, detail: str = "") -> None:
        results.append((name, bool(ok), detail))

    def probe(
        label: str,
        method: str,
        status: int,
        body: dict | None = None,
        is_write: bool | None = None,
    ):
        spec = ProbeSpec(
            label=label,
            method=method,
            url="/_matrix/client/v3/self-test",
            is_write=(method in WRITE_METHODS) if is_write is None else is_write,
        )
        return ProbeResult(spec=spec, http_status=status, parsed_json=body or {})

    # P0-1：匿名写方法返回 2xx 必须判 FAIL（而不是"学习成公开端点"）
    check(
        "P0-1 匿名 POST 2xx → FAIL",
        classify_verdict(probe("anonymous", "POST", 200), {}, {}) == VERDICT_FAIL,
    )
    # 匿名写方法被 401/403 拒绝才是正确结果
    check(
        "P0-1 匿名 POST 401 → PASS",
        classify_verdict(probe("anonymous", "POST", 401), {}, {}) == VERDICT_PASS,
    )

    # P0-2：405 一律 FAIL（说明方法没注册）；裸 404 只 WARN（占位资源可缺失）
    check(
        "P0-2 405 → FAIL",
        classify_verdict(probe("authed", "DELETE", 405), {}, {}) == VERDICT_FAIL,
    )
    check(
        "P0-2 裸 404 → WARN",
        classify_verdict(probe("authed", "GET", 404), {}, {}) == VERDICT_WARN,
    )

    # P0-3/P1-7：越权探测语义与主探测相反——2xx 才是失败
    check(
        "P0-3 跨账号 2xx → FAIL",
        classify_verdict(probe("cross-account", "GET", 200), {}, {}) == VERDICT_FAIL,
    )
    check(
        "P0-3 跨账号 403 → PASS",
        classify_verdict(
            probe(
                "cross-account",
                "GET",
                403,
                {"errcode": "M_FORBIDDEN", "error": "forbidden"},
            ),
            {},
            {},
        )
        == VERDICT_PASS,
    )

    # P1-9：嵌套 schema 校验必须真的下钻；类型退化（array→string）要报错，
    # 而 JSON 没有 integer，`number` 规则必须接受整数。
    _nested = ProbeResult(
        spec=ProbeSpec(
            label="authed", method="GET", url="/_matrix/client/v3/self-test"
        ),
        http_status=200,
        parsed_json={"outer": {"chunk": "not-an-array", "count": 3}},
    )
    validate_schema(
        _nested,
        {
            "status": 200,
            "type": "object",
            "fields": {
                "outer": {
                    "type": "object",
                    "fields": {"chunk": "array", "count": "number"},
                    "non_empty": ["chunk"],
                }
            },
        },
        "GET",
        "/_matrix/client/v3/self-test",
    )
    check(
        "P1-9 嵌套字段类型退化 → 报错",
        any("chunk" in i and "类型不符" in i for i in _nested.issues),
        "; ".join(_nested.issues),
    )
    check(
        "P1-9 number 规则接受 integer",
        not any("count" in i for i in _nested.issues),
        "; ".join(_nested.issues),
    )
    # 没写 status 的成功体规则：4xx 时跳过结构校验（占位符房间的 messages 场景）
    _err = ProbeResult(
        spec=ProbeSpec(
            label="authed", method="GET", url="/_matrix/client/v3/self-test"
        ),
        http_status=403,
        parsed_json={"errcode": "M_FORBIDDEN", "error": "forbidden"},
    )
    validate_schema(_err, {"fields": {"chunk": "array"}}, "GET", "/x")
    check(
        "P1-9 无 status 规则在 4xx 时跳过结构校验",
        not _err.issues,
        "; ".join(_err.issues),
    )

    # P0-5：SKIP 必须真实生效，且计入分母
    old_expect = DEFAULT_EXPECTATIONS
    tmp = tempfile.NamedTemporaryFile(
        "w", suffix=".yaml", delete=False, encoding="utf-8"
    )
    try:
        tmp.write(
            "version: 1\n"
            "overrides:\n"
            '  "GET /_matrix/client/v3/self-test/skip":\n'
            '    skip: "自检：显式 skip 规则"\n'
        )
        tmp.close()
        DEFAULT_EXPECTATIONS = Path(tmp.name)  # type: ignore[assignment]
        cases, skipped = build_plan(
            [
                {
                    "method": "GET",
                    "path": "/_matrix/client/v3/self-test/skip",
                    "registered_by": "self-test",
                }
            ],
            {"allow_write": False, "tiers": set(TIER_ALL), "path_params": {}},
        )
        check(
            "P0-5 显式 skip 规则生效且保留在 cases 中",
            len(cases) == 1
            and cases[0].verdict == VERDICT_SKIP
            and len(skipped) == 1
            and "显式 skip 规则" in skipped[0],
            f"cases={len(cases)} skipped={skipped}",
        )
        # 占位符无法实例化时也必须以 SKIP 进入统计，而不是凭空消失
        cases2, skipped2 = build_plan(
            [
                {
                    "method": "GET",
                    "path": "/_matrix/client/v3/user/{user_id}/account_data/{type}",
                    "registered_by": "self-test",
                }
            ],
            {
                "allow_write": False,
                "tiers": set(TIER_ALL),
                "path_params": {"user_id": "bad user", "type": "t"},
            },
        )
        check(
            "P0-5 实例化失败 → SKIP 且写明原因",
            len(cases2) == 1
            and cases2[0].verdict == VERDICT_SKIP
            and "路径无法实例化" in (skipped2[0] if skipped2 else ""),
            f"cases={len(cases2)} skipped={skipped2}",
        )
    finally:
        DEFAULT_EXPECTATIONS = old_expect  # type: ignore[assignment]
        Path(tmp.name).unlink(missing_ok=True)

    # P0-5：健康度/通过率分母含 SKIP —— 2 PASS + 1 SKIP ⇒ 66.7%，不是 100%
    pass_case = CaseResult(method="GET", path="/a", registered_by="self-test")
    p = probe("anonymous", "GET", 200)
    p.verdict = VERDICT_PASS
    pass_case.probes.append(p)
    pass_case2 = CaseResult(method="GET", path="/b", registered_by="self-test")
    p2 = probe("anonymous", "GET", 200)
    p2.verdict = VERDICT_PASS
    pass_case2.probes.append(p2)
    skip_case = CaseResult(method="GET", path="/c", registered_by="self-test")
    ps = ProbeSpec(label="skipped", method="GET", url="", tier="-")
    rs = ProbeResult(spec=ps)
    rs.verdict = VERDICT_SKIP
    skip_case.probes.append(rs)
    report = build_report(
        [pass_case, pass_case2, skip_case],
        {"tiers": set(TIER_ALL), "allow_write": False},
        {},
        ["GET /c — 自检"],
        "2026-01-01T00:00:00Z",
        0.1,
    )
    s = report["summary"]
    check(
        "P0-5 SKIP 计入分母（2 PASS + 1 SKIP → 66.7%）",
        s["pass_rate"] == 66.7 and s["health_score"] == 66.7 and s["skipped"] == 1,
        f"pass_rate={s['pass_rate']} health={s['health_score']} skipped={s['skipped']}",
    )

    failed = [n for n, ok, _ in results if not ok]
    for name, ok, detail in results:
        mark = "✅" if ok else "❌"
        print(f"{mark} {name}" + (f"  [{detail}]" if detail and not ok else ""))
    print(f"\n判定口径自检：{len(results) - len(failed)}/{len(results)} 通过")
    return 0 if not failed else 1


# ---------------------------------------------------------------------------
# 主流程
# ---------------------------------------------------------------------------
def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Synapse-Rust 全量 API 路由健康测试",
        formatter_class=argparse.ArgumentDefaultsHelpFormatter,
    )
    p.add_argument("--env", help="环境名 dev|test|prod（覆盖 config.yaml）")
    p.add_argument("--base-url", help="目标基础 URL，如 https://matrix.test")
    p.add_argument("--token", help="访问令牌（跳过自动登录）")
    p.add_argument(
        "--ledger", help="显式指定路由清单 JSON 路径（缺省则用 cargo 现导出）"
    )
    p.add_argument(
        "--verify-tls",
        dest="verify_tls",
        action="store_true",
        default=None,
        help="强制开启 TLS 证书校验",
    )
    p.add_argument(
        "--no-verify-tls",
        dest="verify_tls",
        action="store_false",
        help="关闭 TLS 证书校验（自签名证书环境）",
    )
    p.add_argument("--timeout", type=float, help="单请求超时秒数")
    p.add_argument("--concurrency", type=int, help="并发请求数")
    p.add_argument(
        "--allow-write",
        action="store_true",
        help=(
            "开启写操作认证探测（空 body，预期 4xx）。已默认开启，保留本参数仅为兼容；"
            "要关闭请用 config.yaml 的 allow_write: false 或 API_TEST_ALLOW_WRITE=0。"
            "prod 环境自动忽略"
        ),
    )
    p.add_argument("--only-module", help="只测试 registered_by 匹配该子串的路由")
    p.add_argument(
        "--tier",
        action="append",
        choices=["all", "l0", "l1", "l2", "l3", "l4"],
        help=(
            "只运行指定分层（可重复，如 --tier l0 --tier l1），默认 all。"
            "L0 冒烟 / L1 匿名全量 / L2 认证读 / L3 认证写 / L4 语义（会建房/上传）"
        ),
    )
    p.add_argument(
        "--no-history",
        action="store_true",
        help="不做趋势对比、也不写入运行历史（report_dir/history/history.jsonl）",
    )
    p.add_argument("--report-dir", help="报告输出目录（默认 config.yaml report_dir）")
    p.add_argument("--json-out", help="JSON 报告输出路径")
    p.add_argument("--md-out", help="Markdown 报告输出路径")
    p.add_argument("--html-out", help="HTML 报告输出路径")
    p.add_argument("--quiet", action="store_true", help="减少日志输出")
    p.add_argument(
        "--self-test",
        action="store_true",
        help="只运行判定口径自检（离线，校验 P0-1/2/3/5 元规则与 SKIP 语义），不发请求",
    )
    p.add_argument(
        "--allow-anonymous-only",
        action="store_true",
        help=(
            "显式接受『认证降级』：配置了认证凭据但拿不到 token 时，默认会以非零码失败；"
            "本旗标把该失败降级为警告（仅用于确实只想做匿名探测的场景，如公网压测）"
        ),
    )
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    cli = parse_args(argv if argv is not None else sys.argv[1:])
    if getattr(cli, "self_test", False):
        return _run_self_test()
    cfg = load_config(cli)
    # 运行级数据隔离：每次运行一个短 nonce，给有状态的占位参数打后缀，
    # 避免并发/重跑复用同一批资源名（详见 _apply_run_isolation）。
    cfg["run_nonce"] = f"{datetime.now():%Y%m%d%H%M%S}-{os.urandom(2).hex()}"
    started_at = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    t_start = time.monotonic()

    # ---- 1. 路由清单（显式路径优先；否则现导出；绝不静默使用仓库里的旧清单）----
    try:
        ledger_path = resolve_ledger(cfg)
    except FileNotFoundError as exc:
        print(f"❌ {exc}", file=sys.stderr)
        return 2
    if ledger_path is None:
        ledger_path = export_ledger()
    if ledger_path is None:
        print(
            "❌ 未获得路由清单：现导出失败（需要 cargo），且未显式指定 --ledger。",
            file=sys.stderr,
        )
        return 2
    ledger_data = json.loads(ledger_path.read_text(encoding="utf-8"))
    entries = load_ledger(ledger_path)
    ledger_meta = {
        "name": ledger_path.name,
        "path": str(ledger_path),
        "entry_count": ledger_data.get("entry_count", len(entries)),
        "profile": ledger_data.get("state_profile"),
        "generated_at": ledger_data.get("generated_at"),
        "schema_version": ledger_data.get("schema_version"),
    }

    if cli.only_module:
        entries = [
            e for e in entries if cli.only_module in (e.get("registered_by") or "")
        ]
        print(f"[plan] 过滤模块 {cli.only_module!r}：{len(entries)} 条")

    # ---- 2. 认证准备 ----
    verify = cfg.get("verify_tls", True)  # True | False | CA bundle 路径
    timeout = float(cfg.get("timeout"))
    token = cfg.get("auth_token") or ""
    token_src = "配置"
    if not token:
        token, login_err = auto_login(cfg, cfg["base_url"], verify, timeout)
        if token:
            token_src = "自动登录"
        else:
            print(
                f"⚠️ 未获取到普通用户 token（{login_err}），认证探测将被跳过，仅执行匿名探测"
            )
    cfg["_token"] = token

    admin_token, admin_err = auto_login_admin(cfg, cfg["base_url"], verify, timeout)
    if admin_token:
        print("[auth] admin token 获取成功（用于 /admin 端点认证探测）")
    else:
        print(f"[auth] 未获取到 admin token（{admin_err}），admin 端点仅做匿名探测")
    cfg["_admin_token"] = admin_token

    # admin MFA 共享密钥：用于敏感 admin 读端点自动附带 x-admin-mfa-code
    admin_mfa_secret = _load_admin_mfa_secret(cfg)
    if admin_mfa_secret:
        print(
            "[auth] 已加载 admin MFA 密钥（敏感 admin 读端点将附带 x-admin-mfa-code）"
        )
    elif admin_token:
        print(
            "[auth] 未找到 admin MFA 密钥，敏感 admin 端点将返回 403"
            "（如需覆盖请设置 API_TEST_ADMIN_MFA_SECRET 或 admin.mfa_secret）"
        )

    print(
        f"[auth] token 来源：{token_src}{'；admin：已获取' if admin_token else '；admin：未获取'}"
    )

    # 跨账号越权矩阵：用 user_b 的 token 访问 user_a 的私有资源（期望 403）
    cross_token, cross_user_id, cross_err = _prepare_cross_account(
        cfg, cfg["base_url"], verify, timeout
    )
    cfg["_cross_token"] = cross_token
    cfg["_cross_user_id"] = cross_user_id
    if cross_token and cross_user_id:
        print(
            f"[auth] 越权矩阵就绪：user_b 的 token 访问 user_a（{cross_user_id}）的私有资源"
        )
    else:
        print(f"[auth] 越权矩阵未启用（{cross_err}），跳过 cross-account 探测")

    # ---- 3. 构建计划并执行 ----
    cases, skipped = build_plan(entries, cfg)
    # --tier l4 时路由探测全部被分层裁剪，计划里只剩 L4 语义用例（下面才构建），
    # 此时不能按「清单无有效条目」报错退出。
    if not cases and "L4" not in cfg["tiers"]:
        print("❌ 测试计划为空（路由清单无有效条目）", file=sys.stderr)
        return 2

    expectations = load_yaml(DEFAULT_EXPECTATIONS)
    schemas = expectations.get("schemas") or {}
    overrides = expectations.get("overrides") or {}

    # ---- 公开路由 × 期望覆盖门禁（问题 13）----
    # 静态判据，不发请求：路由台账里每条 kind=public 的路由都必须在
    # expectations.yaml 有可判定的期望。缺一条就不跑 —— 否则「匿名 2xx 自动判
    # PASS」会把鉴权回归读成绿灯。判据只有一份实现，preflight 也调用它。
    import expectation_coverage

    missing_expectations = expectation_coverage.missing_expectations(schemas, overrides)
    if missing_expectations:
        print(
            f"❌ 公开路由缺少期望：{len(missing_expectations)} 条"
            "（台账 × expectations.yaml 覆盖门禁）",
            file=sys.stderr,
        )
        for key in missing_expectations:
            print(f"  - {key}", file=sys.stderr)
        print(
            "  修法：在 schemas 里写成功体形状，或在 overrides 里写 expect_status；"
            '确实不该测的写 skip: "原因"。详见 scripts/api_test/expectation_coverage.py',
            file=sys.stderr,
        )
        return 2

    total_probes = sum(len(c.probes) for c in cases)
    print(
        f"[run] 共 {len(cases)} 条路由、{total_probes} 个请求探测，并发 {cfg.get('concurrency')} ..."
    )

    done = 0
    fail_count = 0

    def work(item: tuple[CaseResult, dict[str, Any]]) -> tuple[str, str]:
        case, ctx = item
        for idx, probe in enumerate(case.probes):
            # 已判定 SKIP 的路由（占位符无法实例化 / 显式 skip 规则）不发请求
            if probe.spec.label == "skipped":
                probe.verdict = VERDICT_SKIP
                continue
            # 匿名探测不带 token；authed / authed-write 探测带 token，
            # admin 路径优先使用 admin token（缺失时回退普通用户 token）
            use_token: str | None = None
            extra_headers: dict[str, str] = {}
            if probe.spec.label == "cross-account":
                # 越权矩阵固定使用 user_b 的 token（main 中登录获取）
                use_token = ctx["cross_token"]
            elif probe.spec.label in ("authed", "authed-write"):
                is_admin_path = "/_synapse/admin" in probe.spec.url or re.search(
                    r"/_matrix/client/(?:r0|v1|v3)/admin", probe.spec.url
                )
                if is_admin_path and ctx["admin_token"]:
                    use_token = ctx["admin_token"]
                    # 敏感 admin 读端点（GET/HEAD）需附带 TOTP，覆盖第二层 MFA；
                    # 写探测不附带，保留 403 鉴权边界断言，避免空 body 触发副作用
                    if (
                        probe.spec.label == "authed"
                        and probe.spec.method in SAFE_METHODS
                        and ctx.get("admin_mfa_secret")
                        and _is_sensitive_admin_endpoint(
                            probe.spec.method, probe.spec.url
                        )
                    ):
                        extra_headers["x-admin-mfa-code"] = _generate_totp(
                            ctx["admin_mfa_secret"]
                        )
                else:
                    use_token = ctx["token"]
            res = execute_probe(probe.spec, cfg, use_token, extra_headers)
            res.used_token = use_token is not None
            # 校验规则准备
            key = f"{probe.spec.method} {case.path}"
            rule = schemas.get(key) or {}
            override = overrides.get(key) or {}
            # 判断端点是否需要认证：force_auth 显式标注，或匿名探测被 401/403 拒绝
            needs_auth = bool(override.get("force_auth"))
            if probe.spec.label == "anonymous" and res.http_status in AUTH_REJECT_CODES:
                needs_auth = True
            is_authed = probe.spec.label != "anonymous"
            # 越权探测的语义与主探测相反（2xx 才是失败），因此**不套用**该路由的
            # schema / expect_* 规则，只走 classify_verdict 的越权分支。
            is_cross = probe.spec.label == "cross-account"
            # schema 精确校验应用条件：
            #   - force_public 端点：匿名探测也校验
            #   - 需认证端点：仅对 authed 探测校验（匿名 401 属预期，不校验结构）
            #   - 公开端点：匿名探测校验
            if (
                rule
                and not is_cross
                and (override.get("force_public") or not needs_auth or is_authed)
            ):
                validate_schema(res, rule, probe.spec.method, case.path)
            if override and not is_cross:
                apply_override_checks(res, override, probe.spec.method, case.path)
            # 判定：显式规则（expect_* / schema status）失败即 FAIL；
            # 否则走自动学习（含 force_auth / force_public 语义）
            has_explicit = (
                bool(
                    (
                        override
                        and (
                            "expect_status" in override
                            or "expect_body_text" in override
                            or "expect_json_field" in override
                        )
                    )
                    or (rule and "status" in rule)
                )
                and not is_cross
            )
            if has_explicit:
                res.verdict = VERDICT_PASS if not res.issues else VERDICT_FAIL
            else:
                res.verdict = classify_verdict(res, override, rule)
            case.probes[idx] = res
        return case.method + " " + case.path, case.verdict

    # 注意：为避免共享可变结构问题，直接在列表上迭代修改（无跨线程共享写）
    with concurrent.futures.ThreadPoolExecutor(
        max_workers=int(cfg.get("concurrency"))
    ) as ex:
        futures = {
            ex.submit(
                work,
                (
                    c,
                    {
                        "token": token,
                        "admin_token": admin_token,
                        "admin_mfa_secret": admin_mfa_secret,
                        "cross_token": cfg.get("_cross_token"),
                    },
                ),
            ): c
            for c in cases
        }
        for fut in concurrent.futures.as_completed(futures):
            done += 1
            label, verdict = fut.result()
            if verdict == VERDICT_FAIL:
                fail_count += 1
            if not cli.quiet and (done % 100 == 0 or verdict == VERDICT_FAIL):
                print(f"[run] {done}/{len(cases)}  {label} → {verdict}")
            if cfg.get("request_delay"):
                time.sleep(float(cfg.get("request_delay")))

    duration_total = time.monotonic() - t_start
    print(f"[run] 完成：{done} 条，失败 {fail_count} 条（{duration_total:.1f}s）")

    # ---- 3.5 L4 语义用例（真实资源 + 规范断言）----
    #
    # 单独串行执行：每条用例都是多步场景（建房 → 读 → 断言），并发执行会互相
    # 抢资源、也让失败定位变难。它们并入 cases 后与 L0~L3 一起进入报告与评分，
    # 这样健康度才覆盖「成功路径的语义正确性」。
    if "L4" in cfg["tiers"]:
        if str(cfg.get("env") or "").lower() == "prod":
            print("[L4] prod 环境跳过语义用例（会创建真实房间与媒体）")
        elif not token or not admin_token:
            print("[L4] 缺少 user/admin token，跳过语义用例（无法验证成功路径）")
        else:
            import semantic_checks

            sem_cases = semantic_checks.run_semantic_cases(
                sys.modules[__name__],
                cfg,
                user_token=token,
                admin_token=admin_token,
                admin_mfa_secret=admin_mfa_secret,
                outsider_token=cfg.get("_cross_token"),
            )
            cases.extend(sem_cases)
            bad = [c for c in sem_cases if c.verdict != VERDICT_PASS]
            print(
                f"[L4] 语义用例 {len(sem_cases)} 条："
                f"通过 {len(sem_cases) - len(bad)}，未通过 {len(bad)}"
            )
            for c in bad:
                reason = "; ".join(c.probes[0].issues or c.probes[0].checks)
                print(f"[L4]   ✗ {c.method} {c.path} → {c.verdict}：{reason}")

    # ---- 4. 报告 ----
    report_dir = Path(cfg.get("report_dir") or "reports")
    if not report_dir.is_absolute():
        report_dir = (SCRIPT_DIR / report_dir).resolve()
    report_dir.mkdir(parents=True, exist_ok=True)

    # 历史必须**先读**（写历史放在最后），否则本次运行会把自己当成基线。
    prev_run = None if cli.no_history else load_history(report_dir)
    report = build_report(cases, cfg, ledger_meta, skipped, started_at, duration_total)
    attach_trend(report, prev_run)
    if cli.no_history:
        report["trend"] = {
            "available": False,
            "reason": "已通过 --no-history 关闭历史对比",
        }

    json_out = (
        Path(cli.json_out) if cli.json_out else report_dir / "api_test_report.json"
    )
    md_out = Path(cli.md_out) if cli.md_out else report_dir / "api_test_report.md"
    html_out = (
        Path(cli.html_out) if cli.html_out else report_dir / "api_test_report.html"
    )

    json_out.write_text(
        json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    md_out.write_text(render_markdown(report), encoding="utf-8")
    html_out.write_text(render_html(report), encoding="utf-8")
    if not cli.no_history:
        write_history(report_dir, report)

    s = report["summary"]
    print()
    print("=" * 64)
    print(f"  环境: {cfg.get('env')}  目标: {cfg['base_url']}")
    print(
        f"  接口总数 {s['total']} | 通过 {s['passed']} | 警告 {s['warned']} | "
        f"失败 {s['failed']} | 跳过 {s['skipped']}"
    )
    print(f"  健康度评分: {s['health_score']} / 100（{s['grade']}）")
    print(f"  认证覆盖率: {_render_auth_coverage(s)}")
    print(f"  越权拦截:   {_render_cross_account(s)}")
    print(f"  分层:       {', '.join(report['meta'].get('tiers') or [])}")
    print(f"  趋势:       {_render_trend_line(report)}")
    print("=" * 64)
    print(f"  报告：{html_out}")
    print(f"        {md_out}")
    print(f"        {json_out}")

    # ---- 5. 认证降级门禁 ----
    #
    # 为什么必须失败而不是只警告：认证一旦拿不到 token，所有 `authed` 探测会
    # 静默塌缩成匿名 401 探测，而通过率/健康度**丝毫不变**。2026-10-10 实测：
    # 1016/1016、100/100「优秀」、exit 0，实际只验证了"匿名访问被拒绝"。
    # 这是「不会失败的门禁」的教科书形态 —— 放进 CI 只会制造虚假信心。
    # 因此：配置了认证凭据却拿不到 token ⇒ 非零退出（可用 --allow-anonymous-only 显式豁免）。
    user_expected = bool(
        cfg.get("auth_token")
        or (cfg.get("auth") or {}).get("username")
        or (cfg.get("auth") or {}).get("password")
    )
    admin_expected = bool(
        (cfg.get("admin") or {}).get("auth_token")
        or (cfg.get("admin") or {}).get("username")
        or (cfg.get("admin") or {}).get("password")
    )
    degraded: list[str] = []
    if user_expected and not cfg.get("_token"):
        degraded.append("普通用户 token 未获取到（全部 authed 探测已退化为匿名探测）")
    if admin_expected and not cfg.get("_admin_token"):
        degraded.append("admin token 未获取到（/_synapse/admin 探测已退化为匿名探测）")

    # 第二类降级：token **带上了但已失效**（无效/过期/被吊销）。
    # 此时认证覆盖率仍是 100%，但每个 authed 探测都吃 401 M_UNKNOWN_TOKEN ——
    # 覆盖率的分子是对的，语义却是空的。
    #
    # 判据只取「401 + token 类 errcode」：403 M_FORBIDDEN 是权限语义，是 authed
    # 探测的正常结果（本仓实测 47%），把它算进降级会让门禁在 token 健康时误报。
    invalid_rate = s.get("token_invalid_rate")
    if (
        (s.get("authed_probes_with_token") or 0) > 0
        and invalid_rate is not None
        and invalid_rate > 5.0
    ):
        degraded.append(
            f"token 已失效：{s['authed_token_invalid']}/{s['authed_probes_with_token']} "
            f"个 authed 探测返回 401 + token 类 errcode（{invalid_rate}%）"
            "—— token 已过期/被吊销/不属于该服务器"
        )

    if degraded:
        head = "⚠️ 认证降级" if cli.allow_anonymous_only else "❌ 认证降级（门禁失败）"
        print()
        print(f"{head}：", file=sys.stderr)
        for d in degraded:
            print(f"  - {d}", file=sys.stderr)
        print(
            "  本报告的通过率与健康度**只覆盖匿名探测**，不能据此判断接口功能正确性。",
            file=sys.stderr,
        )
        if cli.allow_anonymous_only:
            print(
                "  已指定 --allow-anonymous-only：降级被显式接受，退出码不受影响。",
                file=sys.stderr,
            )
        else:
            print(
                "  修法：① 排查登录失败原因（常见：登录频率限流 M_LIMIT_EXCEEDED、"
                "出口 IP 被登录锁定）；\n"
                "        ② 或直接注入有效 token（--token / API_TEST_TOKEN）；\n"
                "        ③ 若确实只想做匿名探测，显式传 --allow-anonymous-only。",
                file=sys.stderr,
            )
            return 3

    return 0 if s["failed"] == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
