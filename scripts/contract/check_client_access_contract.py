#!/usr/bin/env python3
"""客户端访问契约单源校验/生成脚本。

单一来源：docs/contracts/client-access-contract.json
本仓库派生文件：
  * docs/contracts/fixtures/tjg-client-proof-v1-routes.json（由 anonymous_paths 生成）
兄弟仓库镜像（存在时校验/同步）：
  * Tjg: clientProofRoutes.json 与 tjg-client-proof-v1-vectors.json（字节级同步）
  * matrix-js-sdk: docs/contracts/client-access-contract.json 与 vectors fixture
源码常量校验：
  * Rust: Proof 头常量、错误码、匿名路径与豁免路径（synapse-services / synapse-web）
  * SDK: src/@types/client-access-contract.generated.ts（头常量、错误码、匿名路由、豁免前缀、媒体能力）
  * SDK: src/@types/errors.ts 仅消费生成常量，禁止手抄 M_CLIENT_* / X-Tjg-* 字面量

用法：
  python3 scripts/contract/check_client_access_contract.py           # 校验
  python3 scripts/contract/check_client_access_contract.py --write   # 重生成后端 routes、SDK 契约镜像并同步兄弟仓库 fixture
"""

from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CONTRACT = ROOT / "docs/contracts/client-access-contract.json"
ROUTES_FIXTURE = ROOT / "docs/contracts/fixtures/tjg-client-proof-v1-routes.json"
VECTORS_FIXTURE = ROOT / "docs/contracts/fixtures/tjg-client-proof-v1-vectors.json"
SIBLING_ROOT = ROOT.parent

TJG_ROOT = SIBLING_ROOT / "Tjg"
SDK_ROOT = SIBLING_ROOT / "matrix-js-sdk"
TJG_ROUTES = TJG_ROOT / "src/services/matrix/network/clientProofRoutes.json"
TJG_VECTORS = (
    TJG_ROOT
    / "src/services/matrix/network/__tests__/fixtures/tjg-client-proof-v1-vectors.json"
)
SDK_CONTRACT = SDK_ROOT / "docs/contracts/client-access-contract.json"
SDK_VECTORS = SDK_ROOT / "docs/contracts/fixtures/tjg-client-proof-v1-vectors.json"
SDK_ERRORS_TS = SDK_ROOT / "src/@types/errors.ts"
SDK_GENERATED_TS = SDK_ROOT / "src/@types/client-access-contract.generated.ts"

RUST_PROOF_RS = ROOT / "synapse-services/src/client_access/proof.rs"
RUST_BINDING_RS = ROOT / "synapse-web/src/middleware/client_access/binding.rs"
RUST_MIDDLEWARE_PROOF_RS = ROOT / "synapse-web/src/middleware/client_access/proof.rs"

SDK_HEADER_KEYS = {
    "proof": "proof",
    "proof_version": "proofVersion",
    "install_id": "installId",
    "key_id": "keyId",
    "timestamp": "timestamp",
    "nonce": "nonce",
    "token_hash": "tokenHash",
    "public_key": "publicKey",
    "attestation": "attestation",
    "platform": "platform",
    "key_backing": "keyBacking",
}


def header_title(lower_name: str) -> str:
    return "-".join(part.capitalize() for part in lower_name.split("-"))


def render_routes(contract: dict) -> str:
    routes = {
        "contract": contract["contract"],
        "contract_version": contract["contract_version"],
        "anonymous_paths": contract["anonymous_paths"],
        "non_anonymous_examples": contract["non_anonymous_examples"],
    }
    return json.dumps(routes, indent=2, ensure_ascii=False) + "\n"


