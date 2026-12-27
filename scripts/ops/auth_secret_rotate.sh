#!/usr/bin/env bash
# auth_secrets 密钥轮换 / 应急吊销一键脚本（仅本地文件操作，不直接连接数据库）。
#
# 设计目标（docs/CLIENT_ACCESS_SECURITY_OPTIMIZATION_2026-12-27.md §3.4.3、§5.6）：
#   * generate-key / generate-secret：生成 PKCS#8 私钥（ES256/EdDSA）或 >=32 字节对称密钥文件（0600）；
#   * normal-rotate：新增 kid + 切换 active_kid，保留旧 key 继续验签/验旧 token（正常轮换）；
#   * emergency-rotate：为 token_signing 生成全新 kid 并移除旧 key，重启后服务端启动对账会判定为
#     应急轮换：吊销旧 kid 会话与 Token 绑定、清缓存、写审计事件（强制重新登录）。
#
# 默认 dry-run，不写任何文件；只有显式传 --apply 才生成密钥文件并原子更新 homeserver.yaml
#（更新前自动备份为 <config>.bak.<UTC 时间戳>）。
#
# 用法示例：
#   scripts/ops/auth_secret_rotate.sh normal-rotate --purpose token_signing \
#       --new-kid 2027-01 --config docker/config/homeserver.yaml --secrets-dir /run/secrets
#   scripts/ops/auth_secret_rotate.sh emergency-rotate --new-kid 2026-12-emergency \
#       --config docker/config/homeserver.yaml --secrets-dir /run/secrets --apply
#   scripts/ops/auth_secret_rotation_drill.sh   # 隔离临时目录自测，不触碰真实配置
set -euo pipefail
exec python3 - "$@" <<'PY'
from __future__ import annotations

import argparse
import base64
import datetime as dt
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

PURPOSES = ("token_signing", "email_token_hmac", "password_pepper")


def fail(message: str, code: int = 1) -> "NoReturn":  # type: ignore[name-defined]
    print(f"ERROR: {message}", file=sys.stderr)
    raise SystemExit(code)


def require_tools(tools: tuple[str, ...]) -> None:
    for tool in tools:
        if shutil.which(tool) is None:
            fail(f"缺少命令：{tool}", 2)


