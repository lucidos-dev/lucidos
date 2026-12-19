#!/usr/bin/env python3
"""Upload one object to Cloudflare R2 over S3-compatible SigV4 HTTPS PUT."""

import argparse
import datetime
import hashlib
import hmac
import os
import pathlib
import sys
import urllib.error
import urllib.parse
import urllib.request


def sign(key: bytes, message: str) -> bytes:
    return hmac.new(key, message.encode("utf-8"), hashlib.sha256).digest()


def signing_key(secret_key: str, date_stamp: str, region: str, service: str) -> bytes:
    k_date = sign(("AWS4" + secret_key).encode("utf-8"), date_stamp)
    k_region = sign(k_date, region)
    k_service = sign(k_region, service)
    return sign(k_service, "aws4_request")


def build_put_request(
    account_id: str,
    bucket: str,
    object_key: str,
    body: bytes,
    content_type: str,
    access_key_id: str,
    secret_access_key: str,
    now: datetime.datetime | None = None,
) -> tuple[str, dict[str, str]]:
    if now is None:
        now = datetime.datetime.now(datetime.timezone.utc)
    if not account_id or not bucket or not object_key:
        raise ValueError("account_id, bucket, and object_key are required")
    if "/" in bucket or ".." in object_key.split("/") or object_key.startswith("/"):
        raise ValueError("invalid bucket or object_key")

    host = f"{account_id}.r2.cloudflarestorage.com"
    encoded_key = urllib.parse.quote(object_key, safe="/-_.~")
    canonical_uri = f"/{urllib.parse.quote(bucket, safe='-_.~')}/{encoded_key}"
    url = f"https://{host}{canonical_uri}"

    amz_date = now.strftime("%Y%m%dT%H%M%SZ")
    date_stamp = now.strftime("%Y%m%d")
    region = "auto"
    service = "s3"
    payload_hash = hashlib.sha256(body).hexdigest()

    canonical_headers = (
        f"content-type:{content_type}\n"
        f"host:{host}\n"
        f"x-amz-content-sha256:{payload_hash}\n"
        f"x-amz-date:{amz_date}\n"
    )
    signed_headers = "content-type;host;x-amz-content-sha256;x-amz-date"
    canonical_request = "\n".join(
        [
            "PUT",
            canonical_uri,
            "",
            canonical_headers,
            signed_headers,
            payload_hash,
        ]
    )

    credential_scope = f"{date_stamp}/{region}/{service}/aws4_request"
    string_to_sign = "\n".join(
        [
            "AWS4-HMAC-SHA256",
            amz_date,
            credential_scope,
            hashlib.sha256(canonical_request.encode("utf-8")).hexdigest(),
        ]
    )
    key = signing_key(secret_access_key, date_stamp, region, service)
    signature = hmac.new(key, string_to_sign.encode("utf-8"), hashlib.sha256).hexdigest()

    authorization = (
        f"AWS4-HMAC-SHA256 Credential={access_key_id}/{credential_scope}, "
        f"SignedHeaders={signed_headers}, Signature={signature}"
    )
    headers = {
        "Authorization": authorization,
        "Content-Type": content_type,
        "Content-Length": str(len(body)),
        "x-amz-content-sha256": payload_hash,
        "x-amz-date": amz_date,
    }
    return url, headers


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--bucket", required=True)
    parser.add_argument("--key", required=True)
    parser.add_argument("--file", required=True)
    parser.add_argument("--content-type", required=True)
    args = parser.parse_args()

    account_id = os.environ.get("R2_ACCOUNT_ID", "").strip()
    access_key_id = os.environ.get("R2_ACCESS_KEY_ID", "").strip()
    secret_access_key = os.environ.get("R2_SECRET_ACCESS_KEY", "").strip()
    if not account_id or not access_key_id or not secret_access_key:
        print(
            "ERROR: R2_ACCOUNT_ID, R2_ACCESS_KEY_ID, and R2_SECRET_ACCESS_KEY must be set",
            file=sys.stderr,
        )
        return 1

    body = pathlib.Path(args.file).read_bytes()
    url, headers = build_put_request(
        account_id=account_id,
        bucket=args.bucket,
        object_key=args.key,
        body=body,
        content_type=args.content_type,
        access_key_id=access_key_id,
        secret_access_key=secret_access_key,
    )
    request = urllib.request.Request(url, data=body, headers=headers, method="PUT")
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            if response.status not in (200, 201, 204):
                print(f"ERROR: R2 upload returned HTTP {response.status}", file=sys.stderr)
                return 1
    except urllib.error.HTTPError as error:
        detail = error.read().decode("utf-8", errors="replace").strip()
        print(f"ERROR: R2 upload failed ({error.code}): {detail}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
