"""Offline release checks. No system credentials, ownership changes or containers."""

import gzip
import hashlib
import io
import json
from pathlib import Path
import runpy
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, call, patch

from deploy import receiver, release


SHA = "a" * 40
IMAGE = "waillet-runtime:fixture"
CLAIMS = dict(repository_id="21", repository_owner_id="42", run_id="123", run_number="8",
              run_attempt="2", sha=SHA)
CONFIG = dict(WAILLET_PROVIDER="openrouter", OPENROUTER_MODEL="vendor/model:1.0",
              OPENROUTER_API_KEY="fixture-key", WAILLET_DAILY_TOKEN_LIMIT="1000",
              TELEGRAM_TOKEN="fixture-token", TELEGRAM_CHAT_ID="fixture-chat")
# Only the ELF fields inspected by the activator. Never executed.
ELF = b"\x7fELF\x02\x01\x01" + bytes(11) + b"\x3e\x00" + bytes(44)
NAMES = ["cwallet-backend", "telegram", "waillet-smoke"]


def bundle(names=NAMES, payload=ELF, kind=tarfile.REGTYPE, pax=None):
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.PAX_FORMAT if pax else tarfile.USTAR_FORMAT) as tar:
        for name in names:
            entry = tarfile.TarInfo(name)
            entry.type = kind
            entry.mode = 0o4777
            entry.size = len(payload)
            entry.pax_headers = pax or {}
            tar.addfile(entry, io.BytesIO(payload))
    return gzip.compress(raw.getvalue(), mtime=0)


class Archive(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.dest = Path(folder.name) / "build"
        self.dest.mkdir()

    def test_exact_members_and_fixed_modes(self):
        release.unpack(bundle(), self.dest)
        self.assertEqual(sorted(self.dest.iterdir()), [self.dest / name for name in NAMES])
        for path in self.dest.iterdir():
            self.assertEqual(path.read_bytes(), ELF)
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o555)

    def test_bad_tar_members_and_payloads(self):
        for data in (
            bundle([]), bundle(NAMES[:-1]), bundle(NAMES + ["telegram"]), bundle(["extra"]),
            bundle(["../telegram"]), bundle(["/telegram"]), bundle(kind=tarfile.SYMTYPE),
            bundle(kind=tarfile.LNKTYPE), bundle(kind=tarfile.DIRTYPE), bundle(pax={"comment": "x"}),
            bundle(payload=ELF[:-1]), bundle(payload=bytes(64)), bundle(payload=ELF[:18] + bytes(46)),
        ):
            with self.subTest(digest=hashlib.sha256(data).hexdigest()):
                with tempfile.TemporaryDirectory(dir=self.dest) as directory, self.assertRaises(ValueError):
                    release.unpack(data, Path(directory))
        self.assertEqual(list(self.dest.iterdir()), [])

    def test_compressed_and_expanded_bounds(self):
        for data, error in ((b"", ValueError), (b"not gzip", gzip.BadGzipFile),
                            (gzip.compress(b"not tar"), tarfile.ReadError), (bundle()[:-6], EOFError)):
            with self.assertRaises(error):
                release.unpack(data, self.dest)
        with patch.object(release, "LIMIT", 1024):
            for data in (bytes(1025), gzip.compress(bytes(2049))):
                with self.assertRaises(ValueError):
                    release.unpack(data, self.dest)
        self.assertEqual(list(self.dest.iterdir()), [])


