"""Check the full RustSec report against the reviewed Linux release graph."""
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
# Keep this exact inventory in sync with docs/DEPENDENCY_SECURITY.md.
REVIEWED = {
    ("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek", "4.1.3"),
    ("vulnerability", "RUSTSEC-2026-0459", "libsqlite3-sys", "0.30.1"),
    ("vulnerability", "RUSTSEC-2023-0071", "rsa", "0.9.10"),
    ("unmaintained", "RUSTSEC-2025-0141", "bincode", "1.3.3"),
}


def check_report(report):
    settings = report["settings"]
    vulnerabilities = report["vulnerabilities"]
    entries = vulnerabilities["list"]
    if (settings["ignore"] or settings["target_arch"] or settings["target_os"]
            or settings["severity"] is not None
            or set(settings["informational_warnings"]) != {"unmaintained", "unsound", "notice"}
            or report["database"]["advisory-count"] < 1
            or vulnerabilities["count"] != len(entries)
            or vulnerabilities["found"] != bool(entries)):
        raise ValueError("Incomplete or filtered RustSec scan")

    findings = [("vulnerability", item) for item in entries]
    for kind, warnings in report["warnings"].items():
        findings.extend((kind, item) for item in warnings)
    rows = []
    for kind, item in findings:
        package = item["package"]
        # A yanked crate may have no associated RustSec advisory.
        identifier = (item.get("advisory") or {}).get("id", "no-id")
        rows.append((kind, identifier, package["name"], package["version"]))
    if len(rows) != len(REVIEWED) or set(rows) != REVIEWED:
        raise ValueError(f"Unreviewed alerts {sorted(set(rows) - REVIEWED)}. "
                         f"Retire or reassess {sorted(REVIEWED - set(rows))}. "
                         "See docs/DEPENDENCY_SECURITY.md")


def check_release(tree, dockerfile, deploy):
    packages = {line.split()[0] for line in tree.splitlines()}
    inactive = packages & {"rsa", "libsqlite3-sys", "sqlx-mysql", "sqlx-sqlite"}
    if inactive or not {"cwallet-backend", "sqlx-postgres", "curve25519-dalek", "bincode"} <= packages:
        raise ValueError(f"Review the PostgreSQL dependency graph. Unexpected paths {sorted(inactive)}")
    if (not re.search(r"^FROM rust:1\.92-slim-bookworm@sha256:[a-f0-9]{64} AS build$", dockerfile, re.M)
            or "docker build --platform linux/amd64 -t waillet-build ." not in deploy
            or "cargo build --locked --release --bin cwallet-backend --bin telegram --example smoke &&" not in dockerfile
            or re.search(r"nightly|rustflags|rustc_bootstrap|rustup|--features|--all-features", dockerfile, re.I)):
        raise ValueError("Recheck the stable compiler, release target and AVX-512 advisory")


def main():
    # The smoke example also ships, so retain development edges.
    tree = subprocess.check_output([
        "cargo", "+1.92.0", "tree", "--manifest-path", "server/Cargo.toml",
        "--locked", "--target", "x86_64-unknown-linux-gnu", "--edges", "normal,build,dev",
        "--prefix", "none", "--format", "{p}",
    ], cwd=ROOT, text=True)
    check_release(tree, (ROOT / "Dockerfile").read_text(),
                  (ROOT / ".github/workflows/deploy.yml").read_text())
    result = subprocess.run(["cargo", "audit", "--json", "--file", "server/Cargo.lock"],
                            cwd=ROOT, stdout=subprocess.PIPE, text=True)
    # cargo-audit exits 1 on vulnerability findings and 2 on scanner errors.
    if result.returncode not in (0, 1):
        result.check_returncode()
    check_report(json.loads(result.stdout))
    for row in sorted(REVIEWED):
        print("Reviewed", *row)


if __name__ == "__main__":
    main()
