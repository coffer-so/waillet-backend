"""Loopback WSGI endpoint and shared verifier for the Waillet activation helper."""

from base64 import urlsafe_b64decode, urlsafe_b64encode
from contextlib import closing
from functools import lru_cache
import hashlib
from http.client import HTTPSConnection
import json
import re
import subprocess
import time

import jwt


HOST = "waillet-be.coffer.so"
PATH = "/_waillet/deploy"
ENDPOINT = f"https://{HOST}{PATH}"
OIDC_HOST = "token.actions.githubusercontent.com"
ISSUER = "https://" + OIDC_HOST
OWNER = "coffer-so"
REPO = OWNER + "/waillet-backend"
REF = "refs/heads/main"
WORKFLOW = f"{REPO}/.github/workflows/deploy.yml@{REF}"
MAX_ARCHIVE = 48 * 1024 * 1024
MAX_TOKEN = 16384
MAX_JWKS = 128 * 1024


# Cache the entire key set briefly in the single worker. A made-up kid cannot
# trigger an extra download. The activation helper has its own process/cache.
@lru_cache(maxsize=1)
def _keys(window):
    with closing(HTTPSConnection(OIDC_HOST, timeout=5)) as client:
        client.request("GET", "/.well-known/jwks")
        with client.getresponse() as response:
            if response.status != 200:
                raise ValueError
            raw = response.read(MAX_JWKS + 1)
    if len(raw) > MAX_JWKS:
        raise ValueError
    return json.loads(raw)["keys"]


def _signing_key(kid):
    keys = _keys(int(time.monotonic() // 30))
    key, = [item for item in keys if item.get("kid") == kid]
    if (key.get("kty"), key.get("use"), key.get("alg")) != ("RSA", "sig", "RS256"):
        raise ValueError
    public_key = jwt.algorithms.RSAAlgorithm.from_jwk(json.dumps(key))
    if public_key.key_size < 2048:
        raise ValueError
    return public_key


def _check_claims(claims, audience):
    for name in ("repository_id", "repository_owner_id", "run_id", "run_attempt", "run_number"):
        if not re.fullmatch(r"[1-9][0-9]{0,19}", claims[name]):
            raise ValueError
    immutable = f"{OWNER}@{claims['repository_owner_id']}/waillet-backend@{claims['repository_id']}"
    if claims["sub"] not in (f"repo:{REPO}:ref:{REF}", f"repo:{immutable}:ref:{REF}"):
        raise ValueError
    if claims["event_name"] not in ("push", "workflow_dispatch"):
        raise ValueError
    if not re.fullmatch(r"[0-9a-f]{40}", claims["sha"]):
        raise ValueError
    if not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", claims["jti"]):
        raise ValueError
    expected = {
        "iss": ISSUER, "aud": audience, "repository": REPO, "repository_owner": OWNER,
        "repository_visibility": "private", "runner_environment": "github-hosted",
        "ref": REF, "ref_type": "branch", "workflow_ref": WORKFLOW, "workflow_sha": claims["sha"],
    }
    if any(claims[name] != value for name, value in expected.items()):
        raise ValueError
    # GitHub can include these fields for the current job or a reusable workflow.
    if (claims.get("job_workflow_ref", WORKFLOW) != WORKFLOW
            or claims.get("job_workflow_sha", claims["sha"]) != claims["sha"]):
        raise ValueError
    now = time.time()
    issued, expiry, start = claims["iat"], claims["exp"], claims.get("nbf", 0)
    if any(type(value) is not int for value in (issued, expiry, start)):
        raise ValueError
    if not (now - 300 < issued <= now < expiry and start <= now):
        raise ValueError


def _unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError
    return obj


def _preflight(token, audience):
    # Reject malformed or unrelated requests before making a network request.
    # No release is authorized until PyJWT independently verifies the signature.
    if len(token) > MAX_TOKEN or not re.fullmatch(r"[\w-]+\.[\w-]+\.[\w-]+", token, re.ASCII):
        raise ValueError
    segments = token.encode("ascii").split(b".")
    decoded = []
    for segment in segments:
        value = urlsafe_b64decode(segment + b"==")
        if urlsafe_b64encode(value).rstrip(b"=") != segment:
            raise ValueError
        decoded.append(value)
    header, payload, signature = decoded
    header = json.loads(header.decode(), object_pairs_hook=_unique_object)
    if len(signature) < 256 or header["alg"] != "RS256" or header["typ"] != "JWT":
        raise ValueError
    if header.keys() - {"alg", "typ", "kid", "x5t"} or not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", header["kid"]):
        raise ValueError
    _check_claims(json.loads(payload.decode(), object_pairs_hook=_unique_object), audience)
    return header["kid"]


def verify(token: str, archive: bytes) -> dict:
    """Verify a digest-bound GitHub deployment identity or raise ValueError."""
    try:
        # Archive parsing and bounded extraction happen only in the activator.
        if not 0 < len(archive) <= MAX_ARCHIVE or not archive.startswith(b"\x1f\x8b\x08"):
            raise ValueError
        audience = ENDPOINT + "#sha256:" + hashlib.sha256(archive).hexdigest()
        kid = _preflight(token, audience)
        claims = jwt.decode(
            token, _signing_key(kid), algorithms=["RS256"], issuer=ISSUER, audience=audience,
            options={"require": ["iat", "exp"], "strict_aud": True},
        )
        _check_claims(claims, audience)
        return claims
    except Exception:
        raise ValueError("Invalid deployment identity") from None


def _receive(env):
    if env.get("HTTP_HOST") != HOST or env.get("PATH_INFO") != PATH or env.get("QUERY_STRING"):
        return "404 Not Found", None
    if env.get("REQUEST_METHOD") != "POST":
        return "405 Method Not Allowed", None
    if env.get("CONTENT_TYPE") != "application/gzip" or env.get("HTTP_CONTENT_ENCODING"):
        return "415 Unsupported Media Type", None
    length = env.get("CONTENT_LENGTH", "")
    if env.get("HTTP_TRANSFER_ENCODING") or not re.fullmatch(r"[1-9][0-9]{0,9}", length):
        return "400 Bad Request", None
    size = int(length)
    if size > MAX_ARCHIVE:
        return "413 Content Too Large", None
    auth = env.get("HTTP_AUTHORIZATION", "")
    if not auth.startswith("Bearer ") or not 0 < len(auth) - 7 <= MAX_TOKEN:
        return "401 Unauthorized", None
    token = auth[7:]
    try:
        archive = env["wsgi.input"].read(size)
        if len(archive) != size:
            return "400 Bad Request", None
    except Exception:
        return "400 Bad Request", None
    try:
        claims = verify(token, archive)
    except ValueError:
        return "401 Unauthorized", None
    try:
        result = subprocess.run(
            ["/usr/bin/sudo", "-n", "/opt/waillet/deploy/activate"],
            input=token.encode() + b"\n" + archive, timeout=140,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
    except (OSError, subprocess.SubprocessError):
        return "503 Service Unavailable", None
    if result.returncode:
        return "503 Service Unavailable", None
    return "200 OK", {"status": "deployed", "sha": claims["sha"]}


def application(env, start_response):
    status, result = _receive(env)
    body = json.dumps(result or {"status": "rejected"}).encode()
    start_response(status, [("Content-Type", "application/json"), ("Cache-Control", "no-store"),
                            ("Content-Length", str(len(body)))])
    return [body]
