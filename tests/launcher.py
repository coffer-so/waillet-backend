"""Offline CLI checks. Run with python3 tests/launcher.py."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

LAUNCHER = Path(__file__).resolve().parents[1] / "waillet"
STUB = r'''#!/bin/bash
name=${0##*/}
case "$* $(export -p)" in
    *fixture-canary*) echo unsafe-credential-transport >> "$HOME/calls"; exit 91 ;;
esac
if [[ "$name" == docker && "$1" == context ]]; then echo "$ENDPOINT"; fi
printf '%s %s | %s %s %s %s\n' "$name" "$*" "$WAILLET_PROVIDER" "$WAILLET_MODEL" \
    "$WAILLET_KEY_NAME" "${WAILLET_KEY_PATH##*/}" >> "$HOME/calls"
'''


class Launcher(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.config = self.home / ".config/waillet"
        self.config.mkdir(parents=True)
        for name in ("dirname", "id", "stat", "awk"):
            (self.home / name).symlink_to(shutil.which(name))
        for name in ("docker", "curl", "ollama"):
            cmd = self.home / name
            cmd.write_text(STUB)
            cmd.chmod(0o700)
        # Keep the absolute macOS Keychain command unreachable even on regressions.
        self.launcher = self.home / "waillet"
        self.launcher.write_text(LAUNCHER.read_text().replace("/usr/bin/security", "forbidden"))
        self.launcher.chmod(0o700)

    def fixture(self, name, mode=0o600):
        path = self.config / name
        path.write_text("fixture-canary\n")
        path.chmod(mode)

    def invoke(self, *args, error=None, **extra):
        trace = self.home / "calls"
        trace.write_text("")
        env = dict(PATH=str(self.home), HOME=str(self.home), ENDPOINT="unix:///fixture.sock")
        result = subprocess.run([self.launcher, *args], env={**env, **extra}, timeout=5,
                                text=True, capture_output=True)
        calls = trace.read_text()
        self.assertNotIn("fixture-canary", result.stdout + result.stderr + calls)
        self.assertNotIn("unsafe-credential-transport", calls)
        if error is None:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(error, result.stderr)
            self.assertNotIn(" up -d", calls)
            self.assertNotIn("docker compose", calls)
        return calls

    def test_local_default(self):
        calls = self.invoke("up")
        self.assertIn("ollama show qwen3.5:4b-q4_K_M", calls)
        self.assertIn("build api | ollama qwen3.5:4b-q4_K_M", calls)
        self.assertNotIn("compose.credential.yaml", calls)
        self.assertNotIn("no-deps telegram", calls)
        self.assertIn("http://127.0.0.1:8787/ready", calls)

    def test_private_server_env_selects_openrouter_only(self):
        self.fixture("openrouter_api_key")
        env = self.home / "server/.env"
        env.parent.mkdir()
        env.write_text("OPENROUTER_API_KEY=fixture-canary\n")
        env.chmod(0o644)
        self.invoke("up", error="mode 600")
        env.chmod(0o600)
        calls = self.invoke("up")
        self.assertIn("compose.credential.yaml build api | openrouter "
                      "deepseek/deepseek-v4.1-flash OPENROUTER_ENV_FILE .env", calls)
        self.assertNotIn("compose.keychain.yaml", calls)
        self.assertNotIn("ollama show", calls)
        self.assertIn("openrouter custom OPENROUTER_ENV_FILE .env",
                      self.invoke("up", "openrouter", "custom"))
        local = self.invoke("up", "ollama")
        self.assertIn("ollama show", local)
        self.assertNotIn("compose.credential.yaml", local)
        self.fixture("venice_api_key")
        self.assertIn("venice deepseek-v4-1-flash-1214 VENICE_API_KEY_FILE", self.invoke("up", "venice"))
        (self.home / ".env").write_text("WAILLET_PROVIDER=venice\n")
        self.assertIn("venice deepseek-v4-1-flash-1214 VENICE_API_KEY_FILE", self.invoke("up"))
        (self.home / ".env").unlink()
        self.assertIn("VENICE_API_KEY_FILE venice_api_key",
                      self.invoke("up", "venice", "model"))
        env.unlink()
        env.symlink_to(self.config / "openrouter_api_key")
        self.invoke("up", error="Invalid openrouter credential")
        env.unlink()
        env.symlink_to(self.home / "missing")
        self.invoke("up", error="Invalid openrouter credential")

    def test_file_profiles_and_optional_bot(self):
        for provider, model in [("openrouter", "family/model"), ("venice", "model")]:
            with self.subTest(provider=provider):
                self.fixture(provider + "_api_key")
                if provider == "venice":
                    self.fixture("telegram_token")
                    self.fixture("telegram_chat_id")
                calls = self.invoke("up", provider, model)
                self.assertIn("compose.credential.yaml build api", calls)
                self.assertIn(f"{provider} {model} {provider.upper()}_API_KEY_FILE "
                              f"{provider}_api_key", calls)
                self.assertIn("--force-recreate", calls)
                self.assertNotIn("compose.keychain.yaml", calls)
                self.assertEqual("no-deps telegram" in calls, provider == "venice")

    def test_provider_precedence_and_credential_separation(self):
        self.fixture("venice_api_key")
        router = self.home / "server/.env"
        router.parent.mkdir()
        router.write_text("OPENROUTER_API_KEY=fixture-canary\n")
        router.chmod(0o600)
        root = self.home / ".env"
        root.write_text("# WAILLET_PROVIDER=ollama\nOTHER=$(echo ran > marker)\n")
        self.assertIn("OPENROUTER_ENV_FILE .env", self.invoke("up"))
        self.assertFalse((self.home / "marker").exists())
        root.write_bytes(b"COMPOSE_PROFILES=telegram\r\nWAILLET_PROVIDER=venice\r\n")
        venice = self.invoke("up")
        self.assertIn("VENICE_API_KEY_FILE venice_api_key", venice)
        self.assertNotIn("OPENROUTER_ENV_FILE", venice)
        exported = self.invoke("up", WAILLET_PROVIDER="openrouter")
        self.assertIn("OPENROUTER_ENV_FILE .env", exported)
        self.assertNotIn("VENICE_API_KEY_FILE", exported)
        cli = self.invoke("up", "ollama", WAILLET_PROVIDER="openrouter")
        self.assertIn("ollama show", cli)
        self.assertNotIn("compose.credential.yaml", cli)
        root.write_text("WAILLET_PROVIDER=ollama\n")
        self.assertIn("ollama show", self.invoke("up"))
        self.assertIn("VENICE_API_KEY_FILE", self.invoke("up", WAILLET_PROVIDER="venice"))
        self.assertIn("VENICE_API_KEY_FILE", self.invoke("up", "venice"))
        root.write_text("WAILLET_PROVIDER=openrouter\n")
        self.assertIn("OPENROUTER_ENV_FILE .env", self.invoke("up"))

    def test_invalid_provider_settings_fail_closed(self):
        root = self.home / ".env"
        for value in ["", "'venice'", "${SHELL}", "$(echo ran > marker)",
                      "venice\nWAILLET_PROVIDER=ollama", " ollama"]:
            with self.subTest(value=value):
                root.write_text(f"WAILLET_PROVIDER={value}\n")
                self.invoke("up", error="one literal WAILLET_PROVIDER")
        self.assertFalse((self.home / "marker").exists())
        root.write_text("WAILLET_PROVIDER=unknown\n")
        self.invoke("up", error="Unknown provider")
        self.invoke("up", WAILLET_PROVIDER="", error="Unknown provider")
        root.unlink()
        root.symlink_to(self.home / "missing")
        self.invoke("up", error="Invalid root")

    def test_selected_provider_never_falls_back_to_another_key(self):
        self.fixture("openrouter_api_key")
        (self.home / ".env").write_text("WAILLET_PROVIDER=venice\n")
        self.invoke("up", error="Missing")
        self.fixture("venice_api_key", 0o400)
        self.assertIn("VENICE_API_KEY_FILE venice_api_key", self.invoke("up"))
        key = self.config / "venice_api_key"
        key.unlink()
        key.symlink_to(self.config / "openrouter_api_key")
        self.invoke("up", error="Invalid venice credential")
        self.assertIn("OPENROUTER_API_KEY_FILE", self.invoke("up", "openrouter"))

    def test_invalid_inputs_before_build(self):
        self.invoke("up", "ollama", "-flag", error="Invalid model")
        self.invoke("up", "unknown", error="Unknown provider")
        self.invoke("up", "venice", error="Missing")
        self.invoke("up", "venice", "model", error="Missing")
        self.fixture("venice_api_key", 0o644)
        self.invoke("up", "venice", "model", error="mode 600")
        self.fixture("telegram_token")
        self.invoke("up", error="Both Telegram files")

    def test_remote_docker_refused(self):
        self.invoke("up", DOCKER_HOST="tcp://example.invalid", error="local Docker")
        self.invoke("up", DOCKER_HOST="unix:///local", DOCKER_CONTEXT="remote",
                    ENDPOINT="ssh://example.invalid", error="local Docker")

    def test_stop_keeps_data(self):
        calls = self.invoke("stop")
        self.assertIn("--profile telegram stop", calls)
        for op in (" down", " -v ", "--volumes", " rm "):
            self.assertNotIn(op, calls)


if __name__ == "__main__":
    unittest.main()
