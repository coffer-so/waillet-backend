"""Privileged Waillet activation. The runner only supplies three Linux executables."""
import fcntl
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import syslog
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
STATE = Path("/var/lib/waillet")
ENV = Path("/etc/waillet/.env")
FILES = {"telegram", "cwallet-backend", "waillet-smoke"}
PROVIDERS = {"openrouter", "venice"}
PUBLIC_RPC = "https://api.mainnet-beta.solana.com"
PUBLIC_AVALANCHE_RPC = "https://api.avax.network/ext/bc/C/rpc"
GETBLOCK_RPC = re.compile(
    r"https://shared\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.getblock\.io/[A-Za-z0-9_-]+/?"
)
CONFIG_KEYS = {
    "WAILLET_DEMO_LIMITS", "WAILLET_PROVIDER", "WAILLET_DAILY_TOKEN_LIMIT", "TELEGRAM_TOKEN", "TELEGRAM_CHAT_ID",
    "OPENROUTER_MODEL", "OPENROUTER_API_KEY", "VENICE_MODEL", "VENICE_API_KEY",
    "CWALLET_RPC_URL", "CWALLET_AVALANCHE_RPC_URL", "CWALLET_ETHEREUM_RPC_URL",
}
LIMIT = 48 * 1024 * 1024
BASE = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "HOME": "/root"}
COMPOSE = ["docker", "compose", "--env-file", "/dev/null", "-p", "waillet",
           "-f", "compose.yaml", "-f", "compose.credential.yaml",
           "-f", "deploy/production.yaml", "--profile", "telegram"]


def require(condition):
    if not condition:
        raise ValueError("Invalid deployment input")


def parse(raw):
    config = {}
    for line in raw.splitlines():
        if not line or line.startswith("#"):
            continue
        name, sep, value = line.partition("=")
        require(sep and re.fullmatch("[A-Z_]+", name) and name not in config)
        require(len(value) <= 8192 and re.fullmatch("[!-~]*", value))
        config[name] = value
    return config


def allowed_rpc(url, default=None):
    # project() appends one LF. The API reads at most 2,048 bytes, including the LF.
    return url == default or (len(url) <= 2047 and GETBLOCK_RPC.fullmatch(url) is not None)


def settings(config, directory, image):
    require(config.keys() <= CONFIG_KEYS)
    provider = config["WAILLET_PROVIDER"]
    require(provider in PROVIDERS)
    prefix = provider.upper()
    model = config[prefix + "_MODEL"]
    key_name = prefix + "_API_KEY_FILE"
    credential = config[prefix + "_API_KEY"]
    limit = config["WAILLET_DAILY_TOKEN_LIMIT"]
    require(re.fullmatch(r"[a-zA-Z0-9._:/-]{1,200}", model))
    require(re.fullmatch("[1-9][0-9]{0,15}", limit))
    # A regional endpoint embeds a credential. Never put it in Compose or current.json.
    rpc = config.get("CWALLET_RPC_URL", PUBLIC_RPC)
    require(allowed_rpc(rpc, PUBLIC_RPC))
    avalanche = config.get("CWALLET_AVALANCHE_RPC_URL", PUBLIC_AVALANCHE_RPC)
    require(allowed_rpc(avalanche, PUBLIC_AVALANCHE_RPC))
    # Ethereum is reserved for a future integration. Only validate the host setting.
    if "CWALLET_ETHEREUM_RPC_URL" in config:
        require(allowed_rpc(config["CWALLET_ETHEREUM_RPC_URL"]))
    private = {"provider_key": credential, "solana_rpc": rpc, "avalanche_rpc": avalanche,
               "telegram_token": config["TELEGRAM_TOKEN"], "telegram_chat_id": config["TELEGRAM_CHAT_ID"]}
    require(all(private.values()))
    public = dict(WAILLET_IMAGE=image, WAILLET_PROVIDER=provider, WAILLET_MODEL=model,
                  WAILLET_DAILY_TOKEN_LIMIT=limit, WAILLET_BOT_UID="10001", WAILLET_KEY_UID="10001",
                  WAILLET_SECRETS=str(directory), WAILLET_KEY_PATH=str(directory / "provider_key"),
                  WAILLET_KEY_NAME=key_name)
    if "WAILLET_DEMO_LIMITS" in config:
        require(config["WAILLET_DEMO_LIMITS"] in {"0", "1"})
        public["WAILLET_DEMO_LIMITS"] = config["WAILLET_DEMO_LIMITS"]
    return public, private


def project(directory, private):
    for name, value in private.items():
        path = directory / name
        with path.open("x") as f:
            f.write(value + "\n")
        path.chmod(0o400)
        os.chown(path, 10001, 10001)


def validate_release(previous, claims):
    identity = [claims["repository_id"], claims["repository_owner_id"]]
    serial = [int(claims["run_number"]), int(claims["run_attempt"])]
    if previous:
        require(previous["identity"] == identity and serial > previous["serial"])
    return {"identity": identity, "serial": serial, "run": claims["run_id"]}