class Configuration(unittest.TestCase):
    def test_parser(self):
        self.assertEqual(release.parse("# test\n\nKEY_NAME=one=two\nEMPTY=\n"),
                         {"KEY_NAME": "one=two", "EMPTY": ""})
        for raw in ("BAD", "=x", "key=x", "A=x\nA=y", "A=two words", "A=\t",
                    "A=\x00", "A=é", "A=" + "x" * 8193):
            with self.assertRaises(ValueError):
                release.parse(raw)

    def test_provider_projection(self):
        directory = Path("/fixture")
        for provider, extra, model, key_name, secret in (
            ("openrouter", {}, "vendor/model:1.0", "OPENROUTER_API_KEY_FILE", "fixture-key"),
            ("venice", dict(VENICE_API_KEY="fixture-venice", VENICE_MODEL="model-v2"),
             "model-v2", "VENICE_API_KEY_FILE", "fixture-venice"),
        ):
            config = dict(CONFIG, WAILLET_PROVIDER=provider, **extra)
            public, private = release.settings(config, directory, IMAGE)
            self.assertEqual(public, dict(WAILLET_PROVIDER=provider, WAILLET_IMAGE=IMAGE,
                                         WAILLET_MODEL=model, WAILLET_KEY_NAME=key_name,
                                         WAILLET_SECRETS="/fixture", WAILLET_KEY_PATH="/fixture/provider_key",
                                         WAILLET_KEY_UID="10001", WAILLET_BOT_UID="10001",
                                         WAILLET_DAILY_TOKEN_LIMIT="1000"))
            self.assertEqual(private, dict(provider_key=secret, solana_rpc="https://api.mainnet-beta.solana.com",
                                           avalanche_rpc="https://api.avax.network/ext/bc/C/rpc",
                                           telegram_token="fixture-token",
                                           telegram_chat_id="fixture-chat"))

    def test_demo_is_an_operator_only_boolean(self):
        for flag in ("0","1"):
            public, _ = release.settings(dict(CONFIG, WAILLET_DEMO_LIMITS=flag), Path("/fixture"), IMAGE)
            self.assertEqual(public["WAILLET_DEMO_LIMITS"], flag)
        with self.assertRaises(ValueError):
            release.settings(dict(CONFIG, WAILLET_DEMO_LIMITS="true"), Path("/fixture"), IMAGE)

    def test_solana_rpc_allowlist(self):
        private_url = "https://shared.eu-central-1.getblock.io/fixture_RPC-9"
        for rpc in (release.PUBLIC_RPC, private_url, private_url + "/", private_url.ljust(2047, "x")):
            public, private = release.settings(dict(CONFIG, CWALLET_RPC_URL=rpc), Path("/fixture"), IMAGE)
            self.assertEqual(private["solana_rpc"], rpc)
            self.assertNotIn(rpc, repr(public))
        for rpc in ("", private_url.ljust(2048, "x"), "https://api.mainnet-beta.solana.com.invalid", "https://localhost/",
                    "https://shared.eu.else.getblock.io/token", "https://shared.-eu.getblock.io/token",
                    "https://shared.us-.getblock.io/token", "https://shared.US.getblock.io/token",
                    "https://shared." + "a" * 64 + ".getblock.io/token",
                    private_url.replace("https:", "http:"), private_url.replace("shared.", "user@shared."),
                    private_url.replace(".io/", ".io:443/"), private_url.replace(".io/", ".io.invalid/"),
                    private_url.rsplit("/", 1)[0] + "/", private_url + "//", private_url + "/more",
                    private_url + "?key=x", private_url + "#x", private_url + "%2f", private_url + "é"):
            with self.assertRaisesRegex(ValueError, "^Invalid deployment input$"):
                release.settings(dict(CONFIG, CWALLET_RPC_URL=rpc), Path("/fixture"), IMAGE)

    def test_avalanche_rpc_and_host_only_ethereum(self):
        private_url = "https://shared.us-east-1.getblock.io/fixture_AVAX-9"
        eth = "https://shared.eu-central-1.getblock.io/fixture_ETH-9/"
        for rpc in (release.PUBLIC_AVALANCHE_RPC, private_url, private_url + "/"):
            config = dict(CONFIG, CWALLET_AVALANCHE_RPC_URL=rpc, CWALLET_ETHEREUM_RPC_URL=eth)
            public, private = release.settings(config, Path("/fixture"), IMAGE)
            self.assertEqual(private["avalanche_rpc"], rpc)
            self.assertEqual(private["solana_rpc"], release.PUBLIC_RPC)
            self.assertNotIn(rpc, repr(public))
            self.assertNotIn(eth, repr((public, private)))
        for key in ("CWALLET_AVALANCHE_RPC_URL", "CWALLET_ETHEREUM_RPC_URL"):
            for bad in ("", "http://localhost", release.PUBLIC_RPC, eth + "more", private_url + "?key=x"):
                with self.assertRaisesRegex(ValueError, "^Invalid deployment input$"):
                    release.settings(dict(CONFIG, **{key: bad}), Path("/fixture"), IMAGE)
        with self.assertRaises(ValueError):
            release.settings(dict(CONFIG, CWALLET_ETHEREUM_RPC_URL=release.PUBLIC_AVALANCHE_RPC),
                             Path("/fixture"), IMAGE)

    def test_invalid_configuration(self):
        for field, value in (
            ("WAILLET_PROVIDER", "unknown"), ("OPENROUTER_MODEL", "bad model"),
            ("RETIRED_MODEL", ""), ("RETIRED_API_KEY", "fixture-old"),
            ("OPENROUTER_MODEL", "x" * 201), ("OPENROUTER_API_KEY", ""),
            ("WAILLET_DAILY_TOKEN_LIMIT", "0"), ("WAILLET_DAILY_TOKEN_LIMIT", "1" * 17),
            ("TELEGRAM_TOKEN", ""), ("TELEGRAM_CHAT_ID", ""),
        ):
            with self.assertRaises(ValueError):
                release.settings(dict(CONFIG, **{field: value}), Path("/fixture"), IMAGE)


