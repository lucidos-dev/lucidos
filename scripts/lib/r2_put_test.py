#!/usr/bin/env python3
"""Unit tests for Cloudflare R2 SigV4 PUT signing."""

import datetime
import hashlib
import unittest

import r2_put


class R2PutTest(unittest.TestCase):
    def test_builds_deterministic_sigv4_put_headers(self) -> None:
        now = datetime.datetime(2026, 12, 5, 12, 0, 0, tzinfo=datetime.timezone.utc)
        body = b'{"schema":1}'
        url, headers = r2_put.build_put_request(
            account_id="acct123",
            bucket="lucidos-updates-agents",
            object_key="verdicts.json",
            body=body,
            content_type="application/json; charset=utf-8",
            access_key_id="AKIDEXAMPLE",
            secret_access_key="SECRETEXAMPLE",
            now=now,
        )
        self.assertEqual(
            url,
            "https://acct123.r2.cloudflarestorage.com/lucidos-updates-agents/verdicts.json",
        )
        self.assertEqual(headers["x-amz-date"], "20261205T120000Z")
        self.assertEqual(headers["x-amz-content-sha256"], hashlib.sha256(body).hexdigest())
        self.assertIn("Credential=AKIDEXAMPLE/20261205/auto/s3/aws4_request", headers["Authorization"])
        self.assertIn(
            "SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date",
            headers["Authorization"],
        )

    def test_refuses_traversal_or_leading_slash_object_keys(self) -> None:
        for bad_key in ["/verdicts.json", "../other.json", "a/../b"]:
            with self.assertRaises(ValueError):
                r2_put.build_put_request(
                    account_id="acct123",
                    bucket="lucidos-updates-agents",
                    object_key=bad_key,
                    body=b"{}",
                    content_type="application/json",
                    access_key_id="k",
                    secret_access_key="s",
                )


if __name__ == "__main__":
    unittest.main()
