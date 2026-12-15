#!/usr/bin/env bash
# ARCH-04 归档/恢复脚本共享工具：sha256 计算与 S3 SigV4（GET 对象 / 列举对象）。
# 由 scripts/ops/archive_restore_drill.sh、archive_restore_into_public.sh 与
# archive_observation.sh source。

require_sha256_tool() {
    if ! command -v shasum >/dev/null 2>&1 && ! command -v sha256sum >/dev/null 2>&1; then
        echo "未找到 shasum / sha256sum" >&2
        exit 2
    fi
}

sha256_of() {
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "${1}" | awk '{print $1}'
    else
        sha256sum "${1}" | awk '{print $1}'
    fi
}

s3_fetch_object() {
    local object_key="${1}"
    local output_path="${2}"
    S3_BUCKET="${S3_BUCKET}" S3_PREFIX="${S3_PREFIX}" S3_ENDPOINT="${S3_ENDPOINT}" \
        S3_REGION="${S3_REGION}" S3_FORCE_PATH_STYLE="${S3_FORCE_PATH_STYLE}" \
        ARCHIVE_OBJECT_KEY="${object_key}" ARCHIVE_OUTPUT_PATH="${output_path}" \
        python3 - <<'PY'
import hashlib
import hmac
import ipaddress
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone


def first_env(*names):
    for name in names:
        value = os.environ.get(name, "").strip()
        if value:
            return value
    return ""


bucket = os.environ.get("S3_BUCKET", "").strip()
prefix = os.environ.get("S3_PREFIX", "").strip().strip("/")
region = os.environ.get("S3_REGION", "").strip() or "us-east-1"
raw_endpoint = os.environ.get("S3_ENDPOINT", "").strip()
force_path_style = os.environ.get("S3_FORCE_PATH_STYLE", "0") == "1"
object_key = os.environ.get("ARCHIVE_OBJECT_KEY", "")
output_path = os.environ.get("ARCHIVE_OUTPUT_PATH", "")

access_key = first_env("AWS_ACCESS_KEY_ID", "MINIO_ROOT_USER", "MINIO_ACCESS_KEY")
secret_key = first_env("AWS_SECRET_ACCESS_KEY", "MINIO_ROOT_PASSWORD", "MINIO_SECRET_KEY")
session_token = first_env("AWS_SESSION_TOKEN")
if not access_key or not secret_key:
    sys.exit("S3 凭据缺失：请设置 AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY 或 MINIO_ROOT_USER/MINIO_ROOT_PASSWORD")
if not bucket:
    sys.exit("S3 bucket 不能为空")

key = f"{prefix}/{object_key}" if prefix else object_key
key_segments = key.split("/")
if any(segment in ("", ".", "..") for segment in key_segments):
    sys.exit(f"归档对象 key 不合法：{key}")

if not raw_endpoint:
    domain = "amazonaws.com.cn" if region.startswith("cn-") else "amazonaws.com"
    scheme = "https"
    if force_path_style:
        authority = f"s3.{region}.{domain}"
        base_path = f"/{bucket}"
    else:
        authority = f"{bucket}.s3.{region}.{domain}"
        base_path = ""
else:
    parsed = urllib.parse.urlsplit(raw_endpoint)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        sys.exit(f"S3 endpoint 不合法：{raw_endpoint}")
    scheme = parsed.scheme
    hostname = parsed.hostname
    port_suffix = f":{parsed.port}" if parsed.port else ""
    base = parsed.path.rstrip("/")
    is_ip = False
    try:
        ipaddress.ip_address(hostname)
        is_ip = True
    except ValueError:
        pass
    if force_path_style:
        authority = f"{hostname}{port_suffix}"
        base_path = f"{base}/{bucket}"
    else:
        if is_ip:
            sys.exit("S3 endpoint 为 IP 时必须使用 --s3-force-path-style")
        authority = f"{bucket}.{hostname}{port_suffix}"
        base_path = base

encoded_key = "/".join(urllib.parse.quote(segment, safe="-_.~") for segment in key_segments)
canonical_uri = f"{base_path}/{encoded_key}" if base_path else f"/{encoded_key}"
url = f"{scheme}://{authority}{canonical_uri}"

now = datetime.now(timezone.utc)
amz_date = now.strftime("%Y%m%dT%H%M%SZ")
date_stamp = now.strftime("%Y%m%d")
payload_hash = hashlib.sha256(b"").hexdigest()

headers = {
    "host": authority,
    "x-amz-content-sha256": payload_hash,
    "x-amz-date": amz_date,
}
if session_token:
    headers["x-amz-security-token"] = session_token
signed_header_names = sorted(headers)
canonical_headers = "".join(f"{name}:{headers[name]}\n" for name in signed_header_names)
signed_headers = ";".join(signed_header_names)

canonical_request = "\n".join(
    ["GET", canonical_uri, "", canonical_headers, signed_headers, payload_hash]
)
scope = f"{date_stamp}/{region}/s3/aws4_request"
string_to_sign = "\n".join(
    [
        "AWS4-HMAC-SHA256",
        amz_date,
        scope,
        hashlib.sha256(canonical_request.encode("utf-8")).hexdigest(),
    ]
)


def signing_key():
    key_bytes = ("AWS4" + secret_key).encode("utf-8")
    for part in (date_stamp, region, "s3", "aws4_request"):
        key_bytes = hmac.new(key_bytes, part.encode("utf-8"), hashlib.sha256).digest()
    return key_bytes


signature = hmac.new(signing_key(), string_to_sign.encode("utf-8"), hashlib.sha256).hexdigest()
request_headers = {
    "Authorization": (
        f"AWS4-HMAC-SHA256 Credential={access_key}/{scope}, "
        f"SignedHeaders={signed_headers}, Signature={signature}"
    ),
    "x-amz-content-sha256": payload_hash,
    "x-amz-date": amz_date,
}
if session_token:
    request_headers["x-amz-security-token"] = session_token

request = urllib.request.Request(url, headers=request_headers, method="GET")
try:
    with urllib.request.urlopen(request, timeout=30) as response:
        data = response.read()
except urllib.error.HTTPError as error:
    body = error.read(200).decode("utf-8", "replace")
    sys.exit(f"S3 GET 失败：HTTP {error.code} {body}")
except Exception as error:  # noqa: BLE001 - operator-facing drill error
    sys.exit(f"S3 GET 失败：{error}")

with open(output_path, "wb") as output:
    output.write(data)
PY
}