def render_prettier_json(
    value: object, level: int = 0, width: int = 120, prefix_len: int = 0
) -> str:
    """按 SDK 仓库 Prettier 配置（4 空格缩进、printWidth 120）输出稳定 JSON。"""
    indent = "    " * level
    if isinstance(value, dict):
        if not value:
            return "{}"
        lines = ["{"]
        items = list(value.items())
        for index, (key, item) in enumerate(items):
            key_prefix = (
                "    " * (level + 1) + json.dumps(key, ensure_ascii=False) + ": "
            )
            rendered = render_prettier_json(item, level + 1, width, len(key_prefix))
            comma = "," if index < len(items) - 1 else ""
            lines.append(key_prefix + rendered + comma)
        lines.append(indent + "}")
        return "\n".join(lines)
    if isinstance(value, list):
        if not value:
            return "[]"
        if all(not isinstance(item, (dict, list)) for item in value):
            compact = (
                "["
                + ", ".join(json.dumps(item, ensure_ascii=False) for item in value)
                + "]"
            )
            if prefix_len + len(compact) <= width:
                return compact
        child_indent = "    " * (level + 1)
        lines = ["["]
        for index, item in enumerate(value):
            rendered = render_prettier_json(item, level + 1, width, len(child_indent))
            comma = "," if index < len(value) - 1 else ""
            lines.append(child_indent + rendered + comma)
        lines.append(indent + "]")
        return "\n".join(lines)
    return json.dumps(value, ensure_ascii=False)


def sdk_contract_payload(contract: dict, vectors_bytes: bytes) -> dict:
    headers = {
        SDK_HEADER_KEYS[key]: header_title(value)
        for key, value in contract["headers"].items()
    }
    error_codes = {
        entry["code"]: entry["http_status"]
        for entry in contract["error_codes"].values()
    }
    media = contract["media"]
    return {
        "contract": "client-access-contract",
        "version": contract["contract_version"],
        "sourceDocument": "docs/contracts/tjg-client-proof-v1.md",
        "proofVersion": contract["contract_version"],
        "anonymousTokenHash": contract["anonymous_token_hash"],
        "headers": headers,
        "anonymousPaths": contract["anonymous_paths"],
        "exemptPathPrefixes": contract["exempt_path_prefixes"],
        "errorCodes": error_codes,
        "proofRetryableCodes": contract["proof_retryable_codes"],
        "reauthRequiredCodes": contract["reauth_required_codes"],
        "media": {
            "authenticatedEndpoint": media["authenticated_endpoint"],
            "queryAccessTokenAllowed": media["query_access_token_allowed"],
        },
        "fixture": "docs/contracts/fixtures/tjg-client-proof-v1-vectors.json",
        "fixtureSha256": hashlib.sha256(vectors_bytes).hexdigest(),
    }


def render_sdk_contract(contract: dict, vectors_bytes: bytes) -> str:
    return render_prettier_json(sdk_contract_payload(contract, vectors_bytes)) + "\n"


def _ts_literal(value: object) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    return json.dumps(value, ensure_ascii=False)


def render_sdk_generated_ts(payload: dict) -> str:
    lines = [
        "// AUTO-GENERATED FILE. DO NOT EDIT.",
        "// Source: synapse-rust/docs/contracts/client-access-contract.json",
        "// Regenerate: python3 synapse-rust/scripts/contract/check_client_access_contract.py --write",
        "",
        "export const CLIENT_ACCESS_CONTRACT_METADATA = {",
    ]
    for key in (
        "contract",
        "version",
        "sourceDocument",
        "proofVersion",
        "anonymousTokenHash",
        "fixture",
        "fixtureSha256",
    ):
        lines.append(f"    {key}: {_ts_literal(payload[key])},")
    lines += [
        "} as const;",
        "",
        f"export const CLIENT_PROOF_VERSION = {_ts_literal(payload['proofVersion'])} as const;",
        "",
    ]

    lines.append("export const CLIENT_PROOF_HEADERS = {")
    for key, value in payload["headers"].items():
        ts_key = re.sub(r"(?<!^)(?=[A-Z])", "_", key).upper()
        lines.append(f"    {ts_key}: {_ts_literal(header_title(value))},")
    lines += ["} as const;", ""]

    lines.append("export const CLIENT_ACCESS_ERROR_CODES = {")
    for code in payload["errorCodes"]:
        lines.append(f"    {code}: {_ts_literal(code)},")
    lines += ["} as const;", ""]

    lines.append("export const CLIENT_ACCESS_ERROR_HTTP_STATUS = {")
    for code, status in payload["errorCodes"].items():
        lines.append(f"    {code}: {status},")
    lines += ["} as const;", ""]

    def append_array(name: str, values: list[str]) -> None:
        compact = f"export const {name} = [{', '.join(_ts_literal(v) for v in values)}] as const;"
        if len(compact) <= 120:
            lines.append(compact)
        else:
            lines.append(f"export const {name} = [")
            lines.extend(f"    {_ts_literal(v)}," for v in values)
            lines.append("] as const;")
        lines.append("")

    append_array("CLIENT_ACCESS_PROOF_RETRYABLE_CODES", payload["proofRetryableCodes"])
    append_array("CLIENT_ACCESS_REAUTH_REQUIRED_CODES", payload["reauthRequiredCodes"])
    append_array("CLIENT_ACCESS_ANONYMOUS_PATHS", payload["anonymousPaths"])
    append_array("CLIENT_ACCESS_EXEMPT_PATH_PREFIXES", payload["exemptPathPrefixes"])

    lines.append("export const CLIENT_ACCESS_MEDIA_CAPABILITIES = {")
    for key, value in payload["media"].items():
        lines.append(f"    {key}: {_ts_literal(value)},")
    lines += ["} as const;", ""]
    return "\n".join(lines)


