"""Offline checks for Ubuntu ingress. Set NGINX_BIN to also exercise a local TLS proxy."""
from contextlib import contextmanager
import http.client
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import re
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import unittest

EDGE = Path(__file__).resolve().parents[1] / "deploy/edge"
sys.path.insert(0, str(EDGE))
from render import render  # noqa: E402

HOST = "api.example.org"


class EdgeConfig(unittest.TestCase):
    def test_strict_hostnames(self):
        for host in ("", "evil", "127.0.0.1", "localhost.", "a.co\nreturn 200;", "x/y.co",
                     "-invalid.example", "a..org", "a-.org", "a" * 64 + ".com", "a." * 130 + "com"):
            with self.subTest(host=host), self.assertRaises(ValueError):
                render(host)
        for host in (HOST, "abc-def.a-1.io"):
            self.assertIn(f"server_name {host};", render(host))

    def test_acme_bootstrap_never_proxies(self):
        config = render(HOST)
        self.assertIn("/.well-known/acme-challenge/", config)
        self.assertNotIn("proxy_pass", config)
        self.assertNotIn("443", config)
        self.assertIn("return 404;", config)

    def test_remote_peer_and_header_allowlist(self):
        config = render(HOST, tls=True)
        networks = (EDGE / "cloudflare.txt").read_text().splitlines()
        self.assertEqual(re.findall(r"set_real_ip_from ([^;]+);", config), networks)
        self.assertIn("real_ip_header CF-Connecting-IP;", config)
        self.assertIn("proxy_pass_request_headers off;", config)
        self.assertIn("proxy_set_header X-Real-IP $remote_addr;", config)
        self.assertNotIn("X-Forwarded-For", config)
        self.assertNotIn("9090", config)
        self.assertIn("ssl_reject_handshake on;", config)
        self.assertNotIn("@HOST@", config)
        self.assertNotIn("@CLOUDFLARE@", config)
        self.assertNotIn("$request_uri", config.split("log_format", 1)[1].split(";", 1)[0])
        for file in ("install.sh", "reload-nginx.sh"):
            subprocess.run(["bash", "-n", EDGE / file], check=True)

    def test_installer_order_and_renewal(self):
        script = (EDGE / "install.sh").read_text()
        self.assertLess(script.index('publish "$work/http"'), script.index("certbot certonly"))
        self.assertLess(script.index("certbot certonly"), script.rindex('publish "$work/tls"'))
        reload = script.split('if [[ ${2:-} == --reload ]]; then', 1)[1].split('fi\n', 1)[0]
        self.assertIn('ssl_certificate /etc/letsencrypt/live/$host/fullchain.pem;', reload)
        self.assertIn('publish "$work/tls"', reload)
        self.assertIn('exit 0', reload)
        self.assertLess(script.index('== --reload ]]; then'), script.index('ufw allow'))
        self.assertIn("certbot.timer", script)
        self.assertIn("--keep-until-expiring", script)
        self.assertIn("done < cloudflare.txt", script)
        self.assertNotIn("allow 443/tcp", script)
        self.assertNotIn("ufw reset", script)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Capture(BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.route = (self.command, self.path)
        self.server.headers = self.headers
        self.server.body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.send_response(204)
        if self.path == "/v1/coffer/faq":
            self.send_header("Access-Control-Allow-Origin", "https://coffer.so")
            self.send_header("Access-Control-Allow-Methods", "POST")
            self.send_header("Access-Control-Allow-Headers", "content-type")
            self.send_header("Set-Cookie", "fixture=sensitive-example")
            self.send_header("Cache-Control", "public")
        self.end_headers()

    do_POST = do_GET
    do_OPTIONS = do_GET

    def log_message(self, *args):
        pass


@unittest.skipUnless(os.environ.get("NGINX_BIN"), "Set NGINX_BIN for local nginx tests")
class TestOrigin(unittest.TestCase):
    @contextmanager
    def origin(self, cloudflare=False):
        with tempfile.TemporaryDirectory() as work, HTTPServer(("127.0.0.1", 0), Capture) as backend:
            root = Path(work)
            (root / "logs").mkdir()
            (root / "acme/.well-known/acme-challenge").mkdir(parents=True)
            (root / "acme/.well-known/acme-challenge/test").write_text("ok")
            subprocess.run(["openssl", "req", "-x509", "-nodes", "-newkey", "rsa:2048",
                            "-days", "1", "-subj", f"/CN={HOST}", "-addext", f"subjectAltName=DNS:{HOST}",
                            "-keyout", "privkey.pem", "-out", "fullchain.pem"],
                           cwd=work, check=True, capture_output=True)
            config = render(HOST, tls=True)
            http_port, tls_port = free_port(), free_port()
            while tls_port == http_port:
                tls_port = free_port()
            config = re.sub(r"listen \[::\].*?;", "", config)
            config = config.replace("listen 443", f"listen 127.0.0.1:{tls_port}")
            config = config.replace("listen 80", f"listen 127.0.0.1:{http_port}")
            config = config.replace("/var/log/nginx/", work + "/logs/")
            config = config.replace("/var/www/waillet-acme", work + "/acme")
            config = config.replace(f"/etc/letsencrypt/live/{HOST}/", work + "/")
            for port in (8787, 9714):
                config = config.replace(f"127.0.0.1:{port}", f"127.0.0.1:{backend.server_port}")
            if cloudflare:
                config = config.replace("127.0.0.1 1;", "127.0.0.1 0;")
                config = config.replace("real_ip_recursive off;", "real_ip_recursive off; set_real_ip_from 127.0.0.1;")
            # Ubuntu's packaged binary defaults to system paths even under -p.
            # Give this fixture its own PID, temporary directories and logs.
            setup = "daemon off; master_process off; pid nginx.pid; lock_file nginx.lock; error_log stderr; events {} http {\n"
            setup += "access_log off;\n"
            for name in ("client_body", "proxy", "fastcgi", "uwsgi", "scgi"):
                setup += f"{name}_temp_path {name}_tmp;\n"
            (root / "nginx.conf").write_text(setup + config + "\n}\n")
            command = [os.environ["NGINX_BIN"], "-e", "stderr", "-p", work + "/", "-c", str(root / "nginx.conf")]
            subprocess.run(command + ["-t"], cwd=work, check=True)
            thread = threading.Thread(target=backend.serve_forever, daemon=True)
            thread.start()
            nginx = subprocess.Popen(command, cwd=work)
            try:
                for _ in range(100):
                    try:
                        with socket.create_connection(("127.0.0.1", tls_port), timeout=1):
                            break
                    except OSError:
                        time.sleep(.025)
                ctx = ssl.create_default_context(cafile=str(root / "fullchain.pem"))

                def request(path, method="GET", headers=None, body=None, tls=True):
                    if tls:
                        client = http.client.HTTPSConnection(HOST, tls_port, timeout=3, context=ctx)
                        client._create_connection = lambda *a, **k: socket.create_connection(("127.0.0.1", tls_port), 3)
                    else:
                        client = http.client.HTTPConnection("127.0.0.1", http_port, timeout=3)
                    try:
                        client.request(method, path, headers={"Host": HOST, **(headers or {})}, body=body)
                        response = client.getresponse()
                        backend.response_headers = response.headers
                        return response.status
                    finally:
                        client.close()

                yield request, backend
            finally:
                nginx.terminate()
                nginx.wait(timeout=5)
                backend.shutdown()
                thread.join(timeout=3)
            for log in ("waillet.log", "waillet-cd.log"):
                self.assertNotIn("sensitive-example", (root / "logs" / log).read_text())

    def test_origin_routes_and_payload_limits(self):
        with self.origin() as (request, backend):
            self.assertEqual(request("/health", tls=False), 404)
            self.assertEqual(request("/.well-known/acme-challenge/test", tls=False), 200)
            self.assertEqual(request("/ready"), 204)
            self.assertEqual(request("/health", headers={"Host": "wrong.example.org"}), 421)
            self.assertEqual(request("/snapshot"), 404)
            self.assertEqual(request("/v1/wallet?sensitive-example"), 404)
            self.assertEqual(request("/v1/chat"), 403)
            headers = {"Authorization": "Bearer sensitive-example", "X-Real-IP": "198.51.100.55",
                       "X-Forwarded-For": "203.0.113.8", "CF-Connecting-IP": "203.0.113.10"}
            self.assertEqual(request("/v1/chat", "POST", headers, b"{}"), 204)
            self.assertEqual(backend.headers["X-Real-IP"], "127.0.0.1")
            self.assertEqual(backend.headers["Authorization"], "Bearer sensitive-example")
            self.assertNotIn("X-Forwarded-For", backend.headers)
            self.assertNotIn("CF-Connecting-IP", backend.headers)
            self.assertEqual(backend.body, b"{}")
            self.assertEqual(request("/v1/chat", "POST", body=b"x" * 4097), 413)
            self.assertEqual(request("/v1/unknown/reply", "POST", body=b"{}"), 404)
            upload = {"Content-Type": "application/gzip", "Authorization": "Bearer sensitive-example"}
            self.assertEqual(request("/_waillet/deploy", "POST", upload, body=b"x" * 65536), 204)
            self.assertEqual(len(backend.body), 65536)
            self.assertEqual(backend.headers["Content-Type"], "application/gzip")
            self.assertEqual(backend.headers["Authorization"], "Bearer sensitive-example")

    def test_legacy_client_hint_is_chat_only_and_strips_extension_id(self):
        with self.origin() as (request, backend):
            extension = "chrome-extension://" + "a" * 32
            for path, origin, expected in [
                ("/v1/chat", extension, "chrome"),
                ("/v1/chat", extension + ".example.org", None),
                ("/v1/chat", "https://coffer.so", None),
                ("/v1/login", extension, None),
                ("/v1/chat", "", None),
            ]:
                headers = {"Origin": origin, "X-Waillet-Client": "chrome"}
                self.assertEqual(request(path, "POST", headers, b"{}"), 204)
                self.assertEqual(backend.headers.get("X-Waillet-Client"), expected)
                self.assertNotIn("Origin", backend.headers)

    def test_public_faq_isolated_headers_and_preflight(self):
        path = "/v1/coffer/faq"
        origin = "https://coffer.so"
        with self.origin(cloudflare=True) as (request, backend):
            headers = {"CF-Connecting-IP": "2001:db8::8", "Origin": origin,
                       "Authorization": "Bearer sensitive-example", "Cookie": "secret=sensitive-example",
                       "X-Real-IP": "203.0.113.11", "X-Forwarded-For": "203.0.113.22",
                       "X-Custom": "sensitive-example"}
            preflight = dict(headers, **{"Access-Control-Request-Method": "POST",
                                        "Access-Control-Request-Headers": "content-type"})
            self.assertEqual(request(path, "OPTIONS", preflight), 204)
            self.assertEqual(backend.route, ("OPTIONS", path))
            self.assertEqual(backend.headers["Access-Control-Request-Method"], "POST")
            self.assertEqual(backend.headers["Access-Control-Request-Headers"], "content-type")
            self.assertEqual(backend.headers["Origin"], origin)
            self.assertNotIn("Authorization", backend.headers)
            self.assertNotIn("Cookie", backend.headers)
            self.assertEqual(backend.response_headers["Access-Control-Allow-Origin"], origin)
            self.assertEqual(backend.response_headers["Access-Control-Allow-Methods"], "POST")
            self.assertEqual(backend.response_headers["Access-Control-Allow-Headers"], "content-type")
            body = '{"question":"Как работает Coffer?"}'.encode()
            headers["Content-Type"] = "application/json"
            self.assertEqual(request(path, "POST", headers, body), 204)
            self.assertEqual(backend.route, ("POST", path))
            self.assertEqual(backend.body, body)
            self.assertEqual(backend.headers["Host"], HOST)
            self.assertEqual(backend.headers["Origin"], origin)
            self.assertEqual(backend.headers["X-Real-IP"], "2001:db8::8")
            self.assertEqual(backend.headers["Content-Type"], "application/json")
            for name in ("Authorization", "Cookie", "X-Forwarded-For", "CF-Connecting-IP", "X-Custom"):
                self.assertNotIn(name, backend.headers)
            self.assertNotIn("Set-Cookie", backend.response_headers)
            self.assertEqual(backend.response_headers.get_all("Cache-Control"), ["no-store"])
            self.assertEqual(request(path, "POST", {"CF-Connecting-IP": "203.0.113.1"}, b"{}"), 204)
            self.assertNotIn("Origin", backend.headers)
            self.assertEqual(request(path, "POST", {"Origin": origin}, b"{}"), 403)

    def test_only_exact_faq_route_and_methods(self):
        path = "/v1/coffer/faq"
        with self.origin() as (request, backend):
            for method in ("GET", "HEAD", "PUT", "DELETE"):
                self.assertEqual(request(path, method), 403)
            for invalid in (path + "/", path + "?sensitive-example", path + "/chat",
                            "/v1/coffer//faq", "/v1/coffer/%66aq", "/v1/coffer"):
                self.assertEqual(request(invalid, "POST"), 404)
            self.assertEqual(request(path, "POST", body=b"x" * 8193), 413)
            self.assertEqual(request(path, "POST", tls=False), 404)
            self.assertEqual(request("/v1/chat", "OPTIONS"), 403)
            self.assertFalse(hasattr(backend, "route"))

    def test_only_valid_cloudflare_visitors(self):
        with self.origin(cloudflare=True) as (request, backend):
            self.assertEqual(request("/ready"), 403)
            self.assertEqual(request("/ready", headers={"CF-Connecting-IP": "invalid"}), 403)
            self.assertEqual(request("/ready", headers={"CF-Connecting-IP": "192.0.2.52"}), 204)
            self.assertEqual(backend.headers["X-Real-IP"], "192.0.2.52")
            self.assertEqual(request("/ready", headers={"CF-Connecting-IP": "2001:db8::1"}), 204)
            self.assertEqual(backend.headers["X-Real-IP"], "2001:db8::1")


if __name__ == "__main__":
    unittest.main()
