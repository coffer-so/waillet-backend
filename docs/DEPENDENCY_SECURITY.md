# Backend dependency review

WLT-003 was reviewed on 2026-12-18. The backend maintainers own this inventory. The [dependency workflow](../.github/workflows/dependency-security.yml) checks pull requests, pushes to main and the default branch every Monday at 06:27 UTC. It can also run manually. It has read-only repository access. The [release workflow](../.github/workflows/deploy.yml) waits for both these checks and the application build before the OIDC delivery job can run.

## RustSec inventory

The [release build](../Dockerfile) uses stable Rust 1.92 on Linux amd64. The [manifest](../server/Cargo.toml) disables SQLx default features and selects PostgreSQL. The lockfile includes optional dependencies. The release graph includes build and development edges because the smoke example ships with the API and Telegram binaries.

| Advisory and locked version | Release exposure | Follow-up |
| --- | --- | --- |
| [RUSTSEC-2026-0620](https://rustsec.org/advisories/RUSTSEC-2026-0620.html) · curve25519-dalek 4.1.3 | Active via ed25519-dalek 2.2.0 and solana-pubkey 2.4.0. In 4.1.3 the affected AVX-512 backend requires nightly compilation. The stable builder excludes it. | Reassess before changing compiler, target or build flags. Track both parent crates for support of 5.1.0 or later. Retest login signatures and Solana address derivation. |
| [RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459.html) · libsqlite3-sys 0.30.1 | SQLx 0.8.6 locks sqlx-sqlite. Neither SQLite crate appears in the release tree. | Keep SQLite disabled. Require the fixed bundled SQLite through libsqlite3-sys 0.39.0 or later before enabling it. |
| [RUSTSEC-2023-0071](https://rustsec.org/advisories/RUSTSEC-2023-0071.html) · rsa 0.9.10 | SQLx 0.8.6 locks sqlx-mysql. Both sqlx-mysql and rsa are absent from the release tree. | Keep MySQL disabled. Review any new RSA path and require rsa 0.10.0 or later. |
| [RUSTSEC-2025-0141](https://rustsec.org/advisories/RUSTSEC-2025-0141.html) · bincode 1.3.3 | Active maintenance warning. Solana message and instruction serialization uses this format. Backend tests also decode fixtures with it. | No patched version. Track Solana's serializer migration and verify exact unsigned message bytes and signatures before switching. |

## Reproduce and respond

Run from the repository root with Python 3, Rustup, Cargo and npm. The RustSec and npm scans require network access.

```sh
rustup toolchain install 1.92.0 --profile minimal
cargo install cargo-audit --version 0.23.0 --locked
python3 -B tools/check_dependencies.py
npm audit --prefix tools/playground --package-lock-only --ignore-scripts --audit-level=low
python3 -B -m unittest discover -s tests -p dependency_security.py
```

The [checker](../tools/check_dependencies.py) compares the unfiltered RustSec scan with exact advisory, kind, crate and version tuples. It rejects changed findings, filtered reports, unexpected database drivers and changes to the reviewed build settings. A raw `cargo audit --file server/Cargo.lock` currently exits 1 with three vulnerabilities and one maintenance warning. The separate npm job covers the backend's local [playground](../tools/playground/package.json) only. Its nine locked dependencies had zero reported vulnerabilities on the review date.

On failure, inspect the raw report. Trace a Rust dependency with `cargo +1.92.0 tree --locked --manifest-path server/Cargo.toml --target x86_64-unknown-linux-gnu --edges normal,build,dev -i CRATE`. For npm, inspect the dependency chain with `npm ls --prefix tools/playground --package-lock-only --all`. Record the affected version, active path, mitigation and upgrade plan in the review. Apply a compatible fix when available, rerun the affected tests and remove resolved entries from both the table and checker. Review changes to build flags, target, toolchain or database features before release. Never suppress new findings by advisory ID alone.