def validate_contract(contract: dict) -> list[str]:
    errors: list[str] = []
    required_headers = {
        "proof_version",
        "install_id",
        "key_id",
        "timestamp",
        "nonce",
        "token_hash",
        "public_key",
        "proof",
        "attestation",
        "platform",
        "key_backing",
    }
    headers = contract.get("headers", {})
    if set(headers) != required_headers:
        errors.append(
            f"headers 键集合不符合契约：{sorted(set(headers) ^ required_headers)}"
        )
    for name, value in headers.items():
        if not isinstance(value, str) or not value or value != value.lower():
            errors.append(f"header {name} 必须是非空小写字符串：{value!r}")
    if contract.get("anonymous_token_hash") != "anonymous":
        errors.append("anonymous_token_hash 必须为 anonymous")

    expected_codes = {
        "M_CLIENT_PROOF_REQUIRED",
        "M_CLIENT_PROOF_REPLAY",
        "M_CLIENT_FORBIDDEN",
        "M_CLIENT_REVOKED",
        "M_CLIENT_ATTESTATION_REQUIRED",
        "M_CLIENT_ATTESTATION_UNAVAILABLE",
        "M_CLIENT_BINDING_MISMATCH",
    }
    codes = {value.get("code") for value in contract.get("error_codes", {}).values()}
    if codes != expected_codes:
        errors.append(f"error_codes 集合不符合契约：{sorted(codes ^ expected_codes)}")

    anonymous_paths = contract.get("anonymous_paths", [])
    if not anonymous_paths or len(anonymous_paths) != len(set(anonymous_paths)):
        errors.append("anonymous_paths 必须非空且无重复")
    for path in anonymous_paths:
        if not path.startswith("/"):
            errors.append(f"匿名路径必须以 / 开头：{path!r}")
    examples = contract.get("non_anonymous_examples", [])
    if not examples:
        errors.append("non_anonymous_examples 不能为空")
    overlap = set(anonymous_paths) & set(examples)
    if overlap:
        errors.append(f"匿名与非匿名示例冲突：{sorted(overlap)}")

    exempt_prefixes = contract.get("exempt_path_prefixes", [])
    if not exempt_prefixes or len(exempt_prefixes) != len(set(exempt_prefixes)):
        errors.append("exempt_path_prefixes 必须非空且无重复")
    for prefix in exempt_prefixes:
        if not prefix.startswith("/"):
            errors.append(f"豁免前缀必须以 / 开头：{prefix!r}")
    for rule in contract.get("exempt_suffix_rules", []):
        if not str(rule.get("prefix", "")).startswith("/") or not str(
            rule.get("suffix", "")
        ).startswith("/"):
            errors.append(f"exempt_suffix_rules 非法：{rule!r}")

    retryable = contract.get("proof_retryable_codes", [])
    reauth = contract.get("reauth_required_codes", [])
    for label, values in (
        ("proof_retryable_codes", retryable),
        ("reauth_required_codes", reauth),
    ):
        unknown = sorted(set(values) - codes)
        if not values or unknown:
            errors.append(f"{label} 必须非空且只引用已知错误码：{unknown}")
    overlap_codes = sorted(set(retryable) & set(reauth))
    if overlap_codes:
        errors.append(f"重试与重新认证错误码分类冲突：{overlap_codes}")

    attestation = contract.get("attestation", {})
    if attestation.get("verifier_modes") != ["development", "production"]:
        errors.append("attestation.verifier_modes 必须为 ['development', 'production']")
    if "dev_stub" not in attestation.get("development_aliases", []):
        errors.append("attestation.development_aliases 必须包含 dev_stub")
    packages = attestation.get("required_platform_package_names", {})
    if not packages.get("android") or not packages.get("ios"):
        errors.append(
            "attestation.required_platform_package_names 必须同时包含 android 与 ios"
        )
    for field in ("request_fields", "response_fields", "production_binding_fields"):
        if not attestation.get(field):
            errors.append(f"attestation.{field} 不能为空")
    if contract.get("mtls", {}).get("modes") != ["off", "optional", "required"]:
        errors.append("mtls.modes 必须为 ['off', 'optional', 'required']")
    media = contract.get("media", {})
    if (
        media.get("authenticated_endpoint") is not True
        or media.get("query_access_token_allowed") is not False
    ):
        errors.append("media 必须固定为认证端点且禁止 query access_token")
    return errors


