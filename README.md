# Waillet Backend

Standalone Rust service for the Waillet Chrome extension. It has its own process, database, Docker project and credentials. CWallet wire identifiers remain stable for existing clients. [Research and decisions](RESEARCH.md) cover custody, Solana mainnet, Avalanche C-Chain, provider selection, protocol sources and planned coverage. The client lives in a separate repository. No wallet credentials belong here.

Production at **`https://waillet-be.coffer.so`** uses Venice with `deepseek-v4-1-flash-1214`. See [server setup and deployment](deploy/README.md) and [Venice costs and limits](deploy/INFERENCE.md).

**[Full backend specification and runnable client](SPEC.md)** · [HTTP contract](SPEC.md#http-contract) · [Action selectors](SPEC.md#action-selectors-and-avalanche) · [Transfer plans](SPEC.md#unsigned-solana-transfer-plans) · [Errors](SPEC.md#errors-and-recovery)

**[Wallet UI v1 integration](docs/WALLET_UI.md)** · [Schema](docs/wallet-ui.schema.json) · [Examples](docs/examples/) · [Refresh the shared reference](tools/knowledge/README.md)

The [security and enrollment guide](docs/SECURITY_REMEDIATION.md) covers signed clients, separate token budgets and deployment checks. See also the [dependency review](docs/DEPENDENCY_SECURITY.md).

## Ask the public Coffer FAQ

Send one question without a wallet, JWT or API key. Each request is independent.

```sh
curl -i https://waillet-be.coffer.so/v1/coffer/faq \
  -H 'Content-Type: application/json' \
  --data '{"question":"What does a Coffer LP token represent?"}'
```

A successful response contains only `answer`. Send up to 600 Unicode characters. Allow 5 seconds between accepted requests per IP, up to 60 per IP in a rolling hour and 50 overall in a rolling minute. On 429 read `Retry-After` in seconds. Invalid questions, malformed requests and rejected encodings spend no FAQ quota. Admitted calls still count on upstream errors or disconnects. The FAQ uses public Coffer data, supports comparisons with Meteora and cannot access a wallet or prepare a transaction. See the [browser example, quotas and privacy rules](SPEC.md#public-coffer-faq).

## Try the production chat

With Node.js 22+, run `npm ci --prefix tools/playground --ignore-scripts` followed by `node tools/playground/server.mjs` and open [127.0.0.1:4178](http://127.0.0.1:4178/). The [local playground](tools/playground/README.md) creates a disposable wallet, authenticates with the real backend and keeps its JWT in memory. Use `Balance`, `Positions` or `What is a Coffer pool?`. On Avalanche, try `swap 0.5 AVAX to native USDC with 1% slippage`. Sign a test swap locally with the disposable demo key. Never fund this address. The playground cannot broadcast.

## Quick start on macOS

Use Docker Desktop with Compose 2.24 or newer. For hosted inference, configure [OpenRouter or Venice](#cloud-credentials) before the first launch. For on-device inference, install [Ollama](https://ollama.com/download/mac). No native Rust, PostgreSQL, wallet extension or blockchain funds are needed to run the Docker stack.

```sh
git clone --branch main git@github.com:coffer-so/waillet-backend.git
cd waillet-backend
open -a Docker
docker info
./waillet up
./waillet smoke
```

Wait for Docker Desktop to finish starting before running the last three commands. In an existing checkout, run them from its root. The launcher builds the Rust image, starts an isolated PostgreSQL database and API, and enables the Telegram watcher if both private files exist. Without an explicit selection, a private `server/.env` selects OpenRouter. Without that file the default is Ollama. In Ollama mode the launcher reuses the local process or starts one on loopback and downloads the model if absent (several GB). Docker Desktop connects to it through the host gateway.

Point the separate wallet at **`http://127.0.0.1:8787`**. The client should use the versioned [wallet API](#api). No model key belongs in the wallet.

| Command | Expected result |
|---|---|
| `./waillet up` | Use the configured provider, defaulting to OpenRouter with `server/.env` or Ollama without it |
| `./waillet up ollama` | Select local `qwen3.5:4b-q4_K_M` even with OpenRouter configured |
| `./waillet up ollama MODEL_ID` | Run another installed or pullable Ollama model |
| `./waillet up openrouter` | Select OpenRouter with `deepseek/deepseek-v4.1-flash` |
| `./waillet up openrouter MODEL_ID` | Select another [OpenRouter model](https://openrouter.ai/models) |
| `./waillet up venice` | Use Venice with `deepseek-v4-1-flash-1214` |
| `./waillet up venice MODEL_ID` | Select a [Venice text model](https://docs.venice.ai/api-reference/endpoint/models/list) available to the account |
| `./waillet status` | Container health, API readiness and selected profile |
| `./waillet smoke` | Exercise one real model request using a disposable identity |
| `./waillet logs api` | Last 60 API log entries. Also accepts `db` and `telegram` |
| `./waillet stop` | Stop Waillet containers, keeping volumes and the host Ollama process |
| `./waillet test` | Run native checks with the [development prerequisites](#verification) |

To persist a local provider, add one literal line to the root `.env` and run `./waillet up`. Choose `WAILLET_PROVIDER=openrouter`, `WAILLET_PROVIDER=venice` or `WAILLET_PROVIDER=ollama`. Keep any Telegram settings intact. The launcher checks the command argument first, then the exported `WAILLET_PROVIDER`, the root `.env` and finally automatic selection.

Run the same `up` command again after a code update or credential rotation. Switching providers affects all wallets. API restarts invalidate tokens and require a new signed login. PostgreSQL retains the current conversations and token counters. A configured cloud provider receives chat context and relevant public wallet data over HTTPS. No automatic fallback sends local prompts to the cloud.

### Check the wallet connection

```sh
curl -fsS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8787/health
curl -fsS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8787/ready
./waillet smoke
```

Both probes should return 204. Readiness covers PostgreSQL. The smoke command additionally expects HTTP 200 on challenge, login, chat and reset. It generates an ephemeral key in memory, signs the login challenge, asks a plain-language question using synthetic Avalanche context, and verifies that the response contains text with no transaction proposal. It then replaces the session. No chain RPC or transaction is needed. Each run consumes one model call, counts toward rate limits and leaves an empty session that expires after 24 hours. Cloud calls may incur charges.

### Cloud credentials

To keep OpenRouter active across container restarts, create the private file once from [server/.env.example](server/.env.example). Run these commands from the repository root. Skip the copy if already configured.

```sh
umask 077
cp -n server/.env.example server/.env
chmod 600 server/.env
vi -n server/.env
./waillet up
./waillet smoke
```

Set just `OPENROUTER_API_KEY=` followed by the unquoted key on that line. No shell expansion, comments or other settings are supported. The file stays local and is ignored by Git and the Docker build. Only the empty example belongs in Git. Never put model keys in the root Compose `.env`, `api.env`, command arguments or shell history. Keep `server/.env` private, including editor backups. Run `./waillet up` again after key rotation.

For an explicit `./waillet up openrouter` without `server/.env`, the launcher first checks `~/.config/waillet/openrouter_api_key`. For Venice use `~/.config/waillet/venice_api_key` and `./waillet up venice`. These alternative files contain the raw API key alone. Create the directory with mode 0700 and the file with mode 0600. A subscription alone does not provide API authentication. Compose mounts only the selected file as a read-only secret in the API container, with the owner's UID. Neither PostgreSQL nor Telegram receives it. An explicit `./waillet up ollama` mounts no provider file.

On a Mac with an existing **T3 Code OpenRouter** Keychain entry for the current account, skip the file setup and run `./waillet up openrouter`. A dedicated file takes precedence. The launcher streams Keychain output through Docker stdin into a one-use named pipe created **inside** the API container on private tmpfs. The Rust API reads the key at startup, then the pipe is unlinked. No key is placed in Compose configuration, Docker environment variables, images or the repository. After a container restart in Keychain mode, rerun `./waillet up openrouter` to supply the key again. A dedicated file supports unattended container restarts.

### Troubleshooting

- If Docker is unavailable, start Docker Desktop and check `docker info`. The launcher requires a local Unix socket.
- If port 8787 is occupied, check `lsof -nP -iTCP:8787 -sTCP:LISTEN` and stop the other local instance before starting another.
- If the API is ready but a chat fails, check `./waillet logs api` and `./waillet status`. For Ollama, run `ollama list` and check `curl -fsS http://127.0.0.1:11434/api/version`. For hosted models, check key permissions, available credit and the exact model ID. Rerun the selected `up` command, then `./waillet smoke`.
- A 429 can indicate a burst, a wallet or network quota, or insufficient remaining token budget. A failed cloud request with no measured usage keeps its conservative reservation until the next UTC day.
- After sleep, verify the Telegram worker with `./waillet status` and `./waillet logs telegram`. It can take a full long poll to become healthy. Do not run a second poller for the same bot.
- Preserve the database by using `./waillet stop`. Avoid volume deletion when updating.

### Docker isolation

Only 127.0.0.1:8787 is published. GET /health checks liveness. GET /ready requires PostgreSQL within two seconds. Both return 204 when healthy. Port 9090 serves an internal snapshot on the dedicated Compose network. Attach only trusted workloads. Native launches bind both listeners to loopback by default.

PostgreSQL 16 runs without networking. Only the API mounts its Unix socket. The active socket access rules require peer authentication for the postgres administrator and allow the application role on its own database. The image's initialization setting for host trust does not enable TCP. Startup adds the schema and daily counters to a persistent volume. Back it up before upgrades. Removing volumes destroys chats and counters.

## Read-only Telegram monitoring

Use a dedicated bot without a webhook and one polling process. Start a private conversation with it. Store the BotFather token in `~/.config/waillet/telegram_token` and the verified positive numeric private chat ID in `~/.config/waillet/telegram_chat_id`. Use mode 0700 on the directory and 0600 on both files. The bot checks sender and chat IDs on every command. A username change cannot grant access.

```sh
export WAILLET_BOT_UID="$(id -u)"
docker compose --profile telegram up -d --wait --no-deps telegram
docker compose --profile telegram logs --tail 30 telegram
```

For persistent local activation set `COMPOSE_PROFILES=telegram` and the numeric `WAILLET_BOT_UID` in the ignored root .env file. Recreate the telegram service after rotating files. The bot has no database, Docker socket, model credentials or mutation commands. It reads GET /snapshot every five seconds. Free text, edited messages, unrecognized commands, groups and other senders are ignored.

| Command | Result |
|---|---|
| /start, /help | Command list |
| /stats, /status | Overview, uptime, non-5xx share, error and rate-limit counters |
| /tokens, /usage | Today's measured input and output, total, calls, unresolved reservations, remaining local budget and lifetime measured tokens |
| /users | Distinct authenticated Solana addresses with unexpired chats |
| /chats | Current address-device sessions, including empty chats created at login or reset |
| /load | Requests, critical events and average latency over 60 seconds, in-flight work, database pool, API RSS and CPU |
| /health | API uptime, PostgreSQL and local model availability |
| /logs | Last 12 sanitized events with Unix timestamps, fixed names, status and latency |

API counters and recent events restart with the process. CPU is measured between cgroup samples, with 100% representing one core. Cloud models are checked on use. Local model readiness checks Ollama's installed model list. A critical event can accompany a partial success or an HTTP error, so event counts can exceed failed requests.

The watcher reports API outages and restarts, database outages and restarts, missing local models, exhausted budgets, 5xx responses, sweep errors and failed integrations. It reports recovery on state transitions. Startup allows 15 seconds for the first API connection. Ongoing error bursts are summarized once a minute. Sends are spaced by at least four seconds. Transient failures honor Telegram retry delays. Pending alerts live in memory. An external monitor is needed for loss of the Mac, Docker, the watcher itself or network connectivity. Docker retains three 10 MB log files per service. Wallet data, user input, raw exception messages, headers and request URLs are excluded from application events.

### Monitoring interruptions

Check all three services with `docker compose --profile telegram ps`. The Telegram container runs `telegram --health` without accessing secrets, opening an API listener or starting another poll. Two empty files on a private tmpfs track progress. The most recent completed API check must be less than 20 seconds old and the most recent valid Telegram long poll less than 75 seconds old. A completed check of a failed API counts as progress so the watcher can keep reporting the outage. Docker marks stale workers unhealthy after two failed checks following the startup grace period. A health status alone does not restart a container.

The bot retries polling with increasing delays from 5 to 60 seconds and honors longer Telegram retry instructions. Rejected requests trigger an immediate critical event, a five-minute wait and a new bot identity check. Three consecutive failures or 60 seconds of interrupted polling also trigger a critical event. A valid long poll clears the incident and triggers one recovery notice. Short interruptions stay in local logs. Delivery can be delayed while Telegram is unreachable.

An asleep Mac cannot process requests or deliver alerts. After waking, check `docker compose logs --since 15m telegram` for `telegram_poll_failed`, `telegram_poll_critical` or `telegram_poll_recovered`. The bot keeps the update offset through reconnects within a process.

### Token accounting

The daily admission budget defaults to 1,000,000 tokens across the service. Change `WAILLET_DAILY_TOKEN_LIMIT` and recreate the API. PostgreSQL reserves capacity atomically before a model call and records reported usage against its original UTC day. Ollama holds 8,552 tokens per call. Remote calls reserve serialized request bytes plus 2,048 tokens. Calls can be refused if the remaining amount cannot cover this estimate. Missing measurements or interrupted calls leave a hold until the next UTC day. Actual measured usage can exceed the estimate. The local balance is independent of provider credits or subscription limits. Deterministic wallet commands do not call the model.

## Native development

Requires stable Rust, a dedicated PostgreSQL database and a configured model provider. Verified locally with PostgreSQL 16. The service listens on 127.0.0.1:8787 and applies [the initial schema](server/schema.sql) on startup. The database role needs permission to create the tables and their indexes. Use a private Unix socket or a secured database connection. The current build uses a local PostgreSQL connection without a TLS driver.

```sh
cd server
createdb cwallet
export DATABASE_URL=postgresql:///cwallet
cargo run --locked
```

With the default profile, have Ollama running locally with `qwen3.5:4b-q4_K_M` installed. A deterministic balance, quote, position or action request does not need a model. Health check with `curl --fail -i http://127.0.0.1:8787/health`. Expect 204. This local launch does not configure a public deployment, reverse proxy, browser store publication or production credentials.

## Change the model for everyone

The launcher sets `WAILLET_PROVIDER` and `WAILLET_MODEL` together for the API. For manual Compose or native launches, edit [server/agent.toml](server/agent.toml) or set `CWALLET_CONFIG` to another TOML file. Restart the service after changes. Environment overrides require a built-in provider. Custom HTTPS gateways must be explicitly configured in TOML. Never paste login cookies or include a key in a URL.

The table lists native credential names. Native OpenRouter and Venice launches accept a direct credential or a path to a raw key file. For a single OpenRouter assignment, set `OPENROUTER_ENV_FILE` to the file path instead. Configure only one credential source per provider. The Docker launcher uses [cloud credentials](#cloud-credentials) and disables direct OpenRouter and Venice key variables. Compose optionally reads `~/.config/waillet/api.env` for other settings. Values in that file are visible to Docker administrators.

| provider | Authentication | Request format |
|---|---|---|
| ollama | Loopback | /api/chat |
| openai | OPENAI_API_KEY | Chat Completions, store disabled |
| anthropic | ANTHROPIC_API_KEY | Messages API |
| openrouter | OPENROUTER_ENV_FILE, OPENROUTER_API_KEY_FILE or OPENROUTER_API_KEY | Chat Completions |
| venice | VENICE_API_KEY_FILE or VENICE_API_KEY | Chat Completions without extra system prompt |
| gemini | GEMINI_API_KEY | Google compatibility endpoint |
| compatible | CWALLET_PROVIDER_KEY and a complete HTTPS endpoint field | OpenAI-compatible Chat Completions |

Each provider receives the current prompt, bounded recent context, relevant knowledge snippets and applicable public wallet data. Provider-side retention policies apply. No external thread IDs are used. Provider contracts and API support differ. Ollama, OpenRouter and Venice were exercised end to end. The other cloud adapters were exercised with fixtures. Optional VYBE_API_KEY enables indexed positions. For native development, `CWALLET_RPC_URL` selects the Solana endpoint. Production supports separate Solana and Avalanche GetBlock endpoints through [API-only secret mounts](deploy/README.md#configuration-and-rotation). The optional Ethereum URL stays on the host for future use.

## API

Requests and responses use JSON. The device is a random lowercase UUIDv4 per installation. The public Solana address identifies the wallet on both networks. The EVM address is public context only. Login never authorizes a transaction.

1. POST /v1/challenge with `{address, device}`. Expect a lowercase 32-character hexadecimal nonce, valid for 60 seconds. In the unlocked client reconstruct the UTF-8 message below with LF separators and no final newline. Sign it locally using the Solana Ed25519 key. Never sign arbitrary bytes returned by a service.
2. POST /v1/login with `{address, device, nonce, signature}`. Use standard base64 for the 64-byte signature. Expect `{token, session, history}`. Each history entry is an array containing a user message and the assistant response.
3. Send `Authorization: Bearer <token>` to GET /v1/wallet, POST /v1/chat and POST /v1/reset. The HS256 JWT expires in 15 minutes. A process restart rotates its in-memory signing key. Authenticate again to resume the current PostgreSQL conversation.
4. GET /v1/wallet reads SOL, classic SPL and Token-2022 raw amounts by program and mint. POST /v1/chat accepts `{session, message, chain}` with chain defaulting to solana. Set chain to avalanche and include evm_address for Avalanche. The response includes `session`, `answer`, nullable `plan` and `action`, and a `suggestions` array. Model replies follow the current question’s language. Use `uiVersion: 1` to receive wallet-native display blocks. On unlock, send `event: "wallet_open"` and `storageVersion: 1` instead of a message. The [integration guide](docs/WALLET_UI.md) covers the request, schema, examples and local confirmation rules.
5. POST /v1/reset replaces the active chat ID, deletes its live history and invalidates late replies. Discard local proposals when resetting or changing wallet or chain. The service keeps at most 24 pairs for 24 hours of inactivity per address and device. An expiry job runs every minute. Backups and WAL may outlive application-level deletion.

```text
CWallet login v1
Network: solana:mainnet
Audience: cwallet-agent
Address: <address>
Device: <device>
Nonce: <nonce>
```

Every admitted turn refreshes the active account’s [balances and protocol positions](SPEC.md#context-and-knowledge). The server offers up to three editable examples based on available balances after a native fee reserve. Confirmed zero balances with no reported positions or debt can yield labeled demo examples. A click only fills the input. Send a command explicitly to request a quote or plan. No suggestion signs or broadcasts anything.

Errors include 400 invalid input, 401 authentication required, 409 replaced chat or stale revision, 413 oversized request, 429 quota, 502 invalid upstream, 503 storage unavailable and 504 timeout.

[Wallet limits](SPEC.md#throttling) apply to the verified Solana address across JWTs, devices, chains, resets and restarts. PostgreSQL admits two turns per rolling minute by default (`WAILLET_DEMO_LIMITS=0`) or one turn every two seconds in demo mode (`1`). Different addresses from one mnemonic have separate allowances. Opening the wallet uses a separate 10-second cooldown per address and chain. The [public FAQ](SPEC.md#faq-limits-and-failures) has independent limits.

Each API process allows 2 concurrent chats, 20 per minute and 1,000 per rolling day by default. In demo mode those ceilings rise to 4, 80 and 4,000. Guest traffic can use half the slots and up to 75% of each rolling cap. Per signer or same-tier network, the limits are 5 per minute and 30 per rolling day by default, or 60 and 1,200 in demo mode. These process counters reset on restart. The token budget persists in PostgreSQL.

Each authenticated turn has a 25-second deadline, up to 5 wallet refresh requests, an additional bounded 20-request Solana position scan and up to 6 operation requests, including at most 1 model request of at most 16,384 bytes and a requested output limit of 500 hosted or 360 local tokens. Challenge, login, invalid credentials and authenticated reads have separate limits. Use an edge proxy and shared quotas before horizontal scaling. Untrusted forwarding headers are ignored. Avoid request-body and bearer-token logging.

## Actions and limitations

For an optional read-only live check, run `cargo test --locked --manifest-path server/Cargo.toml --lib compare_live_obligations_and_discovery -- --ignored`. It compares the Kamino OpenAPI example wallet across the full RPC scan and market discovery. It never uses a private key. The public example can change between reads.

- Balance, Positions, Kamino positions [market], Pools &lt;exact symbol or mint&gt;. Coffer MCP provides positions, discovery, metrics and quotes. Kamino scans lending markets, Earn and staked vault shares. [Direct Solana readers](SPEC.md#portfolio-sources) also cover Coffer LP, Orca Whirlpools, Meteora DLMM and DAMM v2, and Raydium CLMM. An optional indexer adds other products. A partial response identifies unavailable sources.
- `Swap 0.1 SOL to USDC` or `Свапни половину SOL на USDC` requests a [quotes block](SPEC.md#sol-and-usdc-quote-comparison) in UI v1. The wallet reviews the selected route and checks the price again before local approval. Use `Quote 0.1 SOL to USDC` for a read-only comparison of Coffer and Jupiter.
- Send 0.1 SOL to &lt;address&gt; or Send 1 &lt;mint&gt; to &lt;address&gt; creates an unsigned transfer proposal. Legacy clients require existing associated accounts and classic SPL. UI v1 accepts natural requests such as `0.01 сол отправь сюда ADDRESS` with the full recipient. `делай` can reopen the previous editable draft in the same live Solana session. UI v1 also supports recipient ATA creation, compatible Token-2022 transfers, AVAX and standard ERC-20 transfers on Avalanche. Check [eligibility and the local verification rules](docs/WALLET_UI.md#transaction-verification). The server cannot sign or broadcast.
- Avalanche `Balance` reads AVAX and native USDC. `Positions` reports Aave V3 account risk, USDC and WAVAX supplied and borrowed, and up to eight Uniswap V3 positions when available. NFT ownership alone cannot establish active liquidity. These readings are public and use a single C-Chain block.
- Avalanche AVAX/WAVAX to native USDC swaps and Aave V3 USDC/WAVAX supply, borrow, repay and withdraw commands can return [unsigned calls](SPEC.md#avalanche-transaction-requests) together with the Avalanche action. Other protocol writes return a typed action selector. The separate wallet must reconstruct the operation from the original command, check the allowlisted route and accounts, simulate and display the actual bytes for local approval. Supported families include Coffer swap, add, remove and create, Jupiter swap, Kamino supply, borrow, repay and withdraw, plus Avalanche wallet-only commands such as wrapping AVAX and creating a Uniswap LP position. No arbitrary model-generated transaction, arbitrary external tool, or EVM signing request is accepted here.
- The knowledge snapshot includes 566 records from four Coffer IDLs in @coffer_so/sdk 2.2.0. Rebuild with `python3 server/knowledge/index.py /path/to/verified-sdk-package`. Check the package version and integrity first. Inspect the diff, update notices and rerun tests before a deployment. Retrieval uses deterministic name and term matching. The snapshot does not verify deployed bytecode.

## Verification

Run `./waillet test` from the repository root as an unprivileged user with Rust 1.92, rustfmt, Clippy, PostgreSQL tools, Z3 and Python 3 on PATH. The individual commands are listed below. The test script starts a disposable private Unix-socket cluster. The tests use loopback fixtures, require no external credentials and do not send transactions.

```sh
./server/check.sh
cargo test --locked --manifest-path server/Cargo.toml --example smoke
python3 tests/launcher.py
cargo fmt --manifest-path server/Cargo.toml --check
cargo clippy --manifest-path server/Cargo.toml --locked --all-targets -- -D warnings
python3 proofs/check.py
```

[Proof scope](proofs/README.md) lists assumptions. The models cover session updates, nonce replay, unsigned transfer fields and selected monitoring invariants. They do not establish client security, contract safety or production readiness. Use a fresh unfunded wallet during development. An independent custody audit remains outstanding.
