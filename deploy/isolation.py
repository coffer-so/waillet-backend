"""Post-start checks on the production containers. Never execute in the images."""

import json
import os
from pathlib import Path
import re
import subprocess


PROC = Path("/proc")
# Docker HostConfig uses billionths of a CPU, bytes and a process count.
LIMITS = {
    "waillet-api-1": (1_000_000_000, 240 * 1024**2, 96),
    "waillet-telegram-1": (250_000_000, 90 * 1024**2, 64),
    "waillet-db-1": (500_000_000, 260 * 1024**2, 128),
}
NAMES = tuple(LIMITS)
MONITOR = {"/run/waillet-monitor": "rw,noexec,nosuid,nodev,size=64k,mode=0700,uid=10001,gid=10001"}
API_BINDS = ["waillet_socket:/var/run/postgresql:ro", "/opt/waillet/server/agent.toml:/app/agent.toml:ro"]
API_PORT = {"8787/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8787"}]}
# Omit Config.Env, command arguments, labels, and health check logs.
FORMAT = (
    '{"Name":{{json .Name}},"Id":{{json .Id}},"User":{{json .Config.User}},'
    '"Running":{{json .State.Running}},"Pid":{{json .State.Pid}},'
    '"StartedAt":{{json .State.StartedAt}},"Health":{{json .State.Health.Status}},'
    '"HostConfig":{{json .HostConfig}},"Mounts":{{json .Mounts}}}'
)


def _require(condition):
    if not condition:
        raise ValueError


def _inspect():
    result = subprocess.run(
        ["/usr/bin/docker", "inspect", "--type=container", "--format", FORMAT, *NAMES],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        env={"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "HOME": "/root"}, timeout=5, check=True,
    )
    return [json.loads(line) for line in result.stdout.splitlines()]


def _mounts(container, telegram, directory):
    host = container["HostConfig"]
    _require(host.get("Tmpfs", {}) == (MONITOR if telegram else {}))
    _require(sorted(host["Binds"] or []) == ([] if telegram else sorted(API_BINDS)))
    secrets = (("telegram_token", "telegram_chat_id") if telegram else
               ("provider_key", "solana_rpc", "avalanche_rpc"))
    expected = {"/run/secrets/" + name: ("bind", directory + "/" + name) for name in secrets}
    # Check the requested secret mounts as well as Docker's resolved mount list.
    _require(len(host["Mounts"]) == len(expected))
    targets = set()
    for mount in host["Mounts"]:
        _require(mount["ReadOnly"] is True)
        _require(expected[mount["Target"]] == (mount["Type"], mount["Source"]))
        targets.add(mount["Target"])
    _require(targets == expected.keys())
    if not telegram:
        expected["/app/agent.toml"] = ("bind", "/opt/waillet/server/agent.toml")
        expected["/var/run/postgresql"] = ("volume", "/var/lib/docker/volumes/waillet_socket/_data")
    for mount in container["Mounts"]:
        _require(mount["RW"] is False)
        _require(expected.pop(mount["Destination"]) == (mount["Type"], mount["Source"]))
        if mount["Type"] == "volume":
            _require(mount["Name"] == "waillet_socket" and mount["Driver"] == "local")
        else:
            _require(mount["Propagation"] == "rprivate")
    _require(not expected)


def _limits(host, name):
    _require((host["NanoCpus"], host["Memory"], host["PidsLimit"]) == LIMITS[name])
    nofile, = [limit for limit in host["Ulimits"] if limit["Name"] == "nofile"]
    _require(nofile["Soft"] == nofile["Hard"] == 4096)


def _container(container, name, directory):
    _require(container["Name"] == "/" + name and re.fullmatch("[0-9a-f]{64}", container["Id"]))
    _require(container["Running"] is True and container["Health"] == "healthy" and container["StartedAt"])
    host = container["HostConfig"]
    _limits(host, name)
    if name == "waillet-db-1":
        _require(host["NetworkMode"] == "none")
        return
    _require(container["User"] == "10001:10001")
    telegram = name == "waillet-telegram-1"
    _require(host["Privileged"] is False and host["ReadonlyRootfs"] is True)
    _require(host["CapDrop"] == ["ALL"] and host["SecurityOpt"] == ["no-new-privileges:true"])
    for key in ("CapAdd", "GroupAdd", "Devices", "DeviceRequests", "DeviceCgroupRules", "VolumesFrom"):
        _require(host[key] in (None, []))
    _require(host["PidMode"] == "" and host["IpcMode"] == "private" and host["UTSMode"] == "")
    _require(host["NetworkMode"] == "waillet_default" and host["PublishAllPorts"] is False)
    _require(host["PortBindings"] == ({} if telegram else API_PORT))
    _require(host.get("Init", False) is telegram)
    _mounts(container, telegram, directory)


def _process(pid, executable):
    _require(type(pid) is int and pid > 1)
    proc = PROC / str(pid)
    _require((proc / "exe").readlink().name == executable)
    status = {}
    for line in (proc / "status").read_text().splitlines():
        key, value = line.split(":", 1)
        status[key] = value.strip()
    for key in ("Uid", "Gid"):
        _require(status[key].split() == ["10001"] * 4)
    _require(set(status["Groups"].split()) <= {"10001"})
    for key in ("CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"):
        _require(status[key] == "0000000000000000")
    _require(status["NoNewPrivs"] == "1" and status["Seccomp"] == "2" and int(status["Seccomp_filters"]) > 0)
    for ns in ("pid", "net", "mnt"):
        _require((proc / "ns" / ns).readlink() != (PROC / "self/ns" / ns).readlink())
    root = proc / "root"
    _require(os.statvfs(root).f_flag & os.ST_RDONLY)
    # lstat rejects symlinks too. Only ENOENT counts as evidence of absence.
    forbidden = ["run/docker.sock", "var/run/docker.sock"]
    for folder in ("bin", "sbin", "usr/bin", "usr/sbin", "usr/local/bin", "busybox"):
        forbidden.extend(folder + "/" + shell for shell in ("sh", "bash", "dash", "ash", "zsh", "ksh", "busybox"))
    for path in forbidden:
        try:
            (root / path).lstat()
        except FileNotFoundError:
            continue
        raise ValueError


def assert_runtime():
    """Reject missing, changed or unsafe runtime evidence without logging inspect data."""
    try:
        containers = _inspect()
        api, telegram, _ = containers
        directory = str(Path(api["HostConfig"]["Mounts"][0]["Source"]).parent)
        _require(re.fullmatch(r"/var/lib/waillet/mount-[a-z0-9_]+", directory))
        for container, name in zip(containers, NAMES):
            _container(container, name, directory)
        _process(api["Pid"], "cwallet-backend")
        init = telegram["Pid"]
        _process(init, "docker-init")
        children = PROC / str(init) / "task" / str(init) / "children"
        child, = children.read_text().split()
        _process(int(child), "telegram")
        _require(children.read_text().split() == [child])
        # Docker can reorder the resolved mounts across inspections.
        for name, before, after in zip(NAMES, containers, _inspect(), strict=True):
            for key in ("Id", "Name", "Pid", "StartedAt", "Running", "Health"):
                _require(before[key] == after[key])
            # CPU, memory and PID limits can be changed without replacing the container.
            _limits(after["HostConfig"], name)
    except Exception:
        raise ValueError("Runtime isolation check failed") from None