def first_diff(expected: str, actual: str) -> str:
    diff = list(
        difflib.unified_diff(
            expected.splitlines(),
            actual.splitlines(),
            fromfile="contract-single-source",
            tofile="target",
            lineterm="",
            n=1,
        )
    )
    return "\n".join(diff[:12]) if diff else ""


def check_vectors(contract: dict, vectors_bytes: bytes) -> list[str]:
    errors: list[str] = []
    vectors = json.loads(vectors_bytes.decode("utf-8"))
    if vectors.get("contract") != contract["contract"]:
        errors.append("vectors fixture contract 与契约单源不一致")
    if str(vectors.get("contract_version")) != str(contract["contract_version"]):
        errors.append("vectors fixture contract_version 与契约单源不一致")
    header_titles = {header_title(value) for value in contract["headers"].values()}
    codes = {value["code"] for value in contract["error_codes"].values()}
    for vector in vectors.get("vectors", []):
        name = vector.get("name", "<unnamed>")
        for header in vector.get("headers", {}):
            if header not in header_titles:
                errors.append(f"vectors[{name}] 使用了未在契约声明的头：{header}")
        matrix_code = vector.get("expected", {}).get("matrix_code")
        if matrix_code and matrix_code not in codes:
            errors.append(
                f"vectors[{name}] expected.matrix_code 不在契约错误码中：{matrix_code}"
            )
    if not vectors.get("vectors"):
        errors.append("vectors fixture 不能为空")
    return errors


