# Waillet backend security changes

This document covers the five backend findings in the December 18, 2026 review. The Chrome client has a separate release cycle. No client change is needed for these server controls.

## WLT-004 · Protect registered clients

The service accepts normal signed wallet logins without an invitation. A login proves control of an address. It does not grant access to the reserved budget. The server checks its own expiring enrollment table against the JWT's verified Solana signer on every valid chat turn. The device, chosen Avalanche account, headers, user text and model have no way to opt in.

| Caller | Share of UTC daily token cap | Per-process chat capacity |
|---|---|---|
| Anonymous FAQ | At most 35% | Separate four-request pool and [public limits](../SPEC.md#faq-limits-and-failures) |
| Unregistered signer | At most 40% | All guest signers share 1 slot, 15 turns per minute and 750 per rolling day by default. Demo allows 2 slots, 60 per minute and 3,000 per rolling day. |
| Enrolled signer | May use the last 25% and any other unused capacity | All signers share 2 slots, 20 turns per minute and 1,000 per rolling day by default. Demo allows 4 slots, 80 per minute and 4,000 per rolling day. |

An open-tier reservation also has to fit below 75% of **all** measured usage plus outstanding reservations. PostgreSQL serializes these checks, including after process restarts. An abandoned or unmeasured call retains its reservation. An overrun is recorded at actual usage. The budget limits new admissions and cannot guarantee an external invoice. Configure a separate billing limit with the inference provider. At upgrade, existing usage remains in the aggregate and the two new tier columns start at zero. They count new admissions from deployment onward.

Guest calls can occupy at most half the concurrent wallet slots. The [wallet limits](../SPEC.md#throttling) apply to the same Solana signer across devices, JWTs, networks, chains and resets. PostgreSQL enforces two turns per rolling minute by default or a two-second cooldown with `WAILLET_DEMO_LIMITS=1`. The additional rolling IP quota separates enrolled traffic from guest traffic, including on shared NATs. Authentication has its own limits. Stale sessions and invalid chat inputs cannot consume chat turns. An invalid FAQ request cannot consume valid FAQ capacity. Only valid requests can reach the model. The FAQ uses no enrollment, JWT or session.

Registration protects capacity once the wallet has authenticated. It does not guarantee availability of public challenge issuance, login, the network, the database, shared RPC providers or upstream credits during outages or denial of service. The Telegram bot remains read-only. Alerts are operational signals and cannot authorize account changes.

### Enroll a public signer on the production host

Only an operator with access to the database can grant or revoke access. Verify the public Solana address with the intended wallet owner. Use only a **public** address. The command accepts a single address on stdin and a grant duration of 1–90 days. No private key, mnemonic, token or API key is needed. The stored identifier is SHA-256 of the canonical base58 public address. This is pseudonymous data.

~~~sh
cd /opt/waillet
read -r -p "Public Solana address " signer
printf '%s\n' "$signer" | python3 -I deploy/enrollment.py grant --days 30
printf '%s\n' "$signer" | python3 -I deploy/enrollment.py status
~~~

Status returns t while active and f otherwise. A repeated grant replaces the expiry. The next valid turn sees a revocation. No restart is required.

~~~sh
printf '%s\n' "$signer" | python3 -I deploy/enrollment.py revoke
unset signer
~~~

An empty table still reserves the last 25%. Never auto-enroll users on first login or import all chat addresses. The database sweep removes expired grants. The [resource controls](../deploy/README.md) must be installed on the host as well as in Git.

## WLT-005 · Sensitive text

The FAQ and chat validate full user input before admission or external reads. The guard checks original and normalized text, including punctuation and numeric list separators. It rejects six consecutive English BIP-39 words or twelve overall. Historical user turns pass through the same filter before reuse. Model explanations use six consecutive or twelve within any eighteen words to limit false positives in longer explanations. Heuristics cannot recognize every secret, language or obfuscation. Never send recovery material to this service.

## WLT-001 and WLT-002 · Runtime

[Compose](../compose.yaml) sets CPU, memory, process and file descriptor limits for all three services, including local development. [Runtime checks](../deploy/isolation.py) verify the container limits on activation. The Dockerfile frontend, Rust builder, Debian and PostgreSQL are pinned by digest. Upgrades require reviewing, testing and repinning the exact images. See [Docker resource controls](https://docs.docker.com/reference/compose-file/services/) and [image pinning](https://docs.docker.com/build/building/best-practices/#pin-base-image-versions).

## WLT-003 · Dependencies

The [advisory inventory](DEPENDENCY_SECURITY.md) records the affected configurations and the remaining maintenance warning. The release workflow checks reviewed versions, compiler and feature assumptions and detects new RustSec and backend npm findings. A weekly scan checks the default branch.