def unpack(data, directory):
    # Bound expanded input before parsing tar headers. Never materialize paths,
    # links, ownership, permissions or metadata chosen by an archive.
    require(0 < len(data) <= LIMIT)
    with gzip.GzipFile(fileobj=io.BytesIO(data)) as gz:
        contents = gz.read(2 * LIMIT + 1)
    require(len(contents) <= 2 * LIMIT)
    names = set()
    with tarfile.open(fileobj=io.BytesIO(contents), mode="r:") as archive:
        for member in archive:
            require(member.name in FILES - names and member.type in (b"0", b"\0"))
            require(not member.pax_headers and not member.sparse and 64 <= member.size <= 40 * 1024**2)
            payload = archive.extractfile(member).read()
            require(len(payload) == member.size and payload.startswith(b"\x7fELF\x02\x01\x01"))
            require(payload[18:20] == b"\x3e\x00")
            path = directory / member.name
            path.write_bytes(payload)
            path.chmod(0o555)
            names.add(member.name)
    require(names == FILES)


def run(args, env=None):
    subprocess.run(args, env={**BASE, **(env or {})}, cwd=ROOT, check=True)


def build(data):
    image = "waillet-runtime:" + hashlib.sha256(data).hexdigest()
    with tempfile.TemporaryDirectory(dir=STATE) as folder:
        dest = Path(folder)
        unpack(data, dest)
        shutil.copyfile(ROOT / "server/knowledge/COFFER-LICENSE", dest / "COFFER-LICENSE")
        shutil.copyfile(ROOT / "deploy/runtime/Dockerfile", dest / "Dockerfile")
        run(["docker", "build", "--network=none", "--pull=false", "-t", image, folder])
    return image


def up(env):
    run(COMPOSE + ["up", "--no-build", "--no-deps", "--force-recreate", "-d", "--wait",
                   "--wait-timeout", "65", "api", "telegram"], env)


def save(data):
    temp = STATE / "pending.json"
    temp.write_text(json.dumps(data, sort_keys=True))
    temp.replace(STATE / "current.json")


def activate(old, sha, image, github):
    require(re.fullmatch("[0-9a-f]{40}", sha))
    require(ENV.stat().st_uid == 0 and ENV.stat().st_mode & 0o077 == 0)
    directory = Path(tempfile.mkdtemp(prefix="mount-", dir=STATE))
    try:
        env, private = settings(parse(ENV.read_text()), directory, image)
        project(directory, private)
        run(COMPOSE + ["up", "--no-build", "-d", "--wait", "db"], env)
        run(COMPOSE + ["run", "--rm", "--no-deps", "-T", "api", "cwallet-backend",
                       "--check-provider"], env)
        try:
            from deploy.isolation import assert_runtime
            up(env)
            assert_runtime()
            save(dict(sha=sha, env=env, github=github))
        except Exception:
            if old and old["env"].get("WAILLET_PROVIDER") in PROVIDERS:
                up(old["env"])
            else:
                run(COMPOSE + ["stop", "api", "telegram"], env)
            raise
    except Exception:
        shutil.rmtree(directory)
        raise
    syslog.syslog(syslog.LOG_NOTICE, f"Waillet deployed {sha} via run {(github or {}).get('run', 'manual')}")
    if old:
        # The old image can be re-applied using fresh credentials. Never retain old keys.
        shutil.rmtree(old["env"]["WAILLET_SECRETS"], ignore_errors=True)
        previous = old["env"]["WAILLET_IMAGE"]
        if previous != image:
            subprocess.run(["docker", "image", "rm", previous], env=BASE, check=False)


def deploy(args, stream):
    record = STATE / "current.json"
    old = json.loads(record.read_text()) if record.exists() else {}
    github = old.get("github")
    if args == ["receive"]:
        sys.path.insert(0, str(ROOT / "deploy"))
        import receiver
        line = stream.readline(receiver.MAX_TOKEN + 1)
        require(line.endswith(b"\n"))
        archive = stream.read(receiver.MAX_ARCHIVE + 1)
        claims = receiver.verify(line[:-1].decode("ascii"), archive)
        github = validate_release(github, claims)
        sha = claims["sha"]
        image = build(archive)
    elif args == ["apply"]:
        image, sha = old["env"]["WAILLET_IMAGE"], old["sha"]
    elif len(args) == 3 and args[0] == "bootstrap":
        sha = args[1]
        require(re.fullmatch("[0-9a-f]{40}", sha))
        with open(args[2], "rb") as f:
            image = build(f.read(LIMIT + 1))
    else:
        raise ValueError("Usage: release.py bootstrap SHA FILE | apply")
    activate(old, sha, image, github)


if __name__ == "__main__":
    sys.path.insert(0, str(ROOT))
    os.umask(0o077)
    syslog.openlog("waillet-release")
    try:
        require(os.geteuid() == 0)
        with (STATE / "deploy.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            deploy(sys.argv[1:], sys.stdin.buffer)
    except Exception as error:
        msg = "Waillet activation rejected: " + type(error).__name__
        syslog.syslog(syslog.LOG_ERR, msg)
        sys.exit(msg)
