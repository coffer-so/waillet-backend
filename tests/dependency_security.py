"""Offline regression tests for the RustSec inventory and release assumptions."""
from contextlib import redirect_stdout
import io
import json
import runpy
import subprocess
import unittest
from unittest.mock import patch

from tools import check_dependencies as audit


def alert(number, name, version):
    return {"package": {"name": name, "version": version}, "advisory": {"id": f"RUSTSEC-{number}"}}


def report():
    return {
        "settings": {"ignore": [], "target_arch": [], "target_os": [], "severity": None,
                     "informational_warnings": ["unmaintained", "unsound", "notice"]},
        "database": {"advisory-count": 1662},
        "vulnerabilities": {"found": True, "count": 3, "list": [
            alert("2026-0620", "curve25519-dalek", "4.1.3"),
            alert("2026-0459", "libsqlite3-sys", "0.30.1"),
            alert("2023-0071", "rsa", "0.9.10"),
        ]},
        "warnings": {"unmaintained": [alert("2025-0141", "bincode", "1.3.3")]},
    }


TREE = "cwallet-backend v0.1.0\ncurve25519-dalek v4.1.3\nbincode v1.3.3\nsqlx-postgres v0.8.6\n"
DOCKER = (audit.ROOT / "Dockerfile").read_text()
DEPLOY = (audit.ROOT / ".github/workflows/deploy.yml").read_text()


class DependencySecurity(unittest.TestCase):
    def test_scanner_contract_and_current_release(self):
        result = subprocess.CompletedProcess([], 1, json.dumps(report()))
        output = io.StringIO()
        with patch("subprocess.check_output", return_value=TREE) as tree, \
                patch("subprocess.run", return_value=result) as scan, redirect_stdout(output):
            runpy.run_path(audit.__file__, run_name="__main__")
        self.assertIn("x86_64-unknown-linux-gnu", tree.call_args.args[0])
        self.assertIn("--locked", tree.call_args.args[0])
        self.assertIn("normal,build,dev", tree.call_args.args[0])
        self.assertEqual(scan.call_args.args[0], ["cargo", "audit", "--json", "--file", "server/Cargo.lock"])
        self.assertEqual(output.getvalue().count("Reviewed "), 4)

    def test_scanner_failure_never_accepted(self):
        for status, data, error in [(2, json.dumps(report()), subprocess.CalledProcessError),
                                    (1, "", json.JSONDecodeError), (0, "{}", KeyError)]:
            with patch("subprocess.check_output", return_value=TREE), \
                    patch("subprocess.run", return_value=subprocess.CompletedProcess([], status, data)), \
                    self.assertRaises(error):
                audit.main()

    def test_inventory_drift(self):
        for field in ("version", "name", "id"):
            data = report()
            row = data["vulnerabilities"]["list"][0]
            row["advisory" if field == "id" else "package"][field] = "changed"
            with self.assertRaisesRegex(ValueError, "Unreviewed alerts"):
                audit.check_report(data)
        for warnings in [{}, {"yanked": [{"package": {"name": "yanked", "version": "1"}}]},
                         {"unsound": report()["warnings"]["unmaintained"]}]:
            data = report()
            data["warnings"] = warnings
            with self.assertRaises(ValueError):
                audit.check_report(data)
        data = report()
        data["vulnerabilities"]["list"].append(alert("2026-9999", "rsa", "0.9.10"))
        data["vulnerabilities"]["count"] += 1
        with self.assertRaisesRegex(ValueError, "2026-9999"):
            audit.check_report(data)

    def test_reject_filtered_or_incomplete_scans(self):
        for section, key, value in [("settings", "ignore", ["RUSTSEC-2026-0620"]),
                                    ("settings", "target_arch", ["aarch64"]),
                                    ("settings", "target_os", ["linux"]),
                                    ("settings", "severity", "high"),
                                    ("settings", "informational_warnings", []),
                                    ("database", "advisory-count", 0),
                                    ("vulnerabilities", "count", 0), ("vulnerabilities", "found", False)]:
            data = report()
            data[section][key] = value
            with self.assertRaisesRegex(ValueError, "Incomplete or filtered"):
                audit.check_report(data)

    def test_detect_new_release_paths(self):
        for name in ("rsa", "libsqlite3-sys", "sqlx-sqlite", "sqlx-mysql"):
            with self.assertRaises(ValueError):
                audit.check_release(TREE + name + " v0.1.0", DOCKER, DEPLOY)
        with self.assertRaises(ValueError):
            audit.check_release("", DOCKER, DEPLOY)
        for change in (DOCKER.replace("rust:1.92", "rust:nightly"),
                       DOCKER.replace("--locked", "--all-features"),
                       DOCKER + "\nENV RUSTFLAGS='--cfg nightly'"):
            with self.assertRaises(ValueError):
                audit.check_release(TREE, change, DEPLOY)
        with self.assertRaises(ValueError):
            audit.check_release(TREE, DOCKER, DEPLOY.replace("linux/amd64", "linux/arm64"))


if __name__ == "__main__":
    unittest.main()
