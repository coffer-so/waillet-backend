"""Offline Docker metadata and live-process fixtures for the production gate."""

from contextlib import redirect_stderr, redirect_stdout
from copy import deepcopy
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

from deploy import isolation


def container(telegram):
    name = "waillet-telegram-1" if telegram else "waillet-api-1"
    host = dict(
        Binds=None if telegram else ["waillet_socket:/var/run/postgresql:ro",
                                     "/opt/waillet/server/agent.toml:/app/agent.toml:ro"],
        PortBindings={} if telegram else {"8787/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8787"}]},
        NetworkMode="waillet_default", PublishAllPorts=False, PidMode="", IpcMode="private", UTSMode="",
        Privileged=False, CapDrop=["ALL"], CapAdd=None, GroupAdd=None, VolumesFrom=None,
        Devices=None, DeviceRequests=None, DeviceCgroupRules=None, ReadonlyRootfs=True,
        SecurityOpt=["no-new-privileges:true"], Mounts=[],
    )
    mounts = []
    if telegram:
        host.update(Init=True, Tmpfs={
            "/run/waillet-monitor": "rw,noexec,nosuid,nodev,size=64k,mode=0700,uid=10001,gid=10001",
        })
    else:
        mounts.extend([
            dict(Type="volume", Name="waillet_socket", Driver="local", RW=False,
                 Source="/var/lib/docker/volumes/waillet_socket/_data", Destination="/var/run/postgresql"),
            dict(Type="bind", RW=False, Source="/opt/waillet/server/agent.toml",
                 Destination="/app/agent.toml", Propagation="rprivate"),
        ])
    for key in (("telegram_token", "telegram_chat_id") if telegram else
                ("provider_key", "solana_rpc", "avalanche_rpc")):
        source = "/var/lib/waillet/mount-a_b23456/" + key
        path = "/run/secrets/" + key
        mounts.append(dict(Type="bind", Source=source, Destination=path, RW=False, Propagation="rprivate"))
        host["Mounts"].append(dict(Type="bind", Source=source, Target=path, ReadOnly=True))
    return dict(Name="/" + name, Id=("b" if telegram else "a") * 64, User="10001:10001",
                Running=True, Pid=102 if telegram else 101, StartedAt="2026-01-01T00:00:00Z",
                Health="healthy", HostConfig=host, Mounts=mounts)


def output(containers):
    return Mock(stdout=b"\n".join(json.dumps(item).encode() for item in containers))


