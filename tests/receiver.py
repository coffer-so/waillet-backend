"""Offline deployment authentication checks with ephemeral, local RSA keys."""

from base64 import urlsafe_b64encode
from contextlib import redirect_stderr, redirect_stdout
import gzip
import hashlib
import io
import json
import subprocess
import time
import unittest
from unittest.mock import Mock, patch

import jwt
from cryptography.hazmat.primitives.asymmetric import rsa

from deploy import receiver


HOST = "waillet-be.coffer.so"
PATH = "/_waillet/deploy"
REPO = "coffer-so/waillet-backend"
REF = "refs/heads/main"
SHA = "a" * 40
WORKFLOW = f"{REPO}/.github/workflows/deploy.yml@{REF}"
ARCHIVE = gzip.compress(b"test release only")
AUD = f"https://{HOST}{PATH}#sha256:" + hashlib.sha256(ARCHIVE).hexdigest()


class Receiver(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        cls.jwk = dict(json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(cls.key.public_key())),
                       kid="signer", use="sig", alg="RS256")

    def setUp(self):
        now = int(time.time())
        self.claims = dict(
            iss="https://token.actions.githubusercontent.com", aud=AUD,
            iat=now - 1, nbf=now - 600, exp=now + 299, jti="unique-token",
            sub=f"repo:{REPO}:ref:{REF}", repository=REPO, repository_owner="coffer-so",
            repository_id="21", repository_owner_id="42", repository_visibility="private",
            ref=REF, ref_type="branch", sha=SHA, workflow_ref=WORKFLOW, workflow_sha=SHA,
            event_name="push", runner_environment="github-hosted",
            run_id="123456789012", run_number="8", run_attempt="1",
        )
        self.activate = self.mock_dependency("subprocess.run")
        self.activate.return_value.returncode = 0
        self.https = self.mock_dependency("HTTPSConnection")
        self.client = self.https.return_value
        self.keys([self.jwk])
        receiver._keys.cache_clear()
        self.addCleanup(receiver._keys.cache_clear)

    def mock_dependency(self, target):
        mocked = patch("deploy.receiver." + target)
        self.addCleanup(mocked.stop)
        return mocked.start()

    def keys(self, keys, status=200):
        response = io.BytesIO(json.dumps({"keys": keys}).encode())
        response.status = status
        self.client.getresponse.return_value = response

    def sign(self, *, claims=None, headers=None, key=None, **changes):
        return jwt.encode(dict(self.claims if claims is None else claims, **changes),
                          key or self.key, algorithm="RS256",
                          headers=dict({"kid": "signer"}, **(headers or {})))

    def request(self, status, token=None, body=ARCHIVE, **changes):
        token = token or self.sign()
        env = dict(HTTP_HOST=HOST, PATH_INFO=PATH, REQUEST_METHOD="POST",
                   CONTENT_TYPE="application/gzip", CONTENT_LENGTH=str(len(body)),
                   HTTP_AUTHORIZATION="Bearer " + token)
        env["wsgi.input"] = io.BytesIO(body)
        env.update(changes)
        start = Mock()
        output = io.StringIO()
        with redirect_stdout(output), redirect_stderr(output):
            data = b"".join(receiver.application(env, start))
        self.assertEqual(output.getvalue(), "")
        start.assert_called_once()
        code, headers = start.call_args.args
        self.assertEqual(int(code.split()[0]), status)
        self.assertEqual(dict(headers), {"Content-Type": "application/json",
                                         "Cache-Control": "no-store", "Content-Length": str(len(data))})
        expected = {"status": "deployed", "sha": SHA} if status == 200 else {"status": "rejected"}
        self.assertEqual(json.loads(data), expected)
        if status in (200, 503):
            self.activate.assert_called_once_with(
                ["/usr/bin/sudo", "-n", "/opt/waillet/deploy/activate"],
                input=token.encode() + b"\n" + body, timeout=140,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
        else:
            self.activate.assert_not_called()
        self.activate.reset_mock()

    def test_exact_delivery_and_verifier_contract(self):
        token = self.sign(headers={"x5t": "fixture"})
        self.assertEqual(receiver.verify(token, ARCHIVE), self.claims)
        self.request(200, token)
        self.request(200, self.sign(event_name="workflow_dispatch", job_workflow_ref=WORKFLOW,
                                    job_workflow_sha=SHA,
                                    sub="repo:coffer-so@42/waillet-backend@21:ref:refs/heads/main"))
        self.https.assert_called_once_with("token.actions.githubusercontent.com", timeout=5)
        self.client.request.assert_called_once_with("GET", "/.well-known/jwks")
        self.client.close.assert_called_once()

    def test_invalid_claims_fail_before_fetch(self):
        now = int(time.time())
        mutations = {
            "iss": ["https://token.actions.githubusercontent.com.evil", "https://token.actions"],
            "aud": [[AUD], [AUD, "other"], AUD.replace(HOST, "example.invalid")],
            "sub": ["repo:coffer-so@42/waillet-backend@22:ref:refs/heads/main", "repo:other"],
            "repository": ["coffer-so/fork"], "repository_owner": ["other"],
            "repository_visibility": ["public", "internal"], "runner_environment": ["self-hosted"],
            "ref_type": ["tag"], "ref": ["refs/heads/dev"], "event_name": ["pull_request", "schedule"],
            "sha": ["a" * 39, "A" * 40, "a" * 40 + "\n"], "workflow_sha": ["b" * 40],
            "workflow_ref": [WORKFLOW.replace("deploy", "ci")], "job_workflow_ref": ["other"],
            "job_workflow_sha": ["b" * 40], "jti": ["", "\n"],
            "iat": [now - 301, now + 30, "0", True], "exp": [now - 1, str(now + 12)],
            "nbf": [now + 90, False],
        }
        for field in ("run_id", "run_attempt", "run_number", "repository_id", "repository_owner_id"):
            mutations[field] = [0, "0", "012", "1\n", "９", "9" * 21]
        for field, values in mutations.items():
            for value in values:
                with self.subTest(field=field, value=value):
                    self.request(401, self.sign(**{field: value}))
        for field in self.claims.keys() - {"nbf"}:
            with self.subTest(missing=field):
                self.request(401, self.sign(claims={k: v for k, v in self.claims.items() if k != field}))
        self.https.assert_not_called()

    def test_token_shape_and_archive_binding(self):
        token = self.sign()
        header, payload, signature = token.split(".")
        duplicate = urlsafe_b64encode(b'{"kid":"a","kid":"signer"}').rstrip(b"=").decode()
        invalid = [
            token + "\n", token + "=", token.replace(".", "..", 1), token + "a" * 16384,
            "a.b.c", "ab.cd.ef", f"{header}.{payload}.YWJj", f"{duplicate}.{payload}.{signature}",
            jwt.encode(self.claims, None, algorithm="none"),
            jwt.encode(self.claims, b"fixture" * 6, algorithm="HS256"),
            self.sign(headers={"jku": "https://example.invalid"}), self.sign(headers={"typ": "other"}),
            self.sign(headers={"kid": "bad/key"}), self.sign(headers={"crit": ["b64"]}),
        ]
        for index, value in enumerate(invalid):
            with self.subTest(index=index):
                self.request(401, value)
        self.request(401, token, body=gzip.compress(b"different release"))
        self.request(401, token, body=b"plain text")
        with patch.object(receiver, "MAX_ARCHIVE", len(ARCHIVE) - 1):
            with self.assertRaises(ValueError):
                receiver.verify(token, ARCHIVE)
        self.https.assert_not_called()

    def test_request_envelope_and_disconnect(self):
        broken = Mock()
        broken.read.side_effect = OSError("private-canary")
        for code, changes in (
            (404, {"HTTP_HOST": "other"}), (404, {"PATH_INFO": "/other"}),
            (404, {"QUERY_STRING": "extra"}), (405, {"REQUEST_METHOD": "GET"}),
            (415, {"CONTENT_TYPE": "text/plain"}), (415, {"HTTP_CONTENT_ENCODING": "gzip"}),
            (400, {"HTTP_TRANSFER_ENCODING": "chunked"}), (400, {"CONTENT_LENGTH": ""}),
            (400, {"CONTENT_LENGTH": "-1"}), (400, {"CONTENT_LENGTH": "0"}),
            (400, {"CONTENT_LENGTH": "1" * 300}), (400, {"CONTENT_LENGTH": str(48 * 1024 * 1024)}),
            (413, {"CONTENT_LENGTH": str(48 * 1024 * 1024 + 1)}), (400, {"wsgi.input": broken}),
            (401, {"HTTP_AUTHORIZATION": "Bearer "}), (401, {"HTTP_AUTHORIZATION": "Basic x"}),
        ):
            with self.subTest(status=code, headers=changes.keys()):
                self.request(code, **changes)
        self.https.assert_not_called()

    def test_forgery_unknown_key_and_rotation(self):
        other = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        with patch.object(receiver.time, "monotonic", return_value=31) as clock:
            self.request(401, self.sign(key=other))
            rotated = self.sign(headers={"kid": "next"})
            self.request(401, rotated)
            self.https.assert_called_once()
            self.keys([dict(self.jwk, kid="next")])
            clock.return_value += 30
            self.request(200, rotated)
            self.assertEqual(self.https.call_count, 2)

    def test_key_fetch_fails_closed(self):
        for status in (301, 404, 500):
            self.keys([self.jwk], status=status)
            self.request(401)
        self.keys([dict(self.jwk, excess="x" * receiver.MAX_JWKS)])
        self.request(401)
        self.client.getresponse.side_effect = TimeoutError("private-canary")
        self.request(401)
        self.client.getresponse.side_effect = None
        weak = Mock(key_size=1024)
        self.keys([self.jwk])
        with patch.object(jwt.algorithms.RSAAlgorithm, "from_jwk", return_value=weak):
            self.request(401)
        for keys in ([], [self.jwk, self.jwk], [dict(self.jwk, alg="HS256")],
                     [dict(self.jwk, use="enc")], [dict(self.jwk, kty="oct")]):
            receiver._keys.cache_clear()
            self.keys(keys)
            self.request(401)

    def test_activation_failure_stays_private(self):
        self.activate.return_value.returncode = 1
        self.request(503)
        self.activate.side_effect = subprocess.TimeoutExpired("private-canary", 140)
        self.request(503)
        self.activate.side_effect = FileNotFoundError("private-canary")
        self.request(503)