def check_rust_sources(contract: dict) -> list[str]:
    errors: list[str] = []
    proof_text = RUST_PROOF_RS.read_text(encoding="utf-8")
    constants = dict(
        re.findall(r'pub const (HEADER_[A-Z_]+): &str = "([^"]+)";', proof_text)
    )
    for key, value in contract["headers"].items():
        const_name = f"HEADER_{key.upper()}"
        actual = constants.get(const_name)
        if actual != value:
            errors.append(
                f"Rust {RUST_PROOF_RS.name} {const_name} 与单源不一致：期望 {value!r}，实际 {actual!r}"
            )
    token_hash_match = re.search(
        r'pub const ANONYMOUS_TOKEN_HASH: &str = "([^"]+)";', proof_text
    )
    actual_hash = token_hash_match.group(1) if token_hash_match else None
    if actual_hash != contract["anonymous_token_hash"]:
        errors.append(
            f"Rust {RUST_PROOF_RS.name} ANONYMOUS_TOKEN_HASH 与单源不一致：期望 {contract['anonymous_token_hash']!r}，实际 {actual_hash!r}"
        )
    contract_codes = {value["code"] for value in contract["error_codes"].values()}
    rust_codes = set(re.findall(r'"(M_CLIENT_[A-Z_]+)"', proof_text))
    if rust_codes != contract_codes:
        errors.append(
            f"Rust 错误码与单源不一致：缺少 {sorted(contract_codes - rust_codes)}，多余 {sorted(rust_codes - contract_codes)}"
        )
    for entry in contract["error_codes"].values():
        code, status = entry["code"], entry["http_status"]
        if status == 503 and not re.search(
            r"AttestationUnavailable\s*=>\s*503", proof_text
        ):
            errors.append(f"Rust {code} 必须映射为 503")
        if status == 401 and not re.search(
            r"ProofRequired\(_\)\s*=>\s*401", proof_text
        ):
            errors.append(f"Rust {code} 必须映射为 401")

    binding_text = RUST_BINDING_RS.read_text(encoding="utf-8")
    match_block = re.search(
        r"let anonymous = matches!\((.*?)\n\s*\);", binding_text, re.DOTALL
    )
    rust_paths = re.findall(r'"([^"]+)"', match_block.group(1)) if match_block else []
    if set(rust_paths) != set(contract["anonymous_paths"]):
        missing = sorted(set(contract["anonymous_paths"]) - set(rust_paths))
        extra = sorted(set(rust_paths) - set(contract["anonymous_paths"]))
        errors.append(
            f"Rust 匿名路由与单源不一致：{RUST_BINDING_RS.name} 缺少 {missing}，多余 {extra}"
        )

    middleware_text = RUST_MIDDLEWARE_PROOF_RS.read_text(encoding="utf-8")
    exempt_text = extract_fn(middleware_text, "is_exempt") + extract_fn(
        middleware_text, "is_appservice_path"
    )
    rust_exempt = set(re.findall(r'"([^"]+)"', exempt_text))
    expected_exempt = set(contract["exempt_path_prefixes"])
    for rule in contract.get("exempt_suffix_rules", []):
        expected_exempt.add(rule["prefix"])
        expected_exempt.add(rule["suffix"])
    if rust_exempt != expected_exempt:
        errors.append(
            f"Rust 豁免路由与单源不一致：{RUST_MIDDLEWARE_PROOF_RS.name} 缺少 {sorted(expected_exempt - rust_exempt)}，多余 {sorted(rust_exempt - expected_exempt)}"
        )
    return errors


def extract_fn(text: str, name: str) -> str:
    match = re.search(rf"fn {name}\([^)]*\)[^{{]*\{{(.*?)\n\}}", text, re.DOTALL)
    return match.group(1) if match else ""


def check_sdk_constants(contract: dict) -> list[str]:
    if not SDK_ERRORS_TS.is_file():
        return []
    errors: list[str] = []
    text = SDK_ERRORS_TS.read_text(encoding="utf-8")
    import_match = re.search(
        r'import\s*\{([^}]+)\}\s*from\s*"\./client-access-contract\.generated"',
        text,
        re.DOTALL,
    )
    imported = (
        set(re.findall(r"\b[A-Z][A-Z0-9_]*\b", import_match.group(1)))
        if import_match
        else set()
    )
    required_imports = {
        "CLIENT_ACCESS_ERROR_CODES",
        "CLIENT_ACCESS_ERROR_HTTP_STATUS",
        "CLIENT_ACCESS_PROOF_RETRYABLE_CODES",
        "CLIENT_ACCESS_REAUTH_REQUIRED_CODES",
    }
    missing_imports = sorted(required_imports - imported)
    if missing_imports:
        errors.append(
            f"SDK {SDK_ERRORS_TS.name} 必须从 client-access-contract.generated 消费生成常量，缺少：{missing_imports}"
        )
    hand_copied = sorted(
        set(re.findall(r'"(M_CLIENT_[A-Z0-9_]+)"', text))
        | set(re.findall(r'"(X-Tjg-[A-Za-z0-9-]+)"', text))
    )
    if hand_copied:
        errors.append(
            f"SDK {SDK_ERRORS_TS.name} 存在手抄契约常量（应改由生成文件导出）：{hand_copied}"
        )
    return errors