class Isolation(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.proc = Path(folder.name)
        self.enterContext(patch.object(isolation, "PROC", self.proc))
        self.stat = self.enterContext(patch("os.statvfs", return_value=Mock(f_flag=os.ST_RDONLY)))
        self.command = self.enterContext(patch("subprocess.run"))
        self.containers = [container(False), container(True)]
        self.command.return_value = output(self.containers)
        self.fields = dict(Uid="10001 10001 10001 10001", Gid="10001 10001 10001 10001", Groups="10001",
                           NoNewPrivs="1", Seccomp="2", Seccomp_filters="1")
        for key in ("CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"):
            self.fields[key] = "0" * 16
        (self.proc / "self/ns").mkdir(parents=True)
        for ns in ("net", "pid", "mnt"):
            (self.proc / "self/ns" / ns).symlink_to(f"{ns}:[1]")
        for pid, binary in (("101", "cwallet-backend"), ("102", "docker-init"), ("103", "telegram")):
            base = self.proc / pid
            (base / "ns").mkdir(parents=True)
            (base / "exe").symlink_to("/usr/local/bin/" + binary)
            (base / "root").mkdir()
            for ns in ("net", "pid", "mnt"):
                (base / "ns" / ns).symlink_to(f"{ns}:[2]")
            self.status(pid)
        self.children = self.proc / "102/task/102/children"
        self.children.parent.mkdir(parents=True)
        self.children.write_text("103 ")

    def status(self, pid, **overrides):
        fields = dict(self.fields, **overrides)
        (self.proc / pid / "status").write_text("".join(f"{k}:\t{v}\n" for k, v in fields.items()))

    def reject(self):
        captured = io.StringIO()
        with redirect_stdout(captured), redirect_stderr(captured), self.assertRaises(ValueError) as error:
            isolation.assert_runtime()
        self.assertEqual(str(error.exception), "Runtime isolation check failed")
        self.assertEqual(captured.getvalue(), "")

    def test_isolated_processes_and_no_secret_logging(self):
        second = deepcopy(self.containers)
        second[0]["Mounts"].reverse()
        self.command.side_effect = [output(self.containers), output(second)]
        isolation.assert_runtime()
        self.assertEqual(self.command.call_count, 2)
        args, kwargs = self.command.call_args
        self.assertEqual(args[0][:4], ["/usr/bin/docker", "inspect", "--type=container", "--format"])
        self.assertEqual(args[0][-2:], ["waillet-api-1", "waillet-telegram-1"])
        for sensitive in (".Env", ".Args", ".Log"):
            self.assertNotIn(sensitive, args[0][4])
        self.assertEqual(kwargs["stderr"], subprocess.DEVNULL)
        self.assertEqual(kwargs["stdout"], subprocess.PIPE)
        self.assertEqual(kwargs["timeout"], 5)
        self.assertTrue(kwargs["check"])
        self.assertEqual(self.stat.call_count, 3)

    def test_rpc_files_must_be_read_only_and_api_only(self):
        for index in (-1, -2):
            self.check_rpc_file(index)

    def check_rpc_file(self, index):
        for change in ("missing", "writable", "resolved_writable", "substituted", "exposed_to_watcher"):
            api, watcher = deepcopy(self.containers)
            direct = api["HostConfig"]["Mounts"]
            resolved = api["Mounts"]
            if change == "missing":
                direct.pop(index)
                resolved.pop(index)
            elif change == "writable":
                direct[index]["ReadOnly"] = False
            elif change == "resolved_writable":
                resolved[index]["RW"] = True
            elif change == "substituted":
                resolved[index]["Source"] = resolved[-3]["Source"]
            else:
                watcher["HostConfig"]["Mounts"].append(direct[index])
                watcher["Mounts"].append(resolved[index])
            self.command.return_value = output([api, watcher])
            self.reject()

    def test_reject_unsafe_containers(self):
        for key, value in (("Pid", 1), ("Pid", "101"), ("Name", "/other"), ("Id", "other"),
                           ("Running", False), ("User", "0:0"), ("Health", "unhealthy"), ("StartedAt", "")):
            with self.subTest(field=key):
                self.command.return_value = output([dict(self.containers[0], **{key: value}), self.containers[1]])
                self.reject()
        for key, value in (
            ("Privileged", True), ("CapAdd", ["SYS_ADMIN"]), ("CapDrop", []), ("GroupAdd", ["0"]),
            ("Devices", ["/dev/sda"]), ("DeviceRequests", [{}]), ("DeviceCgroupRules", ["a *:* rwm"]),
            ("VolumesFrom", ["host"]), ("SecurityOpt", ["no-new-privileges:true", "seccomp=unconfined"]),
            ("ReadonlyRootfs", False), ("PidMode", "host"), ("NetworkMode", "host"), ("UTSMode", "host"),
            ("IpcMode", "host"), ("PublishAllPorts", True), ("PortBindings", {}), ("Init", True),
            ("Tmpfs", {"/tmp": "rw"}), ("Binds", ["/var/run/docker.sock:/tmp/x:ro"]),
        ):
            with self.subTest(field=key):
                items = deepcopy(self.containers)
                items[0]["HostConfig"][key] = value
                self.command.return_value = output(items)
                self.reject()

    def test_reject_mount_substitutions(self):
        for index, key, value in (
            (0, "Driver", "other"), (0, "Source", "/var/run/docker.sock"), (1, "Propagation", "shared"),
            (1, "RW", True), (2, "Type", "volume"), (2, "Source", "/etc/shadow"),
            (2, "Destination", "/app/agent.toml"),
        ):
            items = deepcopy(self.containers)
            items[0]["Mounts"][index][key] = value
            self.command.return_value = output(items)
            self.reject()
        for source in ("/etc/provider_key", "/var/lib/waillet/mount-../provider_key"):
            items = deepcopy(self.containers)
            items[0]["HostConfig"]["Mounts"][0]["Source"] = source
            self.command.return_value = output(items)
            self.reject()
        for change in ("duplicate", "missing", "writable", "extra", "unsafe_tmpfs", "different_directory"):
            items = deepcopy(self.containers)
            host = items[1]["HostConfig"]
            if change == "duplicate":
                host["Mounts"][0] = host["Mounts"][1]
            elif change == "missing":
                items[1]["Mounts"].pop()
            elif change == "writable":
                host["Mounts"][1]["ReadOnly"] = False
            elif change == "extra":
                host["Mounts"].append(host["Mounts"][1])
            elif change == "unsafe_tmpfs":
                host["Tmpfs"]["/run/waillet-monitor"] = "rw,exec"
            else:
                host["Mounts"][0]["Source"] = "/var/lib/waillet/mount-other/telegram_token"
            self.command.return_value = output(items)
            self.reject()

    def test_reject_live_privileges(self):
        for key in self.fields:
            with self.subTest(field=key):
                self.status("103", **{key: "0000000000000001" if key.startswith("Cap") else "0"})
                self.reject()
        self.status("103")
        self.status("102", Gid="10001 10001 0 10001")
        self.reject()
        self.status("102")
        self.stat.return_value.f_flag = 0
        self.reject()
        self.stat.return_value.f_flag = os.ST_RDONLY
        for ns in ("net", "pid", "mnt"):
            link = self.proc / "101/ns" / ns
            link.unlink()
            link.symlink_to(f"{ns}:[1]")
            self.reject()
            link.unlink()
            link.symlink_to(f"{ns}:[2]")
        (self.proc / "101/status").unlink()
        self.reject()

    def test_shell_socket_and_child_checks(self):
        for path in ("bin/sh", "usr/bin/bash", "bin/busybox", "var/run/docker.sock"):
            target = self.proc / "101/root" / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.symlink_to("missing")
            self.reject()
            target.unlink()
        for children in ("", "101", "103 104", "invalid"):
            self.children.write_text(children)
            self.reject()

    def test_inspection_failure_and_process_change(self):
        for result in (output([]), output(self.containers[:1]), Mock(stdout=b"fixture-secret")):
            self.command.return_value = result
            self.reject()
        self.command.side_effect = subprocess.TimeoutExpired("fixture-secret", 5)
        self.reject()
        for new in (self.containers[:1], [dict(self.containers[0], Pid=105), self.containers[1]]):
            self.command.side_effect = [output(self.containers), output(new)]
            self.reject()