class Activation(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.state = Path(folder.name)
        self.record = self.state / "current.json"
        self.config = Mock()
        self.config.stat.return_value.st_uid = 0
        self.config.stat.return_value.st_mode = 0o600
        self.config.read_text.return_value = "\n".join(f"{k}={v}" for k, v in CONFIG.items())
        self.enterContext(patch.object(release, "STATE", self.state))
        self.enterContext(patch.object(release, "ENV", self.config))
        self.enterContext(patch.object(sys, "path", sys.path.copy()))
        self.enterContext(patch.dict(sys.modules, receiver=receiver))
        self.verify = self.enterContext(patch.object(receiver, "verify", return_value=CLAIMS))
        self.command = self.enterContext(patch("subprocess.run"))
        self.chown = self.enterContext(patch("os.chown"))
        self.isolation = self.enterContext(patch("deploy.isolation.assert_runtime"))
        self.log = self.enterContext(patch("syslog.syslog"))

    def current(self):
        return json.loads(self.record.read_text())

    def receive(self, archive):
        release.deploy(["receive"], io.BytesIO(b"fixture-identity\n" + archive))

    def test_rpc_url_is_file_only_and_failure_cleans_candidate(self):
        rpc = "https://shared.us-east-1.getblock.io/fixture_secret_url/"
        avax = "https://shared.us-east-1.getblock.io/fixture_secret_avax/"
        eth = "https://shared.us-east-1.getblock.io/fixture_secret_eth/"
        self.config.read_text.return_value += (f"\nCWALLET_RPC_URL={rpc}\nCWALLET_AVALANCHE_RPC_URL={avax}"
                                               f"\nCWALLET_ETHEREUM_RPC_URL={eth}")
        self.receive(bundle())
        old = self.current()
        projected = Path(old["env"]["WAILLET_SECRETS"]) / "solana_rpc"
        self.assertEqual(projected.read_text(), rpc + "\n")
        self.assertEqual(stat.S_IMODE(projected.stat().st_mode), 0o400)
        self.chown.assert_any_call(projected, 10001, 10001)
        avax_file = projected.with_name("avalanche_rpc")
        self.assertEqual(avax_file.read_text(), avax + "\n")
        self.assertEqual(stat.S_IMODE(avax_file.stat().st_mode), 0o400)
        self.chown.assert_any_call(avax_file, 10001, 10001)
        self.assertEqual({p.name for p in projected.parent.iterdir()},
                         {"provider_key", "solana_rpc", "avalanche_rpc", "telegram_token", "telegram_chat_id"})
        self.assertNotIn("fixture_secret_", self.record.read_text())
        self.assertNotIn("fixture_secret_", repr(self.command.call_args_list))
        self.assertNotIn("fixture_secret_", repr(self.log.call_args_list))
        self.config.read_text.return_value += "?invalid"
        self.command.reset_mock()
        with self.assertRaisesRegex(ValueError, "^Invalid deployment input$"):
            release.deploy(["apply"], None)
        self.command.assert_not_called()
        self.assertEqual(self.current(), old)
        self.assertEqual(projected.read_text(), rpc + "\n")
        self.assertEqual(avax_file.read_text(), avax + "\n")
        self.assertEqual(set(self.state.iterdir()), {projected.parent, self.record})

    def test_verified_delivery_projection_and_replay(self):
        archive = bundle()
        image = "waillet-runtime:" + hashlib.sha256(archive).hexdigest()

        def inspect_context(args, **kw):
            self.assertEqual(kw["cwd"], release.ROOT)
            self.assertTrue(kw["check"])
            self.assertNotIn("fixture-", repr(kw["env"]))
            if args[:2] == ["docker", "build"]:
                self.assertEqual(args[2:-1], ["--network=none", "--pull=false", "-t", image])
                self.assertEqual(kw["env"], release.BASE)
                context = Path(args[-1])
                self.assertEqual({p.name for p in context.iterdir()}, set(NAMES + ["Dockerfile", "COFFER-LICENSE"]))
                self.assertEqual((context / "Dockerfile").read_bytes(),
                                 (release.ROOT / "deploy/runtime/Dockerfile").read_bytes())

        self.command.side_effect = inspect_context
        self.receive(archive)
        self.verify.assert_called_once_with("fixture-identity", archive)
        current = self.current()
        self.assertEqual(current["sha"], SHA)
        self.assertEqual(current["github"], {"identity": ["21", "42"], "serial": [8, 2], "run": "123"})
        self.assertEqual(current["env"]["WAILLET_IMAGE"], image)
        self.assertNotIn("fixture-", self.record.read_text())
        self.assertNotIn("fixture-", repr(self.log.call_args_list))
        self.assertIn("run 123", self.log.call_args.args[1])
        mount = Path(current["env"]["WAILLET_SECRETS"])
        self.assertEqual(set(self.state.iterdir()), {mount, self.record})
        self.assertEqual(stat.S_IMODE(mount.stat().st_mode), 0o700)
        _, secrets = release.settings(CONFIG, mount, image)
        for name, value in secrets.items():
            path = mount / name
            self.assertEqual(path.read_text(), value + "\n")
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o400)
            self.chown.assert_any_call(path, 10001, 10001)
        with self.assertRaises(FileExistsError):
            release.project(mount, secrets)
        commands = [c.args[0] for c in self.command.call_args_list[1:]]
        self.assertEqual(commands, [
            release.COMPOSE + ["up", "--no-build", "-d", "--wait", "db"],
            release.COMPOSE + ["run", "--rm", "--no-deps", "-T", "api", "cwallet-backend", "--check-provider"],
            release.COMPOSE + ["up", "--no-build", "--no-deps", "--force-recreate", "-d", "--wait",
                               "--wait-timeout", "65", "api", "telegram"],
        ])
        self.command.reset_mock()
        for change in ({}, {"run_number": "7", "run_attempt": "99"}, {"run_attempt": "1"},
                       {"run_number": "9", "repository_id": "22"},
                       {"run_number": "9", "repository_owner_id": "43"}):
            self.verify.return_value = dict(CLAIMS, **change)
            with self.assertRaises(ValueError):
                self.receive(archive)
        self.command.assert_not_called()
        self.assertEqual(self.current(), current)
        for change in ({"run_attempt": "3"}, {"run_number": "9", "run_attempt": "1"}):
            newer = release.validate_release(current["github"], dict(CLAIMS, **change))
            self.assertGreater(newer["serial"], current["github"]["serial"])

    def test_refuse_unverified_or_unframed_input(self):
        for line in (b"missing-newline", b"x" * (receiver.MAX_TOKEN + 1) + b"\n", b"\xff\n"):
            with self.assertRaises(ValueError):
                release.deploy(["receive"], io.BytesIO(line))
        self.verify.assert_not_called()
        self.verify.side_effect = ValueError
        with self.assertRaises(ValueError):
            self.receive(bundle())
        self.command.assert_not_called()
        self.assertEqual(list(self.state.iterdir()), [])

    def test_bootstrap_apply_and_replace(self):
        source = self.state / "fixture.tar.gz"
        source.write_bytes(bundle())
        release.deploy(["bootstrap", SHA, str(source)], None)
        first = self.current()
        self.assertIsNone(first["github"])
        self.assertIn("manual", self.log.call_args.args[1])
        self.command.reset_mock()
        release.deploy(["apply"], None)
        second = self.current()
        self.assertEqual(second["env"]["WAILLET_IMAGE"], first["env"]["WAILLET_IMAGE"])
        self.assertFalse(Path(first["env"]["WAILLET_SECRETS"]).exists())
        self.assertEqual(self.command.call_count, 3)
        self.receive(bundle(payload=ELF + b"new"))
        self.assertFalse(Path(second["env"]["WAILLET_SECRETS"]).exists())
        self.command.assert_called_with(["docker", "image", "rm", first["env"]["WAILLET_IMAGE"]],
                                        env=release.BASE, check=False)

    def test_invalid_inputs_before_execution(self):
        for args in (["typo"], ["bootstrap", "bad", "file"]):
            with self.assertRaises(ValueError):
                release.deploy(args, None)
        with self.assertRaises(ValueError):
            release.activate({}, "bad", IMAGE, None)
        for uid, mode in ((1000, 0o600), (0, 0o640), (0, 0o601)):
            self.config.stat.return_value.st_uid = uid
            self.config.stat.return_value.st_mode = mode
            with self.assertRaises(ValueError):
                release.activate({}, SHA, IMAGE, None)
        self.config.read_text.assert_not_called()
        self.command.assert_not_called()
        self.assertEqual(list(self.state.iterdir()), [])

    def test_failed_checks_and_first_start_remove_secrets(self):
        failure = subprocess.CalledProcessError(1, ["mock"])
        for step in (0, 1, 2):
            self.command.reset_mock()
            self.command.side_effect = [None] * step + [failure, None]
            with self.assertRaises(subprocess.CalledProcessError):
                release.activate({}, SHA, IMAGE, None)
            self.assertEqual(list(self.state.iterdir()), [])
            self.assertEqual(self.command.call_count, step + 1 + (step == 2))
            if step == 2:
                self.assertEqual(self.command.call_args.args[0], release.COMPOSE + ["stop", "api", "telegram"])
        self.log.assert_not_called()

    def test_rollback_never_restarts_a_retired_provider(self):
        old = {"env": {"WAILLET_PROVIDER": "retired"}}
        self.command.side_effect = [None, None, OSError(), None]
        with self.assertRaises(OSError):
            release.activate(old, SHA, IMAGE, None)
        self.assertEqual(self.command.call_args.args[0], release.COMPOSE + ["stop", "api", "telegram"])
        self.assertEqual(list(self.state.iterdir()), [])

    def test_isolation_failure_restores_old_release(self):
        self.receive(bundle())
        self.isolation.assert_called_once_with()
        old = self.current()
        old_files = set(self.state.iterdir())
        self.isolation.side_effect = ValueError
        with self.assertRaises(ValueError):
            release.activate(old, "b" * 40, IMAGE, None)
        self.assertEqual(self.command.call_args.kwargs["env"], {**release.BASE, **old["env"]})
        self.assertEqual(self.current(), old)
        self.assertEqual(set(self.state.iterdir()), old_files)
        self.log.assert_called_once()

    def test_recover_old_services_if_start_or_commit_fails(self):
        self.receive(bundle())
        old = self.current()
        old_files = set(self.state.iterdir())
        for at_save in (False, True):
            self.command.reset_mock()
            self.command.side_effect = None if at_save else [None, None, OSError(), None]
            with patch.object(release, "save", side_effect=OSError()), self.assertRaises(OSError):
                release.activate(old, "b" * 40, IMAGE, None)
            self.assertEqual(self.command.call_count, 4)
            self.assertEqual(self.command.call_args.kwargs["env"], {**release.BASE, **old["env"]})
            self.assertEqual(self.current(), old)
            self.assertEqual(set(self.state.iterdir()), old_files)
        self.log.assert_called_once()

    def test_entrypoint_requires_root_and_exclusive_lock(self):
        # Redirect both privileged paths before running the standalone entry point.
        def sandbox_path(name):
            if name == "/var/lib/waillet":
                return self.state
            if name == "/etc/waillet/.env":
                return self.config
            return Path(name)

        self.enterContext(patch("pathlib.Path", side_effect=sandbox_path))
        self.enterContext(patch("syslog.openlog"))
        umask = self.enterContext(patch("os.umask"))
        uid = self.enterContext(patch("os.geteuid", return_value=10001))
        lock = self.enterContext(patch("fcntl.flock", side_effect=BlockingIOError("fixture-sensitive")))
        self.enterContext(patch.object(sys, "argv", ["release.py", "receive"]))
        self.enterContext(patch.object(sys, "stdin", Mock(buffer=io.BytesIO(b"fixture-identity\n" + bundle()))))
        script = str(release.ROOT / "deploy/release.py")
        with self.assertRaisesRegex(SystemExit, "rejected: ValueError$"):
            runpy.run_path(script, run_name="__main__")
        lock.assert_not_called()
        uid.return_value = 0
        with self.assertRaisesRegex(SystemExit, "rejected: BlockingIOError$"):
            runpy.run_path(script, run_name="__main__")
        self.assertEqual(lock.call_args.args[1], release.fcntl.LOCK_EX | release.fcntl.LOCK_NB)
        self.assertNotIn("fixture-", repr(self.log.call_args_list))
        self.command.assert_not_called()
        lock.side_effect = None
        runpy.run_path(script, run_name="__main__")
        self.assertEqual(self.current()["sha"], SHA)
        self.assertEqual(umask.call_args_list, [call(0o077)] * 3)