def sync_targets(
    contract: dict,
    routes_text: str,
    vectors_bytes: bytes,
    sdk_contract_text: str,
    sdk_generated_text: str,
    write: bool,
) -> list[str]:
    errors: list[str] = []
    byte_targets = [
        ("Tjg routes", TJG_ROUTES, routes_text.encode("utf-8")),
        ("Tjg vectors", TJG_VECTORS, vectors_bytes),
        ("SDK vectors", SDK_VECTORS, vectors_bytes),
    ]
    text_targets = [
        ("SDK contract", SDK_CONTRACT, sdk_contract_text),
        ("SDK generated constants", SDK_GENERATED_TS, sdk_generated_text),
    ]

    if write:
        ROUTES_FIXTURE.write_text(routes_text, encoding="utf-8")
        for _label, path, payload in byte_targets:
            if path.parent.is_dir():
                path.write_bytes(payload)
        if SDK_ROOT.is_dir():
            SDK_CONTRACT.write_text(sdk_contract_text, encoding="utf-8")
            SDK_GENERATED_TS.write_text(sdk_generated_text, encoding="utf-8")
    else:
        if not ROUTES_FIXTURE.exists():
            errors.append(f"缺少 routes fixture：{ROUTES_FIXTURE}")
        elif ROUTES_FIXTURE.read_text(encoding="utf-8") != routes_text:
            errors.append(
                "tjg-client-proof-v1-routes.json 与契约单源不一致（运行 --write 重生成）"
            )

    for label, path, payload in byte_targets:
        if not path.parent.parent.is_dir():
            continue
        if not path.exists():
            errors.append(f"{label} 镜像不存在：{path}")
            continue
        actual = path.read_bytes()
        if actual != payload:
            detail = first_diff(
                payload.decode("utf-8", errors="replace"),
                actual.decode("utf-8", errors="replace"),
            )
            errors.append(
                f"{label} 与契约单源不一致（运行 --write 重生成）：{path}\n{detail}"
            )

    for label, path, expected_text in text_targets:
        if not path.parent.is_dir():
            continue
        if not path.exists():
            errors.append(f"{label} 镜像不存在：{path}")
            continue
        actual_text = path.read_text(encoding="utf-8")
        if actual_text != expected_text:
            errors.append(
                f"{label} 与契约单源不一致（运行 --write 重生成）：{path}\n"
                + first_diff(expected_text, actual_text)
            )
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--write",
        action="store_true",
        help="按单源重写后端 routes fixture、SDK 契约镜像并同步兄弟仓库 fixture",
    )
    args = parser.parse_args()

    contract = json.loads(CONTRACT.read_text(encoding="utf-8"))
    errors = validate_contract(contract)
    expected_routes = render_routes(contract)

    if not VECTORS_FIXTURE.exists():
        errors.append(f"缺少 vectors fixture：{VECTORS_FIXTURE}")
        vectors_bytes = b""
    else:
        vectors_bytes = VECTORS_FIXTURE.read_bytes()
        if vectors_bytes:
            errors.extend(check_vectors(contract, vectors_bytes))

    sdk_payload = sdk_contract_payload(contract, vectors_bytes)
    sdk_contract_text = render_sdk_contract(contract, vectors_bytes)
    sdk_generated_text = render_sdk_generated_ts(sdk_payload)
    errors.extend(
        sync_targets(
            contract,
            expected_routes,
            vectors_bytes,
            sdk_contract_text,
            sdk_generated_text,
            args.write,
        )
    )
    errors.extend(check_rust_sources(contract))
    errors.extend(check_sdk_constants(contract))

    if errors:
        for error in errors:
            print(f"ERROR {error}", file=sys.stderr)
        return 1
    if args.write:
        print(
            "OK 已按契约单源重生成 routes fixture、SDK 契约镜像/生成常量与兄弟仓库 fixture"
        )
    else:
        print("OK 客户端访问契约单源校验通过（Rust / SDK / Tjg）")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
