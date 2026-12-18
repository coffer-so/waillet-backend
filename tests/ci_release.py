"""Offline checks for the exact Python delivered to the isolated release job."""
from contextlib import redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import tempfile
import textwrap
import unittest
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit


WORKFLOW = (Path(__file__).resolve().parents[1] / ".github/workflows/deploy.yml").read_text()
DELIVER = textwrap.dedent(WORKFLOW.split("python3 -I - <<'PY'\n", 1)[1].split("\n          PY\n", 1)[0])
ENDPOINT = "https://waillet-be.coffer.so/_waillet/deploy"
SHA = "a" * 40


class Delivery(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.archive = Path(directory.name) / "delivery/release.tar.gz"
        self.archive.parent.mkdir()
        self.archive.write_bytes(b"fixture bundle")
        self.env = dict(RUNNER_TEMP=directory.name,
                        GITHUB_SHA=SHA, GH_TOKEN="read-canary",
                        ACTIONS_ID_TOKEN_REQUEST_URL="https://issuer.invalid/token?key=1",
                        ACTIONS_ID_TOKEN_REQUEST_TOKEN="issuer-canary",
                        EXPECTED_DIGEST=hashlib.sha256(self.archive.read_bytes()).hexdigest())

    def run_delivery(self, *, current=SHA, token="identity-canary", status=200, result=None,
                     error=None, expected_calls=3):
        calls = []

        def send(req, timeout):
            calls.append(req)
            if len(calls) == 1:
                self.assertEqual(req.full_url, "https://api.github.com/repos/coffer-so/waillet-backend/git/ref/heads/main")
                self.assertEqual(req.get_header("Authorization"), "Bearer read-canary")
                payload = {"object": {"sha": current}}
            elif len(calls) == 2:
                self.assertEqual(req.get_header("Authorization"), "Bearer issuer-canary")
                self.assertEqual(parse_qs(urlsplit(req.full_url).query),
                                 {"key": ["1"], "audience": [ENDPOINT + "#sha256:" + self.env["EXPECTED_DIGEST"]]})
                payload = {"value": token}
            else:
                self.assertEqual(req.full_url, ENDPOINT)
                self.assertEqual(req.get_method(), "POST")
                self.assertEqual(timeout, 160)
                self.assertEqual(req.get_header("Content-type"), "application/gzip")
                self.assertEqual(req.get_header("Authorization"), "Bearer identity-canary")
                self.assertEqual(req.data, self.archive.read_bytes())
                if status >= 300:
                    raise HTTPError(ENDPOINT, status, "response-canary", {}, io.BytesIO())
                payload = result if result is not None else {"sha": SHA, "status": "deployed"}
            res = io.BytesIO(json.dumps(payload).encode())
            res.status = status if len(calls) == 3 else 200
            return res

        output = io.StringIO()
        with patch.dict(os.environ, self.env, clear=True), redirect_stdout(output), \
                patch("urllib.request.OpenerDirector.open", side_effect=send):
            if error:
                with self.assertRaisesRegex(SystemExit, error) as raised:
                    exec(DELIVER, {})
                self.assertNotIn("canary", str(raised.exception))
            else:
                exec(DELIVER, {})
                self.assertIn(SHA, output.getvalue())
        self.assertNotIn("canary", output.getvalue())
        self.assertEqual(len(calls), expected_calls)

    def test_delivery_binds_exact_archive_and_checks_confirmation(self):
        self.run_delivery()
        for result in [{"sha": SHA, "status": "pending"}, {"sha": "other", "status": "deployed"}]:
            self.run_delivery(result=result, error="Deployment was not confirmed")
        self.run_delivery(status=202, error="Unexpected status")
        for code in (302, 401, 503):
            self.run_delivery(status=code, error=f"failed .*{code}")

    def test_rejects_stale_untrusted_or_mismatched_release(self):
        self.run_delivery(current="newer", error="Superseded", expected_calls=1)
        self.run_delivery(token="bad token", error="Invalid deployment identity", expected_calls=2)
        self.archive.write_bytes(b"different")
        self.run_delivery(error="digest mismatch", expected_calls=0)
        self.archive.unlink()
        self.run_delivery(error="Invalid release file", expected_calls=0)
        self.archive.touch()
        self.run_delivery(error="Invalid release file", expected_calls=0)
        with self.archive.open("wb") as file:
            file.truncate(48 * 1024 * 1024 + 1)
        self.run_delivery(error="Invalid release file", expected_calls=0)

    def test_no_identity_in_build_or_source_checkout_in_deploy(self):
        build, deploy = WORKFLOW.split("\n  deploy:\n")
        self.assertNotIn("id-token", build)
        self.assertIn("persist-credentials: false", build)
        self.assertIn("github.ref == 'refs/heads/main'", deploy)
        self.assertIn("github.event_name == 'push'", deploy)
        self.assertIn("id-token: write", deploy)
        self.assertNotIn("actions/checkout", deploy)
        self.assertNotIn("secrets.", WORKFLOW)
        local = "./.github/workflows/dependency-security.yml"
        self.assertIn("uses: " + local + "\n", build)
        self.assertIn("needs: [build, dependencies]", deploy)
        deps = (Path(__file__).resolve().parents[1] / local).read_text()
        self.assertNotIn("id-token", deps)
        self.assertNotIn("secrets.", deps)
        for workflow in (WORKFLOW, deps):
            for action in workflow.split("uses: ")[1:]:
                if workflow == WORKFLOW and action.startswith(local + "\n"):
                    continue
                self.assertRegex(action, r"^actions/[a-z-]+@[0-9a-f]{40} ")


if __name__ == "__main__":
    unittest.main()