# 列举 S3 归档前缀下全部对象并输出 "count|bytes"（ListObjectsV2，SigV4）。
# 观测脚本用它在不下载对象的前提下统计桶内归档对象数量与总体积。
s3_sum_objects() {
    S3_BUCKET="${S3_BUCKET}" S3_PREFIX="${S3_PREFIX}" S3_ENDPOINT="${S3_ENDPOINT}" \
        S3_REGION="${S3_REGION}" S3_FORCE_PATH_STYLE="${S3_FORCE_PATH_STYLE}" \
        python3 - <<'PY'
import hashlib
import hmac
import ipaddress
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from datetime import datetime, timezone


def first_env(*names):
    for name in names:
        value = os.environ.get(name, "").strip()
        if value:
            return value
    return ""


bucket = os.environ.get("S3_BUCKET", "").strip()
prefix = os.environ.get("S3_PREFIX", "").strip().strip("/")
region = os.environ.get("S3_REGION", "").strip() or "us-east-1"
raw_endpoint = os.environ.get("S3_ENDPOINT", "").strip()
force_path_style = os.environ.get("S3_FORCE_PATH_STYLE", "0") == "1"

access_key = first_env("AWS_ACCESS_KEY_ID", "MINIO_ROOT_USER", "MINIO_ACCESS_KEY")
secret_key = first_env("AWS_SECRET_ACCESS_KEY", "MINIO_ROOT_PASSWORD", "MINIO_SECRET_KEY")
session_token = first_env("AWS_SESSION_TOKEN")
if not access_key or not secret_key:
    sys.exit("S3 凭据缺失：请设置 AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY 或 MINIO_ROOT_USER/MINIO_ROOT_PASSWORD")
if not bucket:
    sys.exit("S3 bucket 不能为空")

if not raw_endpoint:
    domain = "amazonaws.com.cn" if region.startswith("cn-") else "amazonaws.com"
    scheme = "https"
    if force_path_style:
        authority = f"s3.{region}.{domain}"
        base_path = f"/{bucket}"
    else:
        authority = f"{bucket}.s3.{region}.{domain}"
        base_path = ""
else:
    parsed = urllib.parse.urlsplit(raw_endpoint)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        sys.exit(f"S3 endpoint 不合法：{raw_endpoint}")
    scheme = parsed.scheme
    hostname = parsed.hostname
    port_suffix = f":{parsed.port}" if parsed.port else ""
    base = parsed.path.rstrip("/")
    is_ip = False
    try:
        ipaddress.ip_address(hostname)
        is_ip = True
    except ValueError:
        pass
    if force_path_style:
        authority = f"{hostname}{port_suffix}"
        base_path = f"{base}/{bucket}"
    else:
        if is_ip:
            sys.exit("S3 endpoint 为 IP 时必须使用 --s3-force-path-style")
        authority = f"{bucket}.{hostname}{port_suffix}"
        base_path = base

list_prefix = f"{prefix}/" if prefix else ""
canonical_uri = base_path if base_path else "/"
payload_hash = hashlib.sha256(b"").hexdigest()
count = 0
total_bytes = 0
continuation_token = ""

while True:
    params = {"list-type": "2"}
    if list_prefix:
        params["prefix"] = list_prefix
    if continuation_token:
        params["continuation-token"] = continuation_token
    canonical_query = "&".join(
        f"{urllib.parse.quote(key, safe='-_.~')}={urllib.parse.quote(value, safe='-_.~')}"
        for key, value in sorted(params.items())
    )

    now = datetime.now(timezone.utc)
    amz_date = now.strftime("%Y%m%dT%H%M%SZ")
    date_stamp = now.strftime("%Y%m%d")
    headers = {
        "host": authority,
        "x-amz-content-sha256": payload_hash,
        "x-amz-date": amz_date,
    }
    if session_token:
        headers["x-amz-security-token"] = session_token
    signed_header_names = sorted(headers)
    canonical_headers = "".join(f"{name}:{headers[name]}\n" for name in signed_header_names)
    signed_headers = ";".join(signed_header_names)

    canonical_request = "\n".join(
        ["GET", canonical_uri, canonical_query, canonical_headers, signed_headers, payload_hash]
    )
    scope = f"{date_stamp}/{region}/s3/aws4_request"
    string_to_sign = "\n".join(
        [
            "AWS4-HMAC-SHA256",
            amz_date,
            scope,
            hashlib.sha256(canonical_request.encode("utf-8")).hexdigest(),
        ]
    )

    key_bytes = ("AWS4" + secret_key).encode("utf-8")
    for part in (date_stamp, region, "s3", "aws4_request"):
        key_bytes = hmac.new(key_bytes, part.encode("utf-8"), hashlib.sha256).digest()
    signature = hmac.new(key_bytes, string_to_sign.encode("utf-8"), hashlib.sha256).hexdigest()

    request_headers = {
        "Authorization": (
            f"AWS4-HMAC-SHA256 Credential={access_key}/{scope}, "
            f"SignedHeaders={signed_headers}, Signature={signature}"
        ),
        "x-amz-content-sha256": payload_hash,
        "x-amz-date": amz_date,
    }
    if session_token:
        request_headers["x-amz-security-token"] = session_token

    url = f"{scheme}://{authority}{canonical_uri}?{canonical_query}"
    request = urllib.request.Request(url, headers=request_headers, method="GET")
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            data = response.read()
    except urllib.error.HTTPError as error:
        body = error.read(200).decode("utf-8", "replace")
        sys.exit(f"S3 列举失败：HTTP {error.code} {body}")
    except Exception as error:  # noqa: BLE001 - operator-facing inspection error
        sys.exit(f"S3 列举失败：{error}")

    try:
        root = ET.fromstring(data)
    except ET.ParseError as error:
        sys.exit(f"S3 列举响应解析失败：{error}")

    is_truncated = False
    next_token = ""
    for elem in root:
        tag = elem.tag.rsplit("}", 1)[-1]
        if tag == "Contents":
            count += 1
            for child in elem:
                if child.tag.rsplit("}", 1)[-1] == "Size":
                    try:
                        total_bytes += int(child.text or "0")
                    except ValueError:
                        sys.exit(f"S3 响应里的 Size 非整数：{child.text}")
        elif tag == "IsTruncated":
            is_truncated = (elem.text or "").strip().lower() == "true"
        elif tag == "NextContinuationToken":
            next_token = elem.text or ""

    if not is_truncated:
        break
    if not next_token:
        sys.exit("S3 列举响应 IsTruncated=true 但缺少 NextContinuationToken")
    continuation_token = next_token

print(f"{count}|{total_bytes}")
PY
}