def indent_of(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def is_content(line: str) -> bool:
    stripped = line.strip()
    return bool(stripped) and not stripped.startswith("#")


def validate_kid(kid: str) -> None:
    if not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", kid):
        fail("kid 只允许 [A-Za-z0-9._-] 且长度 1..=64", 2)


def secret_basename(purpose: str, kid: str) -> str:
    validate_kid(kid)
    tag = purpose.replace("_", "-")
    if purpose == "token_signing":
        return f"auth_token_signing_{kid}.pem"
    return f"auth_{tag}_{kid}.secret"


def generate_token_signing_pem(path: Path, algorithm: str) -> None:
    require_tools(("openssl",))
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd, tmp_raw = tempfile.mkstemp(prefix=".auth-key-", dir=str(path.parent))
    tmp = Path(tmp_raw)
    try:
        os.close(fd)
        if algorithm == "ES256":
            cmd = ["openssl", "genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256", "-out", str(tmp)]
        elif algorithm == "EdDSA":
            cmd = ["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(tmp)]
        else:
            fail(f"不支持的 token_signing 算法：{algorithm}（仅 ES256/EdDSA）", 2)
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        check = subprocess.run(
            ["openssl", "pkey", "-in", str(tmp), "-noout"], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE
        )
        if check.returncode != 0:
            fail("生成的私钥无法被 openssl 解析", 1)
        pem = tmp.read_bytes()
        if b"-----BEGIN PRIVATE KEY-----" not in pem or b"-----END PRIVATE KEY-----" not in pem:
            fail("生成的私钥不是 PKCS#8 PEM（缺少 PRIVATE KEY 头）", 1)
        if path.exists():
            fail(f"密钥文件已存在，拒绝覆盖：{path}", 1)
        out_fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(out_fd, "wb") as handle:
            handle.write(pem)
        os.chmod(path, 0o600)
    finally:
        tmp.unlink(missing_ok=True)


def generate_symmetric_secret(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    if path.exists():
        fail(f"密钥文件已存在，拒绝覆盖：{path}", 1)
    value = base64.urlsafe_b64encode(os.urandom(48)).decode("ascii").rstrip("=") + "\n"
    out_fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(out_fd, "w", encoding="utf-8") as handle:
        handle.write(value)
    os.chmod(path, 0o600)


def validate_config_text(text: str, purpose: str, new_kid: str, *, emergency: bool) -> None:
    try:
        import yaml
    except ImportError:
        fail("需要 PyYAML（python3 -c 'import yaml'）来校验配置；请先安装后再执行", 2)
    try:
        data = yaml.safe_load(text)
    except Exception as exc:  # noqa: BLE001
        fail(f"更新后的 YAML 无法解析：{exc}", 1)
    if not isinstance(data, dict):
        fail("配置文件顶层不是 YAML mapping", 1)
    block = ((data.get("auth_secrets") or {}).get(purpose)) or {}
    if block.get("active_kid") != new_kid:
        fail(f"校验失败：auth_secrets.{purpose}.active_kid 未切换为 {new_kid}", 1)
    keys = block.get("keys") or []
    kids = [item.get("kid") for item in keys if isinstance(item, dict)]
    if new_kid not in kids:
        fail(f"校验失败：auth_secrets.{purpose}.keys 缺少新 kid {new_kid}", 1)
    if emergency and len(keys) != 1:
        fail(f"校验失败：应急轮换后 auth_secrets.token_signing.keys 应只剩 1 个 key，实际 {len(keys)}", 1)
    if len(set(kids)) != len(kids):
        fail(f"校验失败：auth_secrets.{purpose}.keys 存在重复 kid：{kids}", 1)


def key_entry_lines(purpose: str, kid: str, algorithm: str, ref: str, item_indent: int) -> list[str]:
    pad = " " * item_indent
    sub = " " * (item_indent + 2)
    lines = [f'{pad}- kid: "{kid}"\n']
    if purpose == "token_signing":
        lines.append(f'{sub}algorithm: "{algorithm}"\n')
    lines.append(f'{sub}key: "{ref}"\n')
    return lines


def update_config_text(
    text: str, purpose: str, new_kid: str, algorithm: str, ref: str, *, emergency: bool
) -> str:
    lines = text.splitlines(keepends=True)
    auth_index = None
    for idx, line in enumerate(lines):
        if re.match(r"^auth_secrets:\s*(#.*)?$", line.rstrip("\n")):
            auth_index = idx
            break
    if auth_index is None:
        fail("配置中未找到未注释的顶层 auth_secrets: 段；请先按 homeserver.yaml 模板启用该段", 1)

    auth_end = len(lines)
    for idx in range(auth_index + 1, len(lines)):
        raw = lines[idx]
        if is_content(raw) and indent_of(raw) == 0:
            auth_end = idx
            break

    purpose_index = None
    purpose_indent = 2
    for idx in range(auth_index + 1, auth_end):
        raw = lines[idx]
        if not is_content(raw):
            continue
        stripped = raw.strip()
        if stripped.startswith(f"{purpose}:"):
            purpose_indent = indent_of(raw)
            purpose_index = idx
            break
        if indent_of(raw) > 0:
            sibling = indent_of(raw)
            if raw.lstrip().endswith(":") and sibling <= 4:
                purpose_indent = sibling

    if purpose_index is None:
        # 在 auth_secrets 段末尾追加新的 purpose 块。
        insert_at = auth_end
        while insert_at > auth_index + 1 and not lines[insert_at - 1].strip():
            insert_at -= 1
        pad = " " * purpose_indent
        sub = " " * (purpose_indent + 2)
        item_indent = purpose_indent + 4
        block = [
            f"{pad}{purpose}:\n",
            f'{sub}active_kid: "{new_kid}"\n',
            f"{sub}keys:\n",
            *key_entry_lines(purpose, new_kid, algorithm, ref, item_indent),
        ]
        if purpose == "password_pepper":
            block.insert(1, f"{sub}enabled: true\n")
        lines[insert_at:insert_at] = block
        return "".join(lines)

    purpose_end = auth_end
    for idx in range(purpose_index + 1, auth_end):
        raw = lines[idx]
        if is_content(raw) and indent_of(raw) <= purpose_indent:
            purpose_end = idx
            break

    active_index = None
    keys_index = None
    for idx in range(purpose_index + 1, purpose_end):
        raw = lines[idx]
        if not is_content(raw):
            continue
        stripped = raw.strip()
        if stripped.startswith("active_kid:"):
            active_index = idx
        elif stripped.startswith("keys:"):
            keys_index = idx
    if active_index is None:
        fail(f"auth_secrets.{purpose} 缺少 active_kid", 1)
    if keys_index is None:
        fail(f"auth_secrets.{purpose} 缺少 keys", 1)

    keys_indent = indent_of(lines[keys_index])
    keys_end = purpose_end
    for idx in range(keys_index + 1, purpose_end):
        raw = lines[idx]
        if is_content(raw) and indent_of(raw) <= keys_indent:
            keys_end = idx
            break

    item_indent = keys_indent + 2
    for idx in range(keys_index + 1, keys_end):
        raw = lines[idx]
        if raw.lstrip().startswith("- "):
            item_indent = indent_of(raw)
            break

    new_entries = key_entry_lines(purpose, new_kid, algorithm, ref, item_indent)
    if emergency:
        lines[keys_index + 1 : keys_end] = new_entries
    else:
        insert_at = keys_index + 1
        for idx in range(keys_index + 1, keys_end):
            raw = lines[idx]
            if raw.strip():
                insert_at = idx + 1
        lines[insert_at:insert_at] = new_entries

    # 重新定位 active_kid（前面的插入可能改变行号）。
    for idx in range(purpose_index + 1, len(lines)):
        raw = lines[idx]
        if is_content(raw) and indent_of(raw) <= purpose_indent and idx > purpose_index + 1:
            break
        if is_content(raw) and raw.strip().startswith("active_kid:"):
            active_index = idx
            break
    active_pad = " " * indent_of(lines[active_index])
    lines[active_index] = f'{active_pad}active_kid: "{new_kid}"\n'
    return "".join(lines)


def apply_config_update(config_path: Path, updated_text: str, backup_suffix: str) -> Path:
    backup = config_path.with_name(f"{config_path.name}.bak.{backup_suffix}")
    shutil.copy2(config_path, backup)
    mode = config_path.stat().st_mode & 0o777
    fd, tmp_raw = tempfile.mkstemp(prefix=".homeserver-", dir=str(config_path.parent))
    tmp = Path(tmp_raw)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(updated_text)
        os.chmod(tmp, mode)
        os.replace(tmp, config_path)
    finally:
        tmp.unlink(missing_ok=True)
    return backup


def cmd_generate_key(args: argparse.Namespace) -> int:
    if args.purpose != "token_signing":
        fail("generate-key 仅用于 token_signing；对称密钥请用 generate-secret", 2)
    validate_kid(args.kid)
    target = Path(args.out)
    if not args.apply:
        print(f"[dry-run] 将生成 {args.algorithm} PKCS#8 私钥：{target}（0600）")
        return 0
    generate_token_signing_pem(target, args.algorithm)
    print(f"[ok] 已生成 {args.algorithm} 私钥：{target}（0600）")
    return 0


def cmd_generate_secret(args: argparse.Namespace) -> int:
    if args.purpose not in ("email_token_hmac", "password_pepper"):
        fail("generate-secret 用于 email_token_hmac/password_pepper", 2)
    validate_kid(args.kid)
    target = Path(args.out)
    if not args.apply:
        print(f"[dry-run] 将生成 48 字节对称密钥：{target}（0600）")
        return 0
    generate_symmetric_secret(target)
    print(f"[ok] 已生成对称密钥：{target}（0600）")
    return 0


def run_rotate(args: argparse.Namespace, *, emergency: bool) -> int:
    purpose = "token_signing" if emergency else args.purpose
    validate_kid(args.new_kid)
    config_path = Path(args.config)
    if not config_path.exists():
        fail(f"配置文件不存在：{config_path}", 1)
    secret_dir = Path(args.secrets_dir)
    key_path = secret_dir / secret_basename(purpose, args.new_kid)
    ref = f"file:{key_path}"
    algorithm = args.algorithm if purpose == "token_signing" else ""

    text = config_path.read_text(encoding="utf-8")
    updated = update_config_text(
        text, purpose, args.new_kid, algorithm or "ES256", ref, emergency=emergency
    )
    validate_config_text(updated, purpose, args.new_kid, emergency=emergency)

    mode_label = "应急轮换（旧 key 将全部移除，重启后吊销全部旧会话并强制重新登录）" if emergency else "正常轮换（保留旧 key）"
    print(f"轮换模式：{mode_label}")
    print(f"用途：{purpose}")
    print(f"新 kid：{args.new_kid}")
    if purpose == "token_signing":
        print(f"算法：{args.algorithm}")
    print(f"新密钥文件：{key_path}（0600）")
    print(f"配置引用：{ref}")
    print("配置变更预览：")
    print(f'  auth_secrets.{purpose}.active_kid -> "{args.new_kid}"')
    if emergency:
        print(f"  auth_secrets.{purpose}.keys -> 仅保留 {args.new_kid}")
    else:
        print(f"  auth_secrets.{purpose}.keys += {args.new_kid}（保留全部旧 kid）")

    if not args.apply:
        print("[dry-run] 未写入任何文件；确认无误后加 --apply 执行。")
        return 0

    if key_path.exists():
        fail(f"密钥文件已存在，拒绝覆盖（避免破坏旧 kid）：{key_path}", 1)
    if purpose == "token_signing":
        generate_token_signing_pem(key_path, args.algorithm)
    else:
        generate_symmetric_secret(key_path)
    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    backup = apply_config_update(config_path, updated, stamp)
    print(f"[ok] 已写入新密钥与配置：{config_path}（备份：{backup}）")
    if emergency:
        print("后续步骤：")
        print("  1) 重启/滚动重启所有服务实例，触发启动期 token_signing 对账；")
        print("  2) 确认审计日志出现 event=security_audit token_signing_emergency_rotation，")
        print("     且 audit_events 出现 action=auth_secrets.token_signing.emergency_rotate；")
        print("  3) 旧 access token 应返回 401，旧 refresh token 刷新失败，客户端需重新登录；")
        print(f"  4) 回滚：恢复 {backup} 并重启（仅在确认新密钥未被使用且旧密钥未泄露时）。")
    else:
        print("后续步骤：")
        print("  1) 重启/滚动重启所有服务实例使配置生效；")
        print(f"  2) 等待旧 kid {args.new_kid} 签发的旧票据/token 过期或用户迁移完成后，")
        print("     再从 auth_secrets.%s.keys 中移除旧条目。" % purpose)
    return 0


def cmd_normal_rotate(args: argparse.Namespace) -> int:
    return run_rotate(args, emergency=False)


def cmd_emergency_rotate(args: argparse.Namespace) -> int:
    if args.restart_cmd and not args.apply:
        fail("--restart-cmd 只能与 --apply 一起使用", 2)
    code = run_rotate(args, emergency=True)
    if code == 0 and args.apply and args.restart_cmd:
        print(f"[exec] 执行重启命令：{args.restart_cmd}")
        result = subprocess.run(args.restart_cmd, shell=True)
        if result.returncode != 0:
            fail(f"重启命令退出码 {result.returncode}；请手动重启并检查服务日志", result.returncode)
    return code


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="auth_secrets 密钥生成、正常轮换与应急轮换")
    sub = parser.add_subparsers(dest="command", required=True)

    p_key = sub.add_parser("generate-key", help="生成 token_signing PKCS#8 私钥")
    p_key.add_argument("--purpose", default="token_signing")
    p_key.add_argument("--kid", required=True)
    p_key.add_argument("--algorithm", choices=("ES256", "EdDSA"), default="ES256")
    p_key.add_argument("--out", required=True)
    p_key.add_argument("--apply", action="store_true")
    p_key.set_defaults(func=cmd_generate_key)

    p_secret = sub.add_parser("generate-secret", help="生成 email_token_hmac/password_pepper 对称密钥")
    p_secret.add_argument("--purpose", choices=("email_token_hmac", "password_pepper"), required=True)
    p_secret.add_argument("--kid", required=True)
    p_secret.add_argument("--out", required=True)
    p_secret.add_argument("--apply", action="store_true")
    p_secret.set_defaults(func=cmd_generate_secret)

    for name, func in (("normal-rotate", cmd_normal_rotate), ("emergency-rotate", cmd_emergency_rotate)):
        p_rot = sub.add_parser(name, help="更新 homeserver.yaml 并生成新密钥")
        p_rot.add_argument("--config", required=True)
        if name == "normal-rotate":
            p_rot.add_argument("--purpose", choices=PURPOSES, default="token_signing")
        p_rot.add_argument("--new-kid", required=True)
        p_rot.add_argument("--algorithm", choices=("ES256", "EdDSA"), default="ES256")
        p_rot.add_argument("--secrets-dir", default="/run/secrets")
        p_rot.add_argument("--apply", action="store_true")
        if name == "emergency-rotate":
            p_rot.add_argument("--restart-cmd", default=None)
        p_rot.set_defaults(func=func)
    return parser


def main() -> int:
    args = build_parser().parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
PY
