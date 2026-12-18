# CWallet Backend

Private Rust service for the CWallet Chrome extension. [Research and decisions](RESEARCH.md) cover custody, Solana mainnet, Avalanche C-Chain, provider selection, protocol sources and planned coverage. The client lives in a separate repository. No wallet credentials belong here.

## Run locally

Requires stable Rust, a dedicated PostgreSQL database and a configured model provider. Verified locally with PostgreSQL 16. The service listens on 127.0.0.1:8787 and applies [the initial schema](server/schema.sql) on startup. The database role needs permission to create the two tables and their indexes. Use a private Unix socket or a secured database connection. The current build uses a local PostgreSQL connection without a TLS driver.

```sh
cd server
createdb cwallet
export DATABASE_URL=postgresql:///cwallet
cargo run --locked
```

With the default profile, have Ollama running locally with `qwen3.5:4b-q4_K_M` installed. A deterministic balance, quote, position or action request does not need a model. Health check with `curl --fail -i http://127.0.0.1:8787/health`. Expect 204. No public deployment, reverse proxy, browser store publication or production credentials are configured.

## Change the model for everyone

Edit [server/agent.toml](server/agent.toml) or set CWALLET_CONFIG to a different TOML file and restart the process. Set provider and model to a supported pair. Supply credentials only in the backend process environment. Never commit secrets, paste login cookies or include a key in a URL.

| provider | Authentication | Request format |
|---|---|---|
| ollama | Loopback | /api/chat |
| openai | OPENAI_API_KEY | Chat Completions, store disabled |
| anthropic | ANTHROPIC_API_KEY | Messages API |
| openrouter | OPENROUTER_API_KEY | Chat Completions |
| gemini | GEMINI_API_KEY | Google compatibility endpoint |
| xai | XAI_API_KEY | Chat Completions |
| compatible | CWALLET_PROVIDER_KEY and a complete HTTPS endpoint field | OpenAI-compatible Chat Completions |

Each provider receives the current prompt, bounded recent context, relevant knowledge snippets and applicable public wallet data. Provider-side retention policies apply. No external thread IDs are used. Consumer subscriptions are not shared by this service. Provider contracts and API support differ. Local Ollama was exercised end to end. Cloud adapters were exercised with fixtures. Optional VYBE_API_KEY enables indexed positions. CWALLET_RPC_URL selects the backend's trusted mainnet endpoint.

## API

Requests and responses use JSON. The device is a random lowercase UUIDv4 per installation. The public Solana address identifies the wallet on both networks. The EVM address is public context only. Login never authorizes a transaction.

1. POST /v1/challenge with `{address, device}`. Expect a lowercase 32-character hexadecimal nonce, valid for 60 seconds. In the unlocked client reconstruct the UTF-8 message below with LF separators and no final newline. Sign it locally using the Solana Ed25519 key. Never sign arbitrary bytes returned by a service.
2. POST /v1/login with `{address, device, nonce, signature}`. Use standard base64 for the 64-byte signature. Expect `{token, session, history}`. Each history entry is an array containing a user message and the assistant response.
3. Send `Authorization: Bearer <token>` to GET /v1/wallet, POST /v1/chat and POST /v1/reset. The HS256 JWT expires in 15 minutes. A process restart rotates its in-memory signing key. Authenticate again to resume the current PostgreSQL conversation.
4. GET /v1/wallet reads SOL, classic SPL and Token-2022 raw amounts by program and mint. POST /v1/chat accepts `{session, message, chain}` with chain defaulting to solana. Set chain to avalanche and include evm_address for Avalanche. The response has session, answer, and optional plan and action fields. The model generates plain text only.
5. POST /v1/reset replaces the active chat ID, deletes its live history and invalidates late replies. Discard local proposals when resetting or changing wallet or chain. The service keeps at most six pairs for 24 hours of inactivity per address and device. An expiry job runs every minute. Backups and WAL may outlive application-level deletion.

```text
CWallet login v1
Network: solana:mainnet
Audience: cwallet-agent
Address: <address>
Device: <device>
Nonce: <nonce>
```

Errors include 400 invalid input, 401 authentication required, 409 replaced chat or stale revision, 413 oversized request, 429 quota, 502 invalid upstream, 503 storage unavailable and 504 timeout. One process allows 2 concurrent chats, 5 per minute and 30 per day for the same address or peer network, and global limits of 20 per minute and 1,000 per day. Reads and authentication share a separate budget. Limits reset on process restart. An edge proxy and shared quotas are required before horizontal scaling. Untrusted forwarding headers are ignored. Avoid request-body and bearer-token logging.

## Actions and limitations

- Balance, Positions, Kamino positions [market], Pools &lt;exact symbol or mint&gt;, Quote 0.1 SOL to USDC. Coffer MCP provides positions, discovery, metrics and quotes. Jupiter supplies a second quote. Kamino defaults to the primary market. Other DEX coverage depends on the configured indexer. A partial response identifies unavailable sources.
- Send 0.1 SOL to &lt;address&gt; or Send 1 &lt;mint&gt; to &lt;address&gt; creates an unsigned transfer proposal. SPL requires existing associated accounts. Token-2022 balances are read-only for ordinary transfers. The server cannot sign or broadcast.
- Protocol requests return a typed action selector. The separate wallet reconstructs the operation from the original command, checks the allowlisted route and accounts, simulates and displays the actual bytes for local approval. Supported families include Coffer swap, add, remove and create, Jupiter swap, Kamino supply, borrow, repay and withdraw, plus Avalanche Aave and Uniswap commands. No arbitrary model-generated transaction, arbitrary external tool, or EVM signing request is accepted here.
- The knowledge snapshot includes 566 records from four Coffer IDLs in @coffer_so/sdk 2.2.0. Rebuild with `python3 server/knowledge/index.py /path/to/verified-sdk-package`. Check the package version and integrity first. Inspect the diff, update notices and rerun tests before a deployment. Retrieval uses deterministic name and term matching. The snapshot does not verify deployed bytecode.

## Verification

Run the following from the repository root as an unprivileged user with PostgreSQL tools, Z3 and Python 3 on PATH. The test script starts a disposable private Unix-socket cluster. The tests use loopback fixtures, require no external credentials and do not send transactions.

```sh
./server/check.sh
cargo fmt --manifest-path server/Cargo.toml --check
cargo clippy --manifest-path server/Cargo.toml --locked --all-targets -- -D warnings
python3 proofs/check.py
```

[Proof scope](proofs/README.md) lists assumptions. The models cover session updates, nonce replay and unsigned transfer fields. They do not establish client security, contract safety or production readiness. Use a fresh unfunded wallet during development. An independent custody audit remains outstanding.
