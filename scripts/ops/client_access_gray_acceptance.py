#!/usr/bin/env python3
"""B-08/B-09/B-10 client_access 灰度验收脚本（真实部署 smoke）。

覆盖：
- mTLS 客户端证书（nginx -> X-Forwarded-Client-Cert）与缺失证书拒绝；
- Origin 强制校验；
- 平台应用证明策略（desktop exempt / android,ios required 或 optional + 验证器契约）；
- Proof nonce 防重放（可指定第二实例 URL 验证 Redis 跨实例 SET NX PX）；
- 注册、登录、whoami、refresh 与 X-Tjg-Key-Backing 上报。

依赖：python3 标准库 + openssl CLI；不读取/打印任何密钥内容。
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import http.client
import json
import os
import secrets
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.parse
from pathlib import Path

ORIGIN = "tauri://localhost"


def b64url(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii")


def sha256_hex(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


class P256Install:
    """使用 openssl 生成 P-256 设备密钥并构造 TJG-Client-Proof v1 请求头。"""

    def __init__(self, workdir: Path, label: str) -> None:
        self.install_id = f"install-gray-{label}-{secrets.token_hex(6)}"
        self.key_path = workdir / f"{label}.key.pem"
        subprocess.run(
            [
                "openssl",
                "ecparam",
                "-name",
                "prime256v1",
                "-genkey",
                "-noout",
                "-out",
                str(self.key_path),
            ],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        pub_der = subprocess.run(
            [
                "openssl",
                "pkey",
                "-in",
                str(self.key_path),
                "-pubout",
                "-outform",
                "DER",
            ],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        ).stdout
        if len(pub_der) < 65 or pub_der[-65] != 0x04:
            raise RuntimeError("unexpected P-256 public key DER")
        point = pub_der[-65:]
        x = b64url(point[1:33])
        y = b64url(point[33:65])
        self.canonical_jwk = f'{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}'
        self.public_key_b64 = b64url(self.canonical_jwk.encode("utf-8"))
        self.key_id = b64url(
            hashlib.sha256(self.canonical_jwk.encode("utf-8")).digest()[:16]
        )

    def _sign(self, signing_input: str) -> bytes:
        der = subprocess.run(
            ["openssl", "dgst", "-sha256", "-sign", str(self.key_path)],
            input=signing_input.encode("utf-8"),
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        ).stdout
        if len(der) < 8 or der[0] != 0x30 or der[2] != 0x02:
            raise RuntimeError("unexpected ECDSA DER signature")
        r_len = der[3]
        r = der[4 : 4 + r_len]
        idx = 4 + r_len
        if der[idx] != 0x02:
            raise RuntimeError("unexpected ECDSA DER signature (s)")
        s_len = der[idx + 1]
        s = der[idx + 2 : idx + 2 + s_len]
        return r.lstrip(b"\x00").rjust(32, b"\x00") + s.lstrip(b"\x00").rjust(
            32, b"\x00"
        )

    def proof_headers(
        self,
        method: str,
        path: str,
        token_hash: str,
        *,
        include_public_key: bool,
        nonce: str | None = None,
        timestamp_ms: int | None = None,
        attestation: str | None = None,
    ) -> dict[str, str]:
        nonce = nonce or b64url(os.urandom(18))
        ts = timestamp_ms or int(time.time() * 1000)
        payload = json.dumps(
            {
                "install_id": self.install_id,
                "key_id": self.key_id,
                "ts": ts,
                "nonce": nonce,
                "method": method,
                "path": path,
                "token_hash": token_hash,
            },
            separators=(",", ":"),
        )
        signing_input = "\n".join(
            [
                "v1",
                self.install_id,
                self.key_id,
                str(ts),
                nonce,
                method,
                path,
                token_hash,
            ]
        )
        if attestation is not None and attestation.strip():
            signing_input = f"{signing_input}\n{sha256_hex(attestation.strip())}"
        proof = (
            f"v1.{b64url(payload.encode('utf-8'))}.{b64url(self._sign(signing_input))}"
        )
        headers = {
            "X-Tjg-Proof-Version": "1",
            "X-Tjg-Install-Id": self.install_id,
            "X-Tjg-Key-Id": self.key_id,
            "X-Tjg-Timestamp": str(ts),
            "X-Tjg-Nonce": nonce,
            "X-Tjg-Token-Hash": token_hash,
            "X-Tjg-Proof": proof,
        }
        if include_public_key:
            headers["X-Tjg-Public-Key"] = self.public_key_b64
        return headers


class Client:
    def __init__(self, base_url: str, cert: Path | None, key: Path | None) -> None:
        parsed = urllib.parse.urlsplit(base_url)
        self.scheme = parsed.scheme
        self.host = parsed.hostname or "127.0.0.1"
        self.port = parsed.port or (443 if parsed.scheme == "https" else 80)
        self.base_path = parsed.path.rstrip("/")
        self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        self.context.check_hostname = False
        self.context.verify_mode = ssl.CERT_NONE
        if cert is not None and key is not None:
            self.context.load_cert_chain(certfile=str(cert), keyfile=str(key))

    def request(
        self,
        method: str,
        path: str,
        headers: dict[str, str] | None = None,
        body: dict | None = None,
    ) -> tuple[int, dict, str]:
        full_path = f"{self.base_path}{path}"
        hdrs = dict(headers or {})
        data = None
        if body is not None:
            data = json.dumps(body).encode("utf-8")
            hdrs.setdefault("Content-Type", "application/json")
        cls = (
            http.client.HTTPSConnection
            if self.scheme == "https"
            else http.client.HTTPConnection
        )
        conn = (
            cls(self.host, self.port, context=self.context, timeout=20)
            if self.scheme == "https"
            else cls(self.host, self.port, timeout=20)
        )
        try:
            conn.request(method, full_path, body=data, headers=hdrs)
            response = conn.getresponse()
            raw = response.read().decode("utf-8", errors="replace")
            try:
                parsed = json.loads(raw) if raw else {}
            except json.JSONDecodeError:
                parsed = {"raw": raw[:300]}
            return response.status, parsed, raw
        finally:
            conn.close()


class Checker:
    def __init__(self) -> None:
        self.failures: list[str] = []

    def check(self, name: str, condition: bool, detail: object = "") -> None:
        if condition:
            print(f"PASS {name}")
        else:
            print(f"FAIL {name}: {detail}")
            self.failures.append(name)


def signed_request(
    client: Client,
    install: P256Install,
    method: str,
    path: str,
    token_hash: str,
    *,
    include_public_key: bool = False,
    bearer: str | None = None,
    origin: str | None = ORIGIN,
    platform: str | None = "macos",
    attestation: str | None = None,
    key_backing: str | None = None,
    body: dict | None = None,
    nonce: str | None = None,
    timestamp_ms: int | None = None,
) -> tuple[int, dict, str, dict[str, str]]:
    headers = install.proof_headers(
        method,
        path,
        token_hash,
        include_public_key=include_public_key,
        nonce=nonce,
        timestamp_ms=timestamp_ms,
        attestation=attestation,
    )
    if origin is not None:
        headers["Origin"] = origin
    if platform is not None:
        headers["X-Tjg-Platform"] = platform
    if attestation is not None:
        headers["X-Tjg-Attestation"] = attestation
    if key_backing is not None:
        headers["X-Tjg-Key-Backing"] = key_backing
    if bearer is not None:
        headers["Authorization"] = f"Bearer {bearer}"
    status, payload, raw = client.request(method, path, headers, body)
    return status, payload, raw, headers


def run(args: argparse.Namespace) -> int:
    cert = Path(args.client_cert)
    key = Path(args.client_key)
    client = Client(args.base_url, cert, key)
    no_cert_client = Client(args.base_url, None, None)
    checker = Checker()

    with tempfile.TemporaryDirectory(prefix="tjg-gray-accept-") as tmp:
        workdir = Path(tmp)
        desktop = P256Install(workdir, "desktop")
        android = P256Install(workdir, "android")
        ios = P256Install(workdir, "ios")

        # 1) mTLS：带证书通过、无证书被拒
        status, body, raw, _ = signed_request(
            client,
            desktop,
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            include_public_key=True,
        )
        checker.check(
            "mtls+origin+desktop_exempt -> 200", status == 200, f"{status} {raw[:200]}"
        )
        status, body, raw, _ = signed_request(
            no_cert_client,
            desktop,
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            include_public_key=True,
        )
        checker.check(
            "missing mtls client cert -> 403 M_CLIENT_FORBIDDEN",
            status == 403 and body.get("errcode") == "M_CLIENT_FORBIDDEN",
            f"{status} {raw[:200]}",
        )

        # 2) Origin 强制
        status, body, raw, _ = signed_request(
            client,
            desktop,
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            include_public_key=True,
            origin=None,
        )
        checker.check(
            "missing origin -> 403 M_CLIENT_FORBIDDEN",
            status == 403 and body.get("errcode") == "M_CLIENT_FORBIDDEN",
            f"{status} {raw[:200]}",
        )
        status, body, raw, _ = signed_request(
            client,
            desktop,
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            include_public_key=True,
            origin="https://evil.example",
        )
        checker.check(
            "wrong origin -> 403 M_CLIENT_FORBIDDEN",
            status == 403 and body.get("errcode") == "M_CLIENT_FORBIDDEN",
            f"{status} {raw[:200]}",
        )

        # 3) 应用证明：desktop exempt；android/ios 按 --attestation-policy 强制或非强制
        valid_attestation = "dev-play-integrity-attestation-valid-0123456789"
        status, body, raw, _ = signed_request(
            client,
            android,
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            include_public_key=True,
            platform="android",
            attestation=valid_attestation,
        )
        checker.check(
            "android valid attestation -> 200", status == 200, f"{status} {raw[:200]}"
        )
        status, body, raw, _ = signed_request(
            client,
            android,
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            include_public_key=True,
            platform="android",
            attestation=None,
        )
        if args.attestation_policy == "required":
            checker.check(
                "android missing attestation -> 403 M_CLIENT_ATTESTATION_REQUIRED",
                status == 403
                and body.get("errcode") == "M_CLIENT_ATTESTATION_REQUIRED",
                f"{status} {raw[:200]}",
            )
        else:
            checker.check(
                "android missing attestation (optional) -> 200",
                status == 200,
                f"{status} {raw[:200]}",
            )
        status, body, raw, _ = signed_request(
            client,
            android,
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            include_public_key=True,
            platform="android",
            attestation="invalid-attestation-token-0123456789",
        )
        checker.check(
            "android invalid attestation -> 403 M_CLIENT_ATTESTATION_REQUIRED",
            status == 403 and body.get("errcode") == "M_CLIENT_ATTESTATION_REQUIRED",
            f"{status} {raw[:200]}",
        )
        status, body, raw, _ = signed_request(
            client,
            ios,
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            include_public_key=True,
            platform="ios",
            attestation="dev-app-attest-token-valid-0123456789",
        )
        checker.check(
            "ios valid attestation -> 200", status == 200, f"{status} {raw[:200]}"
        )
        if args.attestation_policy == "optional":
            status, body, raw, _ = signed_request(
                client,
                ios,
                "GET",
                "/_matrix/client/v3/login",
                "anonymous",
                include_public_key=True,
                platform="ios",
                attestation=None,
            )
            checker.check(
                "ios missing attestation (optional) -> 200",
                status == 200,
                f"{status} {raw[:200]}",
            )

        # 4) nonce 防重放（可跨第二实例验证 Redis SET NX PX）
        fixed_nonce = b64url(os.urandom(18))
        status, body, raw, headers = signed_request(
            client,
            desktop,
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            include_public_key=True,
            nonce=fixed_nonce,
        )
        checker.check(
            "replay first request -> 200", status == 200, f"{status} {raw[:200]}"
        )
        replay_client = (
            Client(args.replay_base_url, cert, key) if args.replay_base_url else client
        )
        status, body, raw = replay_client.request(
            "GET", "/_matrix/client/v3/login", headers
        )
        checker.check(
            "replay same nonce -> 403 M_CLIENT_PROOF_REPLAY",
            status == 403 and body.get("errcode") == "M_CLIENT_PROOF_REPLAY",
            f"{status} {raw[:200]}",
        )

        # 5) 注册/登录/whoami/refresh + key backing 上报
        username = f"gray{secrets.token_hex(4)}"
        password = "GrayAccept@123456"
        status, body, raw, _ = signed_request(
            client,
            desktop,
            "POST",
            "/_matrix/client/v3/register",
            "anonymous",
            include_public_key=True,
            key_backing="software",
            body={
                "username": username,
                "password": password,
                "auth": {"type": "m.login.dummy"},
            },
        )
        access = body.get("access_token")
        checker.check(
            "register with proof -> 200",
            status == 200 and isinstance(access, str),
            f"{status} {raw[:200]}",
        )
        if status == 200 and isinstance(access, str):
            status, body, raw, _ = signed_request(
                client,
                desktop,
                "GET",
                "/_matrix/client/v3/account/whoami",
                sha256_hex(access),
                bearer=access,
            )
            checker.check(
                "whoami with bound token -> 200", status == 200, f"{status} {raw[:200]}"
            )

        status, body, raw, _ = signed_request(
            client,
            desktop,
            "POST",
            "/_matrix/client/v3/login",
            "anonymous",
            key_backing="software",
            body={
                "type": "m.login.password",
                "identifier": {"type": "m.id.user", "user": username},
                "password": password,
            },
        )
        login_access = body.get("access_token")
        refresh_token = body.get("refresh_token")
        checker.check(
            "password login with proof + software key backing -> 200",
            status == 200
            and isinstance(login_access, str)
            and isinstance(refresh_token, str),
            f"{status} {raw[:200]}",
        )
        if status == 200 and isinstance(refresh_token, str):
            status, body, raw, _ = signed_request(
                client,
                desktop,
                "POST",
                "/_matrix/client/v3/refresh",
                sha256_hex(refresh_token),
                key_backing="software",
                body={"refresh_token": refresh_token},
            )
            new_access = body.get("access_token")
            checker.check(
                "refresh with key backing -> 200",
                status == 200 and isinstance(new_access, str),
                f"{status} {raw[:200]}",
            )
            if isinstance(new_access, str):
                status, body, raw, _ = signed_request(
                    client,
                    desktop,
                    "GET",
                    "/_matrix/client/v3/account/whoami",
                    sha256_hex(new_access),
                    bearer=new_access,
                )
                checker.check(
                    "whoami after refresh -> 200",
                    status == 200,
                    f"{status} {raw[:200]}",
                )

    if checker.failures:
        print(f"FAILED checks: {', '.join(checker.failures)}", file=sys.stderr)
        return 1
    print("ALL GRAY ACCEPTANCE CHECKS PASSED")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", default="https://10.168.1.231")
    parser.add_argument(
        "--replay-base-url", default="", help="第二实例 URL（验证跨实例 Redis nonce）"
    )
    parser.add_argument("--client-cert", default="docker/deploy/ssl/client-tjg.pem")
    parser.add_argument("--client-key", default="docker/deploy/ssl/client-tjg.key")
    parser.add_argument(
        "--attestation-policy",
        choices=("required", "optional"),
        default="required",
        help="android/ios 应用证明策略：required 时缺失应 403，optional 时缺失应 200（提供无效凭证仍 403）",
    )
    return run(parser.parse_args())


if __name__ == "__main__":
    raise SystemExit(main())
