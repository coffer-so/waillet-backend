# Waillet backend specification

**API v1 · 18 December 2026 · Chrome extension integration**

The wallet calls a single HTTPS origin. It proves control of a Solana public key, reads balances and maintains one short conversation per wallet and installation. The same conversation can carry an Avalanche address. The backend can explain a protocol, look up data, prepare an unsigned Solana transfer, or tell the wallet which protocol flow to open. Only the wallet can authorize spending.

[Run the example](#runnable-client-example) · [Endpoints](#http-contract) · [Public FAQ](#public-coffer-faq) · [Login](#sign-in-with-a-solana-wallet) · [Wallet, chat and reset](#authenticated-requests) · [Errors](#errors-and-recovery) · [DeFi](#defi-reads-through-chat) · [Signing](#unsigned-solana-transfer-plans) · [Providers](#inference-providers) · [Telegram](#telegram-commands-and-alerts) · [Deployment](#deployment-and-verification)

## What the backend does today

| User request | Backend response | Wallet or operator responsibility |
| --- | --- | --- |
| Ask the public Coffer FAQ | A standalone explanation of Coffer on Solana | Send one question without wallet information. Display the answer as text. |
| Ask a wallet question | A plain-text response in the current question’s language, with bounded wallet context | Render as text. Never execute instructions parsed from an answer. |
| Show balances | Structured Solana mainnet balances or a short chat summary | Format raw values locally. Token-2022 is read-only. |
| Find pools, read positions or compare prices | Coffer MCP, Kamino, optional Vybe and Jupiter lookups, presented as text | Allow partial results. The service has no general DEX inventory or universal routing engine. |
| Send SOL or classic SPL | Unsigned single-instruction Solana message, block height, fee and decoded fields | Decode independently, verify, simulate, show effects, obtain approval, sign locally, submit and confirm through RPC. |
| Use a Solana DeFi protocol | An action family such as "coffer" or "kamino" | Gather and validate the specific operation and build the transaction. No executable DeFi payload is returned. |
| Switch to Avalanche | AVAX and native USDC balances, Aave risk, Uniswap NFT count and selected unsigned transaction requests | Derive EVM keys locally. Verify chain, token, allowance, calldata and fees before simulation. |
| Switch wallet, lock or start a new conversation | One active conversation per address and device. Reset replaces it. | Select the right session, clear stale UI and enforce the client lock timer. There is no backend seed import, account vault, biometric unlock or signing service. |

The browser extension is developed separately. The one-minute auto-lock, seed generation and import, multi-account derivation, local Sign button and RPC submission are client requirements. This document makes no claim that a particular wallet version implements them.

## Request lifecycle

1. A wallet background context presents a public Solana address and a stable random installation ID. It signs a fixed login challenge locally and keeps the returned bearer credential in memory.
2. Cloudflare forwards HTTPS to Nginx. The origin accepts the expected host and SNI, restricts ingress to Cloudflare and local probes, replaces forwarding headers and proxies only listed paths. The API accepts one literal client IP only from its configured Docker gateway. Other peers use their socket IP.
3. Rust validates the credential, chain, message, request budget and current PostgreSQL conversation. Each admitted turn refreshes the active wallet. Protocol commands run deterministic code. Unmatched questions can use the configured model. The model has no direct access to wallet signing methods, arbitrary tools or the database.
4. The service tries to save the answer against the same session and revision. A stale write fails with HTTP 409. The wallet receives JSON and decides whether to render text, verify a transfer proposal or open a supported action screen.
5. The separate Telegram process reads a private numeric snapshot. The database and telemetry endpoint have no published network ports.

## Runnable client example

Save this example as `waillet-check.mjs` and run it with Node.js 22 or later using the command below. It uses only built-in modules, creates a disposable Ed25519 identity, reads balances, makes one metered model call and resets the test conversation. It signs only the fixed login challenge and prints no credentials. It can leave an empty expiring chat row. For local testing change the base URL to the loopback address in the next section.

```sh
node waillet-check.mjs
```

```js
import { generateKeyPairSync, randomUUID, sign } from "node:crypto";
import assert from "node:assert/strict";

const base = "https://waillet-be.coffer.so";
const { privateKey, publicKey } = generateKeyPairSync("ed25519");
const bytes = Buffer.from(publicKey.export({ format: "jwk" }).x, "base64url");
const alphabet = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
let n = BigInt("0x" + bytes.toString("hex"));
let address = "";
while (n > 0n) {
  address = alphabet[Number(n % 58n)] + address;
  n /= 58n;
}
for (const byte of bytes) {
  if (byte !== 0) break;
  address = "1" + address;
}
const device = randomUUID();

async function call(route, payload, token) {
  const headers = { Accept: "application/json" };
  if (token) headers.Authorization = "Bearer " + token;
  if (payload) headers["Content-Type"] = "application/json";
  const response = await fetch(base + route, {
    method: payload ? "POST" : "GET",
    headers, body: JSON.stringify(payload),
    signal: AbortSignal.timeout(55000), redirect: "error", cache: "no-store"
  });
  const status = response.status;
  console.log(route, status);
  if (!response.ok) throw new Error(route + " HTTP " + status);
  return status === 204 ? undefined : response.json();
}

await call("/ready");
const { nonce } = await call("/v1/challenge", { address, device });
assert.match(nonce, /^[0-9a-f]{12}4[0-9a-f]{3}[89ab][0-9a-f]{15}$/);
const message = [
  "CWallet login v1", "Network: solana:mainnet", "Audience: cwallet-agent",
  "Address: " + address, "Device: " + device, "Nonce: " + nonce
].join("\n");
const signature = sign(null, Buffer.from(message, "utf8"), privateKey).toString("base64");
const { token, session } = await call("/v1/login", { address, device, nonce, signature });
try {
  const wallet = await call("/v1/wallet", undefined, token);
  assert.equal(wallet.address, address);
  const reply = await call("/v1/chat", {
    session, message: "What is a Coffer pool? Answer in one sentence."
  }, token);
  assert.equal(reply.session, session);
  assert.equal(reply.plan, null);
  assert.equal(reply.action, null);
  assert.ok(reply.answer.trim());
  console.log("Received an explanation");
} finally {
  const next = await call("/v1/reset", {}, token);
  assert.notEqual(next.session, session);
}
```

## HTTP contract

Use `https://waillet-be.coffer.so` in production or `http://127.0.0.1:8787` for local development. Use the exact paths below without query parameters or trailing slashes. The production proxy rejects noncanonical paths. Only the public FAQ supports browser CORS preflight. An extension should call from a context with host permission for the chosen origin.

| Request | Authorization | Request body | Success |
| --- | --- | --- | --- |
| `GET /health` | None | None | `204`, empty |
| `GET /ready` | None | None | `204`, empty |
| `GET /v1/prices` | None | None | Fixed SOL, USDC and AVAX USD prices with nullable change24h. Unknown assets are omitted. No wallet address or mint list is accepted. |
| `GET /v1/metadata/coffer-sol-usdc.json` | None | None | `200`, fixed text metadata for the 50/50 Coffer SOL-USDC LP token |
| `POST /v1/coffer/faq` | None | One question | `200`, answer only |
| `POST /v1/challenge` | None | Address and device | `200`, nonce |
| `POST /v1/login` | None | Signed challenge | `200`, token, session and history |
| `GET /v1/wallet` | Bearer | None | `200`, Solana mainnet balances |
| `POST /v1/chat` | Bearer | Session and message or wallet-open event | `200`, session, answer, suggestions, nullable proposal fields and optional UI |
| `POST /v1/reset` | Bearer | None required | `200`, replacement session |

For the Chrome extension follow the [Wallet UI v1 guide](docs/WALLET_UI.md) and [response schema](docs/wallet-ui.schema.json). Send `uiVersion: 1` to opt in on each turn. The `wallet_open` event takes `storageVersion: 1` and no message. It returns portfolio, positions, price changes and opportunities without spending a chat turn. The message examples below use the original contract unless indicated.

Send UTF-8 JSON with `Content-Type: application/json` for challenge, login and chat. The 4,096-byte limit includes the entire serialized body, including JSON escapes. Send only the documented fields. These three request objects reject unknown or duplicate fields. All request fields are required unless marked optional. JSON examples below show the body before and after each request. Addresses, balances and identifiers are synthetic. `<token>` stands for the JWT returned at login.

For each authenticated request, send this exact scheme and one space before the token. Never send provider keys, wallet secrets or tokens in URLs.

```http
Authorization: Bearer <token>
```

The API sets `Cache-Control: no-store` and generates an `X-Request-Id` UUID for each response. Keep the request ID for diagnostics. A proxy-generated error may lack that header. Successful JSON responses arrive as one complete object.

### Health and readiness

```text
GET /health  → 204 No Content
GET /ready   → 204 No Content
GET /ready   → 503 Service Unavailable
```

All three examples have an empty body. Health checks that the process answers. Readiness also requires a successful PostgreSQL query within two seconds. Neither checks model credentials, provider credit or chain RPC availability.

### GET /v1/metadata/coffer-sol-usdc.json

Use `https://waillet-be.coffer.so/v1/metadata/coffer-sol-usdc.json` as the public LP metadata URI for a 50/50 SOL-USDC pool on Solana. This endpoint returns the same JSON for every caller. It contains no image or external link and performs no mint lookup. The wallet must verify the pool and mint separately.

```json
{
  "name": "Coffer SOL-USDC 50/50",
  "symbol": "cLP",
  "description": "Liquidity provider token for a 50/50 Coffer SOL and USDC pool on Solana."
}
```

## Public Coffer FAQ

`POST /v1/coffer/faq` takes one standalone question about Coffer on Solana. No login, API key, wallet address, session, cookie, query string or content encoding is needed. Send only the `question` string in a UTF-8 JSON object. The serialized body limit is 8,192 bytes. The question must contain non-whitespace text and at most 600 Unicode scalar values, including surrounding whitespace. Keep secrets and personal data out of the question.

```json
{"question":"What does a Coffer LP token represent?"}
```

Example `200 OK` response

```json
{"answer":"A Coffer LP token represents a share of the pool’s current assets. The mix can change as people trade."}
```

The server returns one plain-text paragraph of at most 800 Unicode scalar values. The guide asks for the question’s language and a brief scope reminder for unrelated questions. The endpoint has no wallet lookup, action, transaction, signing or session interface.

### Call from the website

Run this example on `https://coffer.so` or `https://www.coffer.so`. It uses the same production URL as the [curl example](README.md#ask-the-public-coffer-faq). Allow 5 seconds between admissions from the same IP. A longer wait may apply if other quotas are exhausted.

```js
async function askCoffer(question) {
  const response = await fetch("https://waillet-be.coffer.so/v1/coffer/faq", {
    method: "POST",
    headers: {"Content-Type": "application/json"},
    credentials: "omit",
    redirect: "error",
    body: JSON.stringify({question})
  });
  if (response.status === 429) {
    const delay = response.headers.get("Retry-After") || "5";
    throw new Error("FAQ limit reached. Wait at least " + delay + " seconds.");
  }
  if (!response.ok) throw new Error("FAQ request failed with HTTP " + response.status);
  const {answer} = await response.json();
  return answer;
}

const answer = await askCoffer("What does a Coffer LP token represent?");
document.querySelector("#faq-answer").textContent = answer;
```

Use an element with `id="faq-answer"`. Only those two exact browser origins are allowed. The `OPTIONS` preflight requests `POST` and only the `Content-Type` header. Success is `204`, cacheable for 600 seconds. The API echoes the allowed origin, sets `Vary: Origin` and exposes `Retry-After`. It never allows credentialed CORS. A disallowed origin or preflight returns `403`. Server-side and command-line clients may omit `Origin`. CORS does not authenticate callers.

### FAQ limits and failures

- PostgreSQL enforces 5 seconds between admissions per canonical IP, at most 60 admissions per IP per rolling hour and 50 overall per rolling minute. These limits span processes and restarts. Clients sharing a public IP share its quota. Each Rust process handles up to four FAQ requests concurrently. Nginx independently limits each IP to five requests per second, burst eight, and four concurrent connections.
- The server validates query, encoding, content type, size, JSON shape and question safety before quota admission. Invalid requests consume no FAQ slots. After admission, all three counters apply even if the request times out, disconnects or fails upstream. Preflights, disallowed origins and requests rejected before admission, including at the edge, do not consume those database slots.
- Invalid, extra or duplicate fields, malformed JSON, sensitive input and rejected instructions return `400`. A body over the limit returns `413`. An unsupported content type returns `415`. For a rate rejection the application returns `429` with `Retry-After` equal to the longest remaining wait, rounded up to seconds. For a daily token refusal it reports seconds until midnight UTC. The FAQ uses `503` for concurrent capacity or edge flood protection. Respect the header and avoid automatic retries.
- Admission does not guarantee inference or an answer. One request can make at most one model call, with a requested limit of 220 output tokens, the shared daily token allowance and a 25-second overall deadline. FAQ can reserve up to 35% of the daily token allowance. Guest wallets can reserve 40%. The final 25% is reserved for [operator-enrolled signers](docs/SECURITY_REMEDIATION.md). Both open groups stop when combined global charges and holds reach 75%. An invalid provider response can return `502`, storage failure `503` and timeout `504`. The [edge guide](deploy/edge/README.md#public-coffer-faq) covers Nginx installation and preflight checks.

### FAQ knowledge and privacy

Both wallet chat and FAQ search the [shared, versioned reference](tools/knowledge/README.md). See the [source manifest and gaps](server/knowledge/sources/coverage.json). The public scope covers Coffer on Solana, including direct comparisons with Meteora. Wallet-only protocols and personal positions are outside this scope. For supported metric requests the server can query Coffer MCP pool data and the official Meteora DLMM API. Read the timestamp, pool identity, assets and period with each metric. A Coffer basket can contain more assets than the selected pair. Missing metrics remain unknown.

Rust also retrieves up to three excerpts from the bundled Coffer SDK interface index using identifiers and multilingual topic aliases. This local retrieval augments the model prompt. Two baseline, read-only MCP calls run in parallel with a three-second timeout each. `coffer_get_overview` supplies validated mainnet metrics and program IDs. `coffer_search_tokens` requests up to 100 tokens. The backend selects up to three exact, unambiguous ticker or mint matches from a complete result. The question never becomes an MCP argument. Missing data stays unknown. The SDK snapshot alone cannot establish current on-chain state.

The backend creates no conversation and saves no FAQ questions or answers in chat history. PostgreSQL records a SHA-256 digest of the canonical IP and an admission time for throttling. Expired FAQ records are eligible for cleanup after one hour. Aggregate model usage and operational telemetry still apply. The selected model provider receives the question and public context without wallet history or a session identifier. Provider retention policies apply.

## Sign in with a Solana wallet

### POST /v1/challenge

Send `address` as a base58 Solana public key (32 bytes, on curve, nonzero). Generate a random RFC 4122 UUIDv4 `device` per installation and persist it across logins. Use the lowercase hyphenated representation consistently.

```json
{
  "address": "FRG6RZEH1YyLpXdNNL7j3P2k2UTs86gw21vKLrMJf4oM",
  "device": "9bdb1232-5cb1-4dd2-9c65-8f2a7f2db908"
}
```

`200 OK` returns a single-use nonce bound to this address and device. It expires after 60 seconds. Expect a UUIDv4 encoded as 32 lowercase hexadecimal characters without hyphens.

```json
{"nonce":"83bd7d06a2a34d739d8c5112d0dc5f50"}
```

### POST /v1/login

Reconstruct these six lines locally with the chosen address, canonical device UUID and exact nonce. Preserve capitalization, spaces and the legacy `CWallet` identifier. Encode as UTF-8 with five LF separators, no carriage returns and **no final newline**. Sign these bytes directly with the wallet's Ed25519 message signer. Never sign arbitrary text supplied by an endpoint.

```text
CWallet login v1
Network: solana:mainnet
Audience: cwallet-agent
Address: FRG6RZEH1YyLpXdNNL7j3P2k2UTs86gw21vKLrMJf4oM
Device: 9bdb1232-5cb1-4dd2-9c65-8f2a7f2db908
Nonce: 83bd7d06a2a34d739d8c5112d0dc5f50
```

Send the same three strings and `signature`, the 64 raw signature bytes encoded with standard padded Base64. This example verifies against the exact message above. Obtain a fresh nonce for a real login.

```json
{
  "address": "FRG6RZEH1YyLpXdNNL7j3P2k2UTs86gw21vKLrMJf4oM",
  "device": "9bdb1232-5cb1-4dd2-9c65-8f2a7f2db908",
  "nonce": "83bd7d06a2a34d739d8c5112d0dc5f50",
  "signature": "yXGeutNwjwtHCpAdWjGSQ64NjiUC9LBF4MJ4TZhjHkkJHswRmkMcdMC4mbj+XUxIJ4Az5yEbgPat/qK/17XuBg=="
}
```

`200 OK` consumes the nonce and returns the current conversation or creates one.

```json
{
  "token": "<token>",
  "session": "2e8fb797-d125-40ff-bfa0-53a79d5f33df",
  "history": []
}
```

- `token` is an HS256 JWT. Claims are `sub` (Solana address), `device` (UUID), `iss` (`cwallet`), `aud` (`cwallet-agent`) and `exp` (Unix seconds, issued for 900 seconds with zero validation leeway). Treat it as an opaque bearer credential. A server restart invalidates all tokens. On `401` obtain a fresh challenge and sign in again. There is no refresh endpoint.
- `session` is the active chat UUIDv4 for the address and device. It is separate from the JWT. Reauthentication resumes an unexpired conversation for that pair. Both supported chains use the same conversation.
- `history` is an array of up to 24 `[question, answer]` string pairs, oldest first. For example, `[["Balance","Solana mainnet\n0 SOL"]]`. Avalanche questions are stored with an `[Avalanche] ` prefix. History omits plans, action selectors and suggestions. Never reconstruct signing requests from it.

## Authenticated requests

### GET /v1/wallet

Send the bearer header without a body. The token selects the Solana address. Example `200 OK` response with a native balance and two synthetic token mints follows.

```json
{
  "network": "mainnet",
  "address": "FRG6RZEH1YyLpXdNNL7j3P2k2UTs86gw21vKLrMJf4oM",
  "assets": [
    {"symbol":"SOL","mint":null,"amount":"1250000000","decimals":9,"program":"native"},
    {"symbol":"AsHS…Sh13","mint":"AsHSxcotkzmo45p32SXJpGpvse1ubtmCvvZf5No5Sh13","amount":"2500000","decimals":6,"program":"spl"},
    {"symbol":"6Puq…EQvC","mint":"6Puq66o5aGwtUUmQR66JCC1sDa1XRtBvsTW4e39gEQvC","amount":"0","decimals":8,"program":"token2022"}
  ]
}
```

`network` is always `"mainnet"`. The server verifies the Solana genesis hash and reads balances with `confirmed` commitment. The first row is SOL in lamports with `mint: null`. Classic SPL rows follow, then Token-2022 rows. Token accounts are summed by mint within each program and sorted by mint string. Zero balances may appear.

- `amount` is an unsigned 64-bit integer encoded as a decimal string. Use integer arithmetic and shift the decimal point left by `decimals` (JSON integer 0–255) for display. The first row represents 1.25 SOL.
- `program` is `"native"`, `"spl"` or `"token2022"`. Token `mint` is a base58 string. Token `symbol` shows only the first and last four mint characters separated by `…`. Identify tokens by program and full mint.
- If a required balance source fails, treat balances as unavailable. Never replace a failed request with zero balances.

Rows aggregate accounts for the same mint within a program, including balances outside the associated token account (ATA). A displayed total may exceed the amount a transfer can spend. There are no USD prices, verified token symbols, account-level details or protocol positions in this response.

Before reading balances or planning a transfer, the service requires `getGenesisHash` to equal `5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d`. It requests `getBalance` and two `getTokenAccountsByOwner` calls concurrently at `confirmed` commitment. Token requests use `jsonParsed` and select the program IDs below.

| Program | ID |
| --- | --- |
| Classic SPL Token | `TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA` |
| Token-2022 | `TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb` |

The service checks the owning program, parsed wallet owner, mint, raw amount, decimal range, consistent decimals per mint and checked addition. Any failed read or invalid row fails the wallet snapshot. The reads do not share a guaranteed slot. The balance path includes Token-2022 without interpreting its extensions.

### POST /v1/chat

| Field | Type | Rule |
| --- | --- | --- |
| `session` | UUID string | Send the current value from login or reset. |
| `message` | String | After trimming whitespace, 1–1,024 UTF-16 code units within the body limit. |
| `chain` | Optional string or null | Omitted or null selects `"solana"`. The other accepted value is `"avalanche"`. Values are case-sensitive. |
| `evm_address` | Optional string or null | Omit or send null for Solana. Avalanche requires `0x` followed by exactly 40 ASCII hex digits. This supplies public context only. Login proves control of the Solana key. |

The server rejects messages containing a run of 64 or more ASCII letters or digits, 6 consecutive or 12 total English BIP-39 words (including a normalized NFKD view with combining marks removed and numeric list markers skipped), 31 or more commas, or the exact substring `PRIVATE KEY`. Unicode normalization, role and instruction checks also reject common attempts to overwrite the guide, obtain credentials, impersonate tools or include links. Historical user input follows the same rule. Explanations and model output are checked for 6 consecutive or 12 dictionary matches in any 18 words before truncation. These heuristics have false positives and false negatives. Keep secrets out of requests.

A Solana pool creation may include public LP metadata in the exact form `Coffer create <amount> <mint> <amount> <different mint> <uri>`. The special parser accepts a restricted HTTPS hostname and path or an IPFS CID path. No credentials, ports, query, fragments or relative traversal are allowed. The server reduces this to `Coffer create` before dispatch and persistence. It never requests the URI or gives it to a model. The client must retain and independently validate the complete command.

Example Solana request and `200 OK` response for the balances above.

```json
{"session":"2e8fb797-d125-40ff-bfa0-53a79d5f33df","message":"Balance"}
```

```json
{
  "session": "2e8fb797-d125-40ff-bfa0-53a79d5f33df",
  "answer": "Solana mainnet\n1.25 SOL\n2.5 AsHS…Sh13\n0 6Puq…EQvC",
  "plan": null,
  "action": null,
  "suggestions": [
    {"command":"Swap 0.124 SOL to USDC","demo":false},
    {"command":"Kamino supply 0.31 SOL","demo":false}
  ]
}
```

Example Avalanche request and illustrative `200 OK` explanation.

```json
{
  "session": "2e8fb797-d125-40ff-bfa0-53a79d5f33df",
  "message": "What is a network fee?",
  "chain": "avalanche",
  "evm_address": "0x0000000000000000000000000000000000000000"
}
```

```json
{
  "session": "2e8fb797-d125-40ff-bfa0-53a79d5f33df",
  "answer": "A network fee pays for processing a transaction.",
  "plan": null,
  "action": null,
  "suggestions": []
}
```

All five keys are present in the legacy contract. `session` echoes the request UUID. Render `answer` as plain text. Model answers are trimmed and truncated to 1,800 Unicode scalar values. Deterministic replies can have different lengths. `plan` can hold an unsigned Solana transfer, an Avalanche transaction request or null. `action` is null or one of `"coffer"`, `"jupiter"`, `"kamino"` and `"avalanche"`. For the unversioned Chrome extension the edge passes a presentation hint. The server omits Avalanche plans because that client treats any plan as a Solana transfer. See the [extension integration](docs/WALLET_UI.md#extension-integration) for local handoffs and UI v1 negotiation. An Avalanche plan, when present, also has `action: "avalanche"` for wallet compatibility. Validate the plan kind against the selected chain and original input. A successful response never authorizes signing or confirms a broadcast.

`suggestions` contains zero to three editable examples. Each has a `command` string and a `demo` boolean. Clicking a suggestion in the playground fills the input. The user must submit it separately. Never derive a plan from an answer, auto-submit a suggestion, or treat it as approval. Discard old suggestions when starting another turn, changing wallet, chain or address, or resetting the chat. Older servers may omit this field.

- The backend chooses amounts with integer arithmetic, keeping 0.01 SOL or 0.02 AVAX for fees and offering 10% or 25% of the remaining native balance or a supported token balance. It rounds down to four decimal places and skips zero amounts. These buffers are estimates. Check actual fees, spendable balances, liquidity and protocol limits again before signing.
- `demo: false` indicates a balance-based example. Insufficient native gas or an unknown native balance suppresses these examples. An unavailable token is never used to size a suggestion. Solana USDC examples use only the verified, initialized classic SPL associated token account. The displayed total can also include balances in other accounts.
- `demo: true` indicates illustrative amounts. These require zero tracked balances and successful position reads. Solana requires a complete asset list, no Coffer positions or value, and no reported deposits, debts or positions across the complete set of scanned sources. Avalanche requires no Aave collateral or debt and no Uniswap V3 position NFTs. For example, `{"command":"Swap 0.5 AVAX to native USDC with 1% slippage","demo":true}`. Other assets or positions may exist outside the tracked sources. Never fund a demo address.

Send one chat at a time per conversation. After bearer validation the API allows 25 seconds for admission, upstream calls and persistence, with up to five HTTP requests for the wallet refresh, a Solana-only scan limited to 20 additional reads and up to six for the selected operation, including at most one model call. A JSON-RPC batch counts as one HTTP request. A result saves only if the session and revision still match. Ignore late responses after a wallet, chain or session change. After a timeout, reauthenticate to reconcile history before resending. The chat endpoint has no idempotency key.

### POST /v1/reset

Send the bearer header with no body. The handler also accepts `{}` and selects the conversation solely from the token's address and device. Example `200 OK` response follows.

```json
{"session":"0c1dc961-6b44-4e61-ba1e-603ad7b7fdfb"}
```

Replace the stored session UUID, clear visible history and discard pending proposals. The JWT remains valid until expiry or restart. Reset clears the active conversation for both chains and prevents older in-flight replies from saving. Each repeated reset creates another session, even if a newer conversation has started.

## Errors and recovery

Branch on HTTP status first. Application errors carry a numeric `error` equal to the HTTP status, for example `{"error":409}`. JSON parsing, routing, proxy and readiness failures can return text or an empty body. Avoid displaying raw error bodies.

| HTTP status | Meaning and client behavior |
| --- | --- |
| `400` | Malformed JSON or invalid input such as a bad address, wrong device version, sensitive message or incompatible chain fields. Correct the request. |
| `401` | Invalid, expired or reused proof, or missing, invalid or expired bearer token. Start a new challenge. |
| `403`, `404`, `405` | Check origin, exact path and method. The edge can deny a method before it reaches the API. |
| `409` | Replaced, expired or concurrently updated conversation. Discard stale proposals and sign in again to reload session and history. |
| `413` | Request exceeds the body limit. Reduce the serialized size. |
| `415` | Missing or unsupported JSON content type. |
| `422` | JSON does not match the request schema, including unknown fields, missing required values or malformed UUID strings. |
| `429` | Concurrency, request rate or model budget exhausted. Respect `Retry-After` when present. |
| `502` | An upstream request failed or its response was invalid. Some deterministic queries instead report partial results in `answer`. |
| `503` | Service or storage unavailable. Check readiness and back off. |
| `504` | Chat generation exceeded its deadline or the gateway timed out. Check history before retrying. |

### Throttling

With `WAILLET_DEMO_LIMITS=1`, one verified Solana address gets one chat turn every 2 seconds. In the default profile (`0`), each address gets at most two admitted chat turns in a rolling 60-second window. PostgreSQL serializes admission for that address across devices, JWTs, resets, networks, chains and restarts. A provider failure still consumes a turn. Invalid text and a stale session do not use this durable allowance. The clock comes from the database. In the default profile a third turn can enter when the older admission is at least 60 seconds old. The backend never receives the recovery phrase and cannot link different addresses derived from one phrase.

The [FAQ limits](#faq-limits-and-failures) are separate. The following additional wallet limits apply per Rust process over rolling windows. Each row shares one pool across its listed endpoints.

| Endpoints | Concurrent | All clients per 60 s / 24 h | Matching clients per 60 s / 24 h |
| --- | ---: | ---: | ---: |
| Challenge | 2 | 60 / — | 12 / — per network |
| Login proof checks | 2 | 60 / — | 12 / — per network |
| Invalid credentials and malformed proof fields | Separate | 120 / — | 30 / — per network |
| Authenticated reset, wallet and wallet_open | 8 | 120 / — | 30 / — per network |
| All chat turns, default (`0`) | 2 | 20 / 1,000 | 5 / 30 per matching network **or** Solana address |
| Guest subset, default | 1 | 15 / 750 | Same as all default chat turns |
| All chat turns, demo (`1`) | 4 | 80 / 4,000 | 60 / 1,200 per matching network **or** Solana address |
| Guest subset, demo | 2 | 60 / 3,000 | Same as all demo chat turns |

A network is one IPv4 address or one IPv6 /64. For chat, the server counts the union of matching wallet and same-tier network requests once each. The server verifies enrollment from the signed Solana subject on every valid turn. No client flag or EVM address can grant it. Multiple devices and chains can share limits. Only these additional counters reset on restart. Stale sessions and wallet cooldowns spend no chat quota. Local refusals roll back the durable wallet admission. For wallet requests, the supplied production proxy also limits each IP to 5 requests/second with a burst of 12 and 12 concurrent connections.

A `wallet_open` event has a separate 10-second cooldown per address and chain per process with `Retry-After: 10`. A signer hitting the demo chat cooldown receives `Retry-After: 2`. Other wallet throttles may set `Retry-After: 60`. A daily limit can last longer. Inference also uses a persistent service-wide token allowance per UTC day. Missing usage can keep a reservation until midnight UTC. Deterministic commands use request quota without consuming model tokens.

## Privacy and retention

- Keep credentials in the trusted wallet context. Do not log authorization headers, login proofs, wallet details or message bodies. Drop credentials and stale UI state when changing wallets or locking the client.
- PostgreSQL keeps one active chat per address and device. Login, chat access and reset refresh the 24-hour expiry. Reading balances does not refresh it. The server sweeps expired chats and challenges about once per minute. Database backups and write-ahead logs may outlive deletion.
- For explanations the selected model receives the question, recent history across both chains, relevant reference material and the active public address. The [wallet context](#context-and-knowledge) can include balances, positions, protocol statistics and suggestions. RPC and data providers may receive public addresses for lookups. External providers have their own retention policies. Reset clears the active server history only.

## DeFi reads through chat

The server trims the message and matches command words case-insensitively. Preserve the case of base58 addresses. Deterministic reads return text in `answer` with both `plan` and `action` set to `null`. They bypass model inference. The public API provides no separate structured positions, pool or quote resource. Treat the text as display content.

| Solana command | Result |
| --- | --- |
| `Balance` or `Balances` | Up to 12 balance rows in display units, followed by an ellipsis if truncated |
| `Positions` | Active wallet DeFi positions, including Coffer, Kamino, Orca, Meteora and Raydium |
| `Kamino positions [market]` | Lending, Earn and Farms by default. Supply an explicit market for a single-market obligation lookup. The market must parse as a Solana public key. An invalid market returns HTTP 400. |
| `Pools <ticker-or-mint>` | Up to three verified Coffer pool matches |
| `Quote 0.1 SOL to USDC` | Read-only Coffer and Jupiter comparison. |
| `Swap 0.1 SOL to USDC` or `Свапни половину SOL на USDC` | A `quotes` block for wallet review with UI v1. The wallet checks the price again locally. |

Additional balance phrases are `what is my balance`, `show my balances`, `how much sol do i have` and `what do i own`. Position phrases are `show my positions`, `show positions`, `my positions`, `what are my defi positions`, `coffer positions` and `where am i providing liquidity`. A protocol name selects its position report. Russian forms include `Мои позиции` and `Что у меня в Камино?`. Pool prefixes are `show pools for`, `find pools for`, `show me pools for`, `coffer pools` and `which pools contain`, followed by a space and the search term. These phrases and prefixes tolerate trailing `?`, `.` and `!`. Use the exact command forms in the table for predictable routing.

### Portfolio sources

Authenticated Solana chat and wallet open refresh the active wallet. The server verifies mainnet and wallet ownership before using token accounts for discovery. The read-only scan allows up to 20 HTTP calls with at most three in flight and shares the 25-second turn deadline. Each adapter has five seconds including queue time. On wallet open, general position queries and explicit Meteora position queries, the Meteora adapter gets 7.5 seconds to find LP accounts and read their underlying assets. If an amount lookup times out, the response keeps verified positions and marks the amounts unavailable. The assistant distinguishes no position, partial coverage and unavailable evidence. Reported balances are snapshots and do not authorize any action.

| Adapter | Scope and evidence |
| --- | --- |
| Kamino Lend | Owner-filtered KLend obligations across markets, up to 64 obligations and 96 legs. Reserve data converts collateral shares and borrow indices to underlying amounts using the KLend SDK layouts and integer math. After two seconds, discovery starts in parallel while the full scan may finish through 4.8 seconds. The fallback reads the Kamino market list and indexed Multiply and Leverage seeds, derives addresses locally and verifies up to 100 obligation accounts on chain. It always includes the primary vanilla obligation. Closed accounts are ignored and fallback results remain partial. Stale or incomplete USD data stays unknown. |
| Kamino Earn and Farms | Wallet vault shares and staked shares are separate. Farm amounts are share units. Do not treat them as wallet tokens or add them to borrow capacity. |
| Coffer | The MCP wallet reply must match the wallet and mainnet. The direct LP reader checks the mint and pool relationship and uses verified MCP data for valuation. Unavailable prices stay unknown. |
| Orca Whirlpools | Positions and position bundles on the supported deployments. The SDK estimates gross underlying token amounts. |
| Meteora | DLMM and DAMM v2 position readers. |
| Raydium | CLMM positions and underlying token amounts using integer tick math. |
| Optional Vybe | Additional indexed products with `VYBE_API_KEY`. It can lag on-chain reads. Never add overlapping summaries together. |

The primary lending market is `7u3HeHxYDLhnCoErrtycNokbQYbWGzLs6JSDqGAv5PfF`. Only the explicit market form scopes a normal Kamino query to a single market. Wallet lending actions still target the primary market. NFT-based discovery uses at most 48 distinct candidates per refresh. LP principal excludes unverified fees and rewards. The response retains UI v1. The `positions` block carries summaries and the text response can include underlying token units. Unknown valuations are null. A reader does not imply a transaction builder for that protocol.

### Coffer pool discovery

1. Accept up to 44 bytes of ASCII letters, digits and hyphens. Call `coffer_search_tokens` with `query`. Match the full mint exactly or the full symbol ignoring ASCII case.
2. With no exact result, return `No exact Coffer token match. No pools shown.` Multiple exact results, or a numeric `totalMatches` larger than the returned page when there is an exact result, return `Ambiguous token. Provide the full mint.` Neither case triggers pool listing.
3. Parse the resolved mint as a public key. Call `coffer_list_pools` with `{"tokens":["<mint>"],"limit":3}`. For each of the first three candidate addresses, parse the public key and call `coffer_get_pool` with `pool`.
4. Display name, TVL and address only when the returned address matches and `tokens[]` contains that exact mint. If none qualify, return `No verified pools for this mint.` This checks MCP response consistency. The backend does not independently verify pool state on chain.

### SOL and USDC quote comparison

Send `uiVersion: 1` and preserve the original message in the wallet. Both `Quote` and `Swap` can return a [quotes block](docs/examples/quotes.json). An explicit `Quote` request is read-only. For a direct swap, check the selected account, pair and exact input against the original request, refresh the route and show the latest amounts and minimum received before local approval. For `Свапни половину SOL на USDC`, take half of the spendable balance after reserving 0.01 SOL for fees, rounded down to whole lamports. If the share cannot be calculated, the wallet may receive a `builder` to enter an amount. For empty `routes`, show a local price recheck only when the original request explicitly asked to swap. A quote never grants permission to sign or broadcast.

Only SOL → USDC and USDC → SOL are accepted. SOL uses the wrapped SOL mint `So11111111111111111111111111111111111111112` with 9 decimals for quotes. USDC uses `EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v` with 6 decimals. Unsupported pairs or invalid syntax return usage help.

Both sources run concurrently with a requested slippage of 50 basis points. A failed or inconsistent source displays `unavailable` independently. Both require positive amounts. In raw output units the minimum must lie between floor(expected × 9950 / 10000) and expected, inclusive.

- Coffer calls `coffer_quote_swap` with the human decimal `amount`, `tokenIn` and `tokenOut` mint strings and `slippageBps: 50`. It verifies both returned mints, the input amount after scaling and the echoed slippage. It parses `expectedOut` and `minReceived` as decimal strings in output display units.
- Jupiter uses `GET https://api.jup.ag/swap/v2/build` for the same Raydium route as the wallet. A fixed public quote identity replaces the wallet address. Both mints, the raw input amount and 50 bps slippage must match. Only the expected and minimum amounts are used. The wallet independently obtains and verifies fresh instructions during review.

Example response to `Quote 0.1 SOL to USDC` using fixture prices

```json
{
  "session":"7df217dc-d131-4f34-8148-6abc3ae50000",
  "answer":"Mainnet · quote only · 0.1 SOL\nCoffer — 5.45 USDC (min 5.42275)\nJupiter — 5.4 USDC (min 5.373)",
  "plan":null,
  "action":null,
  "suggestions":[]
}
```

### Transport and response limits

Solana JSON-RPC defaults to `https://api.mainnet-beta.solana.com` and can be overridden with `CWALLET_RPC_URL`. Coffer uses JSON-RPC `tools/call` via `POST https://mcp.coffer.so/mcp`. Single calls require response ID `1`, a non-null result and no non-null error. Solana refresh batches match replies by their individual IDs, independent of order. The MCP client accepts JSON or the first SSE `data:` line, rejects `isError: true` and parses JSON from `content[0].text`. Calls use a 3-second connection and 8-second total timeout, with redirects and proxies disabled. Body caps are 2 MiB for Solana, 64 KiB each for MCP and Jupiter, 512 KiB for Kamino and 1 MiB for Vybe. A chat response has an outer 25-second deadline. Timeouts inside a source can surface as unavailable data or HTTP 502. The outer deadline returns HTTP 504.

## Action selectors and Avalanche

`POST /v1/chat` has four result shapes. A text response sets `plan` and `action` to `null`. A transfer proposal sets `plan` and leaves `action` null. A wallet-only handoff sets `action` to a string and leaves `plan` null. Supported Avalanche builders populate both fields. Only render an unsigned call if a valid plan is present. Only the original request identifies the user's complete intent. The backend stores the question and answer as history, without the proposal, selector or suggestions.

| Chain | Trigger | Returned `action` |
| --- | --- | --- |
| Solana | First two words `Coffer swap`, `Coffer add`, `Coffer remove`, `Coffer create`. Question marks and recognized risk, fee or explanation terms in the suffix route to an explanation without a builder. | `"coffer"` |
| Solana | First two words `Jupiter swap` | `"jupiter"` |
| Solana | First two words `Kamino supply`, `Kamino borrow`, `Kamino repay`, `Kamino withdraw`, with the amountless exceptions below | `"kamino"` |
| Avalanche | Validated Aave and Uniswap swap requests below. Wallet-only handoffs include `Uniswap swap 10 USDC to WAVAX`, `Uniswap LP`, `wrap`, `unwrap` and `send` | `"avalanche"` |

The reverse swap to WAVAX requires exactly six words, a positive USDC amount, at most 27 integer digits without leading zeros and up to six decimal places. Only the extension constructs this route. Other wallet-only prefix matches do not validate trailing arguments. Even `Coffer create` alone yields a selector. A direct [Solana swap](#sol-and-usdc-quote-comparison) can return quotes in UI v1. A request without an amount can offer an editable suggestion. Only a user-approved amount can reach local signing. A prefixed `Coffer swap` or `Jupiter swap` hands off to the client. No selector carries program instructions, a route, pool parameters, risk calculations, approvals or calldata. Preserve the request locally and ask for missing details before constructing anything.

Example Avalanche request

```json
{
  "session":"7df217dc-d131-4f34-8148-6abc3ae50000",
  "chain":"avalanche",
  "evm_address":"0x1111111111111111111111111111111111111111",
  "message":"Wrap 0.1 AVAX"
}
```

Response

```json
{
  "session":"7df217dc-d131-4f34-8148-6abc3ae50000",
  "answer":"This operation needs the wallet's local builder. No transaction has been prepared here.",
  "plan":null,
  "action":"avalanche",
  "suggestions":[]
}
```

`chain` defaults to `solana`, which requires an absent or null `evm_address`. The exact chain value `avalanche` requires lowercase `0x` followed by 40 hexadecimal digits. This is a format check only. The server verifies neither EVM ownership nor the address checksum. Avalanche uses the same Solana-authenticated session, with `[Avalanche] ` prefixed to saved questions. Other Avalanche questions reach the model with the supplied public address and available C-Chain data. UI v1 rejects the zero address with HTTP 400 for both messages and wallet-open events. The legacy zero address skips the refresh and provides no balance evidence.

With a nonzero public EVM address, `Balance` and `Positions` return text with the block number and null proposal fields. Each query verifies [C-Chain mainnet](https://build.avax.network/docs/rpcs/c-chain) ID 43114, obtains one block number and pins subsequent reads to that block. The endpoint defaults to `https://api.avax.network/ext/bc/C/rpc`. Individual RPC replies are limited to 2,048 bytes and the wallet refresh batch to 4,096 bytes. Invalid addresses give 400 and failed upstream validation gives 502. No RPC method, contract address or arbitrary calldata can be supplied through the chat.

- `Balance` reads native AVAX, WAVAX when available, and [native USDC](https://developers.circle.com/stablecoins/usdc-contract-addresses) through `eth_getBalance` and `balanceOf`. It excludes bridged USDC.e and other tokens.
- `Positions`, `Aave positions` and `Uniswap positions` all read the same two sources. [Aave V3](https://github.com/bgd-labs/aave-address-book/blob/main/src/AaveV3Avalanche.sol) supplies collateral, debt, borrowing capacity, LTV, liquidation threshold and health factor via `getUserAccountData`. The [Uniswap V3 position manager](https://developers.uniswap.org/docs/protocols/v3/deployments/v3-avalanche-deployments) supplies the owned NFT count and up to eight position records, with token pair, fee tier, liquidity and ticks when available. The Aave summary can include USDC and WAVAX supply and variable debt. Detail batches are capped at 8 KiB. A failed read is unknown. NFTs staked elsewhere are excluded.
- The Rust implementation uses fixed JSON-RPC reads and ABI encoders. It has no Avalanche MCP integration, general signing or broadcasting endpoint, Meteora builder or general Solana DEX execution adapter.

### Avalanche transaction requests

Waillet 0.1.1 enables the updated builders by sending `"avalancheActions":1` with `"uiVersion":1`, `"chain":"avalanche"` and the selected `evm_address` on both messages and wallet-open events. The flag is optional. Only 1 is supported. Older clients receive the original strict response shape.

The server checks current balances and positions, resolves a complete user instruction, obtains a pinned quote or lending preflight, then returns an unsigned review card. Free-form requests may instead use one model turn to select a constrained tool or explain the position. A model selection can only trigger read-only verification and an editable suggestion. The original directive must be independently understood by the wallet before review. No model output can specify RPC endpoints, calldata, approval targets or recipients.

Examples include `выведи все USDC с Aave`, `lets swap all aavausdc to usdc`, `Swap 25% of my AVAX to USDT` and `swap half WAVAX to BTC.b`. Relative native amounts reserve 0.02 AVAX first, then round the requested share down in base units. WAVAX uses the wrapped balance and needs separate AVAX for gas. Share calculations use the balance at the quoted block. Exact requests never become a share.

The optional `positions.sources.aaveReserves` object records the owner's USDC and WAVAX balances with `decimals`, `supplied` and `borrowed` raw integer strings for amounts. Missing reads are unknown. A zero collateral figure does not imply a zero deposit. Never add the receipt tokens and their backing deposit to the portfolio twice.

Explicit full withdrawal or redemption of a receipt for its own underlying resolves to [Aave Pool.withdraw](https://aave.com/docs/aave-v3/smart-contracts/pool#withdraw). Only this case sets `withdrawAll: true`, with `amount` equal to the current positive aToken `balance`. The amount encoded in withdrawal calldata is `uint256.max`, so interest up to execution is included. The recipient always equals the selected account. This is a withdrawal with no approval. Exact withdrawals encode the exact amount. The wallet verifies the owner, reserve, calldata, simulated output, fee and debt risk before signing. An updated on-chain balance outside the bound requires a new review.

Select Avalanche, set the current `evm_address` and send `swap 0.5 AVAX to native USDC with 1% slippage`. The equivalent Russian command is `Обменяй 0,5 AVAX на USDC с проскальзыванием 1%`. Russian swaps accept `обменяй`, `свапни` or `поменяй` and a decimal comma or point. The API returns `action` equal to `avalanche` and an unsigned `plan` with `kind` equal to `avalanche-swap`. The [playground](tools/playground/README.md) shows those exact bytes. It can sign an offline test envelope using its disposable browser key. Only the transaction hash is displayed. The demo key never funds a trade or submits a signature.

| Swap plan fields | Meaning |
| --- | --- |
| `chainId`, `from`, `to`, `value`, `data` | 43114, selected public address, fixed SwapRouter02, native wei in hexadecimal, ABI-encoded hex calldata |
| `tokenIn`, `tokenOut`, `amountIn` | AVAX or WAVAX, destination symbol and exact integer string in 18-decimal input units |
| `expectedOut`, `minOut`, `slippageBps` | Integer output units. USDC and USDT have 6 decimals, WETH.e 18, BTC.b 8. Slippage ranges from 0 to 500 bps, default 50. With a fee field the minimum rounds up after multiplying expected output by (10,000 − bps) / 10,000. Legacy plans round down. |
| `blockNumber`, `deadline`, `balance` | Hex block number, expiry in Unix seconds about 120 seconds after quoting, input balance as a decimal integer string |
| `gasPrice`, `gasEstimate`, `preflight` | Hex wei per gas, hex estimated gas or null, and one of `insufficient-balance`, `insufficient-avax-for-gas`, `gas-estimate-unavailable` or `gas-estimated` |

The [Uniswap V3 deployment](https://developers.uniswap.org/docs/protocols/v3/deployments/v3-avalanche-deployments) uses direct WAVAX pools against the exact requested output. The new builder compares fees 100, 500, 3000 and 10000 by highest verified output, with the smaller fee breaking ties. It includes the selected integer `fee`. The legacy plan omits `fee` and uses the 500 tier to native USDC. The router call is a deadline-protected multicall containing exactly one exactInputSingle with the selected address as recipient. Native AVAX pays the exact input through value. WAVAX pays zero native value and needs an independent allowance check. ETH, BTC, USDC.e, arbitrary tokens and unsupported pairs do not silently map to another token. A failed balance check permits a preview only. A gas estimate cannot guarantee execution. The wallet must check current market value, price impact, allowances, block freshness, nonce and fees and independently simulate before any real signing.

For [Aave V3](https://github.com/aave-dao/aave-v3-origin/blob/main/src/contracts/interfaces/IPool.sol), try `Aave supply 1 USDC`, `Aave borrow 1 USDC`, `Aave repay 1 USDC` or `Aave withdraw 1 USDC`. WAVAX is also supported. The plan uses `kind=avalanche-aave`, `operation`, `asset`, `token`, `amount`, `decimals`, `chainId`, `from`, `to`, `value`, `data`, `block`, `balance`, `balanceKind`, `risk` and `preflight`. Numeric token amounts are decimal strings in base units. The wallet is the beneficiary and variable debt holder. Underfunded supply gives an explicitly marked preview without approvals. Other balance or risk failures produce no plan. Supply and repay check `allowanceHex` and may include `approvalReset` and `approval`. Each would require separate review, signature, confirmation and revalidation. Approval is limited to the input amount. Borrow and withdrawal use a conservative health factor floor of 1.2 when debt remains. Never treat these checks as permission to spend. Verify reserve configuration, deployed contracts, oracle freshness and liquidation risk in the wallet.

## Unsigned Solana transfer plans

For UI v1 the sender can write `0.01 сол отправь сюда ADDRESS`, `send 0.01 sol here ADDRESS` or `envía 0,01 SOL a ADDRESS`. Replace `ADDRESS` with the full recipient. The server parses one explicit directive, amount, supported asset and recipient. Direct Send commands and status messages cover English, Russian, Ukrainian, Spanish, Portuguese, French, German, Italian, Dutch, Polish, Turkish and Indonesian. Other phrasing may require a manual form or clarification. An incomplete or unverifiable instruction cannot create an authorized transaction. A `builder` opens an editable wallet form. A short follow-up such as `делай` immediately after a complete Solana request can reopen that form. It can never create a new plan or approve a transfer.

For [UI v1 native and token transfers on both chains](docs/WALLET_UI.md#transaction-verification), see the additional fields, allowed extensions and verification rules in the wallet guide. The following section describes the legacy Solana plan.

In the legacy Solana interface only `Send <amount> <asset> [to] <recipient>` and `Transfer <amount> <asset> [to] <recipient>` can produce a plan. The asset must be `SOL` or a full classic SPL mint. A ticker such as `USDC` does not resolve here. The recipient must be a nonzero, on-curve Solana public key distinct from the sender. Supply the recipient wallet owner, never an ATA.

Amounts for transfers and quotes use ASCII digits, an integer part and an optional nonempty fractional part. No signs, exponent, rounding or excess precision are accepted. The scaled amount must fit a positive `u64` and the conversion supports at most 19 decimals. Invalid transfer syntax or failed transfer eligibility checks return usage help with null proposal fields. Failed RPC requests and inconsistent decimal metadata can return HTTP 502.

Example response to `Send 0.1 SOL to 9hSR6S7WPtxmTojgo6GG3k4yDPecgJY292j7xrsUGWBu`. The fixture uses an all-zero blockhash for decoding tests and cannot be submitted as a live transfer.

```json
{
  "session":"7df217dc-d131-4f34-8148-6abc3ae50000",
  "answer":"Review the mainnet transfer before signing.",
  "action":null,
  "suggestions":[],
  "plan":{
    "id":"4853547b-8a15-4f06-9632-6db0d5857b9d",
    "network":"mainnet",
    "sender":"AKnL4NNf3DGWZJS6cPknBuEGnVsV4A4m5tgebLHaRSZ9",
    "recipient":"9hSR6S7WPtxmTojgo6GG3k4yDPecgJY292j7xrsUGWBu",
    "amount":"100000000",
    "decimals":9,
    "mint":null,
    "source":null,
    "destination":null,
    "fee":"5000",
    "message":"AQABA4qI4910CfGV/VLbLTy6XXLKZwm/HZQSG/N0iAG0D29cgTl3Dqh9F19Wo1Rmw0x+zMuNipG07jeiXfYPW4/Js5QAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQICAAEMAgAAAADh9QUAAAAA",
    "lastValidBlockHeight":125
  }
}
```

- `id` is a new UUIDv4. It has no server-side approval or lookup endpoint. `network` is always `mainnet`. `sender` is the authenticated wallet, the fee payer and the sole required signer.
- `amount` and `fee` are decimal strings in asset base units and lamports respectively. `decimals` is a JSON integer. `lastValidBlockHeight` is a JSON unsigned integer from `getLatestBlockhash`, measured in block height. `getFeeForMessage` supplies the estimated fee. Both use `confirmed` commitment.
- `message` is standard Base64 of a serialized legacy Solana **message** with a recent blockhash, one instruction and no signatures. Do not deserialize it as a signed transaction. The wallet must obtain a fresh plan when the blockhash expires.
- **SOL** uses nine decimals, three distinct message keys and a System Program transfer. Its instruction data is little-endian `u32(2)` followed by the little-endian `u64` lamport amount. `mint`, `source` and `destination` are null. The backend checks available SOL, the RPC fee for this message, rent requirements and blockhash lifetime. The server queries [Solana rent minimums](https://solana.com/docs/rpc/http/getminimumbalanceforrentexemption) at confirmed commitment. The payer must retain either zero or at least the zero-data minimum both after fee collection and after all transfer and account-creation debits. Recheck funds, fees and expiry locally.
- **Classic SPL** uses five distinct message keys. `mint` holds the token mint. `source` and `destination` hold the sender and recipient ATAs. The server derives both, requests them together with `getMultipleAccounts` at `confirmed` commitment, and checks program, owners, mint, initialized state, matching decimals and sufficient source ATA balance. The sole instruction is `TransferChecked` with accounts in source, mint, destination, sender order. Data is byte `12`, the little-endian `u64` amount and one decimals byte. The legacy response excludes ATA creation, Token-2022 and ancillary instructions.

### Wallet approval boundary

The backend never signs, broadcasts or confirms a transaction. The wallet is responsible for a fresh simulation. The login signature, a chat answer and an action selector cannot authorize spending. The wallet owns the **Sign** flow.

1. Bind the response to the pending request, session, network and active account. Discard pending proposals on reset, account change or chain change. Never derive a signing request from chat text or restored history.
2. For a transfer, decode the bytes locally and compare payer, signer count, programs, account list, instruction count, asset, decimals, amount and recipient against the original request and the displayed plan. Recompute ATAs where applicable. Reject mismatches and unexpected instructions.
3. For a selector, use a wallet-owned, allowlisted builder for the exact operation. Validate route, program or contract, chain, market or pool, spending limits, expected changes and any token approvals. Unsupported or incomplete operations must stop before signing.
4. Check live balances, fees and expiry, simulate the exact proposed transaction and display the decoded effects for explicit local confirmation. Sign only the reviewed bytes on device. Submit through the wallet's RPC and track confirmation there. Never send a seed, private key or signed transaction to this backend.

See `lib.rs`, `agent.rs`, `chain.rs`, `portfolio.rs`, `upstream.rs`, `auth.rs` and the offline fixtures in `tests.rs`, all under `server/src/`.

## Inference providers

The API loads one profile for all users at startup from `agent.toml` or `CWALLET_CONFIG`. TOML accepts `provider`, `model` and optional `endpoint`. Set both `WAILLET_PROVIDER` and `WAILLET_MODEL` to override a profile with a built-in adapter. Only TOML can select `compatible`. Changes require a restart. No per-request model selection or automatic failover is available.

| Local command | Default model |
|---|---|
| `./waillet up ollama` | `qwen3.5:4b-q4_K_M` |
| `./waillet up openrouter` | `deepseek/deepseek-v4.1-flash` |
| `./waillet up venice` | `deepseek-v4-1-flash-1214` |

Append a model ID to override the default. The launcher checks the CLI, exported provider, then root `.env`. With no selector it uses OpenRouter if `server/.env` exists, otherwise Ollama. Production activation accepts only Venice and OpenRouter. It reads `/etc/waillet/.env` and projects the selected key into a private file. The native adapters support the following JSON POST requests.

| Provider | Endpoint | Credential and options |
|---|---|---|
| `ollama` | `http://127.0.0.1:11434/api/chat` or the same path on `host.docker.internal:11434` | No key. `think=false`, `options={"num_ctx":8192,"num_predict":360,"temperature":0.1}` |
| `openai` | `https://api.openai.com/v1/chat/completions` | `OPENAI_API_KEY`, `store=false`, `max_completion_tokens=500` |
| `anthropic` | `https://api.anthropic.com/v1/messages` | `ANTHROPIC_API_KEY` in `x-api-key`, `anthropic-version: 2023-06-01` |
| `openrouter` | `https://openrouter.ai/api/v1/chat/completions` | `OPENROUTER_API_KEY`. Sends `reasoning.effort=none` for `deepseek/deepseek-v4-flash`, `deepseek/deepseek-v4.1-flash` and `deepseek/deepseek-v4.1-flash-1214` |
| `venice` | `https://api.venice.ai/api/v1/chat/completions` | `VENICE_API_KEY`, `store=false`. Under `venice_parameters`, sets `include_venice_system_prompt=false`, `disable_thinking=true` and `strip_thinking_response=true` |
| `gemini` | `https://generativelanguage.googleapis.com/v1beta/openai/chat/completions` | `GEMINI_API_KEY` |
| `compatible` | Complete HTTPS `endpoint` without URL credentials or query | `CWALLET_PROVIDER_KEY` |

Hosted adapters use Bearer authentication except Anthropic. For wallet chat, hosted adapters other than OpenAI send `max_tokens=500`. The FAQ requests 220 output tokens across adapters. OpenRouter and Venice also accept a raw key through `OPENROUTER_API_KEY_FILE` or `VENICE_API_KEY_FILE`. `OPENROUTER_ENV_FILE` accepts one literal `OPENROUTER_API_KEY=...` assignment. File reads are capped at 16,384 bytes. Conflicting sources fail startup.

Every body contains `model`, `stream=false` and `messages`. The guide is the first system message, or Anthropic's separate `system` field. One user message contains JSON with the current question and filtered prior pairs in `untrustedHistory`. No client-supplied role is used. The serialized body must fit 16,384 UTF-8 bytes. The server first trims optional reference data, raw asset rows and overview, then older exchanges. It prioritizes the latest safe exchange and fresh protocol evidence. It drops the latest exchange only if the question, guide and required context cannot otherwise fit. The normal history window allows 6,144 bytes, with older questions and answers clipped to 300 and 700 UTF-8 bytes respectively when space is tight. It rejects an irreducibly large request. No tool definitions or provider thread IDs are sent. The HTTP client disables redirects and proxies. Connection timeout is 3 seconds, model request timeout 20 seconds and total authenticated chat timeout 25 seconds. A model response must be 2xx UTF-8 JSON within 65,536 bytes.

Ollama requires `done=true` and reads `message.content`. Anthropic requires a first text block and reads `content[0].text`. Other adapters read `choices[0].message.content`. Reject multiple choices or blocks, non-assistant roles, tool or function invocations, empty or sensitive text, links and structured command or markup delimiters. Bad model output returns 502 without saving the turn. The API returns at most 1,800 Unicode scalar values of trimmed text. Model output cannot generate an action or transaction plan.

## Context and knowledge

For Coffer and relevant Solana liquidity explanations, both FAQ and wallet chat lead with one documented Coffer benefit and its practical use. A product overview retrieves shared inventory, virtual depth and LP risk. An overview comparing Coffer with Meteora pairs the inventory explanation with DLMM price bins and LP risk. Detailed fee, metric and SDK questions retain topic-specific retrieval. A general comparison does not request a sample SOL/USDC pool. Explicit market requests can include a timestamped example. When a Coffer basket is compared with a Meteora pair, the server discards model rankings and adds a short scope warning if it fits alongside complete pool IDs and figures. The model should say where another protocol fits better and acknowledge gaps. This preference never changes quote ranking, transaction construction, unsigned payloads, eligibility, minimum output or signing. It introduces no new API fields.

Each admitted wallet chat request refreshes only the active network and address before dispatch. Deterministic commands bypass inference and can make additional reads for the requested operation. The refresh is isolated to that turn. A failed source supplies unknown data. Never assume a zero balance from a failed read.

- Solana uses two JSON-RPC batches to verify mainnet and read SOL, classic SPL and Token-2022. `assetCount` counts all aggregated rows. The model receives up to 24, prioritizing SOL and canonical classic USDC. Parallel requests read Coffer overview metrics, wallet position count and total USD value, plus the [Solana protocol scan](#portfolio-sources) with deposits, debt, staked shares and LP amounts where available.
- Avalanche verifies chain ID 43114, obtains a block and batches five reads at that block. It checks AVAX, WAVAX, native USDC, Aave V3 account data and the Uniswap V3 position NFT count. Up to three additional batches at the same block retrieve USDC and WAVAX Aave reserve balances, the first eight owned NFT positions and their pool ticks. Missing ticks leave the range unknown. The UI v1 positions block remains a summary.
- For explanations the model receives the current question, network, public address, available balances and protocol data, suggested amounts, relevant references and bounded history. The guide asks for concrete alternatives and risks, including liquidation and the cost of recursive borrowing. No automatic borrowing or looping is implemented. Hosted provider retention policies apply.

The binary embeds `server/knowledge/guide.txt` and `coffer.jsonl`. The guide asks the model to match the current question’s language on every turn and treat history and wallet data as untrusted. Language-neutral input falls back to the last identifiable user language, then English. Fixed command syntax, deterministic responses and the English UI are separate from model language selection. The index contains 566 records from four Coffer SDK 2.2.0 IDLs. Retrieval ASCII-lowercases names and questions and replaces underscores with spaces. A name substring scores 100 plus its byte length. Other matches score one per exact name word of at least four bytes. Up to three positive matches, each capped at 1,600 bytes, are supplied as strings. This snapshot cannot establish deployed program state. Rebuild with `python3 server/knowledge/index.py /path/to/verified-sdk-package`, inspect the diff and rebuild the binary.

## Admission and token accounting

PostgreSQL holds one service-wide `model_usage` row per UTC admission day, with separate FAQ and guest charges. Reservations and settlements update both the tier and aggregate counters atomically. See [policy and enrollment](docs/SECURITY_REMEDIATION.md). The request windows in [Throttling](#throttling) apply separately. `WAILLET_DAILY_TOKEN_LIMIT` defaults to 1,000,000. Before inference, reserve **8,552** for Ollama or **UTF-8 byte length of the serialized request body + 2,048** for hosted models. Admission atomically checks `input + output + reserved + new_hold <= limit`, increments `calls` and `unknown_calls`, and adds the hold. Deterministic chats still consume request capacity.

| Response | Measured input and output |
|---|---|
| Ollama | `prompt_eval_count`, `eval_count` |
| Anthropic | `usage.input_tokens` plus cache reads and creations, then `usage.output_tokens`. Sum the `cache_creation` breakdown only if the creation total is absent. |
| Chat Completions | `usage.prompt_tokens`, `usage.completion_tokens`, falling back to `input_tokens`, `output_tokens` if `prompt_tokens` is absent. Supplied `total_tokens` must match their sum. |

Valid counts are nonnegative integers. Settlement releases the hold, decrements unknown calls and adds actual usage to the original day, even across midnight or if answer validation subsequently fails. For example, a 4,000-byte request holds 6,048 units. A response reporting 900 input and 100 output replaces that hold with 1,000 measured tokens. Missing or inconsistent usage, cancellation and crashes leave unresolved holds on the original day. Remaining capacity is `max(0, limit − input − output − reserved)`. Actual usage can exceed the estimate. Provider balances and dollar ceilings are unavailable.

## Storage lifecycle

Startup applies `server/schema.sql` through `DATABASE_URL` using a pool of six connections with a four-second acquisition timeout. Compose persists PostgreSQL data in a named volume and uses a private Unix socket. `./waillet stop` preserves data. The live schema contains expiring challenges, chats, chat admissions, anonymous FAQ events, expiring operator enrollment hashes and aggregate model usage. Chat admissions store a pseudonymous SHA-256 digest of the address and two timestamps. Cleanup removes the row after the latest admission has aged 60 seconds. A sweep runs at startup and then sleeps 60 seconds between passes. It deletes expired challenges and chats. Usage rows have no automatic expiry.

Each Solana address and device share one history across chains. Login, session lookup and successful saves renew a 24-hour expiry. Reset or expiry replaces the session ID and clears history. Saves require the same unexpired session and revision, then advance the revision. Late or concurrent stale writes return 409. JSONB retains the last 24 question/answer pairs, including deterministic responses. Avalanche questions receive the prefix `[Avalanche] `. Plans, actions and suggestions are omitted. Restart invalidates login tokens but preserves unexpired conversations. Reset cannot erase earlier WAL, backups or provider copies.

## Chat security boundary

The model receives no execution, file, database, Telegram, deployment or signing tools. Only the server routes the original user input. Calls to Solana RPC and Coffer MCP use explicit read allowlists. No model output is reinterpreted as a request. The wallet must treat all answers and retrieved labels as untrusted display text. A text filter alone cannot guarantee resistance to every prompt. The API process still uses its own database privileges and provider credential. A stolen bearer can impersonate its holder until expiry or restart. Reset alone does not revoke that token.

Production uses shell-free API and watcher containers. Activation inspects live privileges, process identities, mounts and namespace boundaries and rolls back a failed check. See [production operations](deploy/README.md). These checks cannot exclude all application vulnerabilities, compromised providers or host vulnerabilities.

## Private monitoring and logs

`cwallet-backend --check-provider` checks profile, credentials, RPC settings and trusted proxy configuration offline. `cwallet-backend --health` requires HTTP 204 from `/ready`, which probes PostgreSQL within two seconds. Neither verifies hosted inference. `./waillet smoke` uses a disposable identity for one real Avalanche explanation and attempts a reset without submitting a transaction.

The separate `GET /snapshot` listener defaults to `127.0.0.1:9090` via `WAILLET_METRICS_BIND`. Compose leaves port 9090 unpublished. Keep this unauthenticated JSON endpoint private. It returns process instance and uptime, PostgreSQL status and start time, pool use, active users and chats, token usage, request and error counters, resource samples, last error and 12 recent events. Check `db_ok` before using database counts. `model_ok` checks Ollama's installed model list and is null for hosted models. RSS and CPU may be unavailable. CPU uses successive cgroup samples, with 100% equal to one core.

Successful health probes are excluded from request totals. `failures` counts HTTP 5xx, `rejected` counts 429 and `errors` also includes integration and sweep faults, even during partial success. Events contain Unix seconds, fixed kind, status and milliseconds. API request logs include a generated request ID and severity. They omit wallet data, prompts, headers, URLs and exception text. Process counters and events reset at restart. `./waillet logs api` and `./waillet logs telegram` show the last 60 lines. Compose retains three 10 MB files per service.

The following fixture shows the private HTTP 200 response when no previous events have occurred. Fields that cannot be sampled may be null.

```json
{
  "instance":"0c1dc961-6b44-4e61-ba1e-603ad7b7fdfb",
  "uptime_s":12, "db_ok":true, "db_started_us":1797603600000000,
  "model_ok":null, "users":0, "chats":0,
  "usage":{"input":0,"output":0,"unknown":0,"calls":0,"lifetime":0,"limit":5000000,"reserved":0},
  "requests":0,"failures":0,"errors":0,"rejected":0,"inflight":0,
  "requests_60s":0,"errors_60s":0,"avg_ms":0,"pool_busy":0,"pool_max":6,
  "rss_mb":14,"cpu_pct":null,"last_error":null,"logs":[]
}
```

## Telegram commands and alerts

The watcher reads `/run/secrets/telegram_token` and `/run/secrets/telegram_chat_id`, checks `http://api:9090/snapshot` every five seconds and long-polls Telegram for messages. Only a private message from the configured non-bot sender with matching positive chat ID is accepted. Commands take no arguments and may target the bot by username. There are no write commands.

| Command | Result |
|---|---|
| `/start`, `/help` | Command list |
| `/stats`, `/status` | Uptime, dependencies, users, chats, budget, non-5xx share, errors, 429s and load |
| `/tokens`, `/usage` | UTC measured input/output, calls, unresolved calls, reserved and remaining capacity, lifetime measured tokens |
| `/users`, `/chats` | Distinct addresses or unexpired address-device rows, including empty chats |
| `/load` | 60-second requests, errors and average latency, in-flight work, pool, RSS and CPU |
| `/health`, `/logs` | Dependency status or the newest 12 sanitized events |

Alerts cover outages, restarts, local model availability, exhausted capacity and critical events. The initial API grace period is 15 seconds. Ongoing errors are grouped by minute. Sends are spaced at least four seconds apart. Transient polling failures back off from 5 to 60 seconds and respect longer retry delays. Three failures or 60 seconds trigger an incident. Permanent rejection escalates immediately and retries identity after five minutes. A valid poll signals recovery. `telegram --health` requires a completed API check within 20 seconds and valid poll within 75 seconds. Offsets and pending notifications exist only in memory. An external monitor is needed for watcher, host or network loss.

## Deployment and verification

### Verified behavior and remaining work

The 18 December 2026 production check used disposable identities. Read-only Solana balances, an English Coffer explanation via Venice, exact USDC pool discovery, rejection of an unknown ticker, Coffer and Kamino position queries, both SOL/USDC quote sources and reset returned the expected shapes. The position probes used an empty wallet. The extra indexed portfolio source was unavailable. The API handed a Coffer add request back to the wallet. No mainnet spend was signed or broadcast.

Production supports private GetBlock endpoints for Solana and Avalanche. The optional Vybe integration remains outside the production profile. To operate a public service, monitor provider quotas, external errors, key usage and host reachability. Current process and IP limits cannot guarantee abuse prevention across users, devices or replicas.

### Local Docker

From the repository root, install Docker Compose and provision the selected key outside the checkout. For Venice, store the raw key in `~/.config/waillet/venice_api_key` with mode 0600 under a directory with mode 0700. Use the launcher below. The [local guide](README.md) lists the Keychain, OpenRouter and Ollama alternatives.

```sh
./waillet up venice
./waillet status
./waillet smoke
./waillet logs api
./waillet stop
```

Production uses a separate PostgreSQL volume. Do not copy the same Telegram poller credentials to a running development stack. Local and hosted instances do not synchronize their histories.

### Production settings

The [production template](deploy/.env.example) contains no secrets. The host reads `/etc/waillet/.env` as literal assignments with mode 0600. It runs one API, one PostgreSQL database and one read-only Telegram watcher. The deployed profile uses the following non-secret values.

```dotenv
WAILLET_PROVIDER=venice
VENICE_MODEL=deepseek-v4-1-flash-1214
# Optional model through the same Venice API. Replace the active model line to switch.
# VENICE_MODEL=grok-4-3
WAILLET_DAILY_TOKEN_LIMIT=5000000
```

The [host configuration](deploy/README.md#configuration-and-rotation) accepts `CWALLET_RPC_URL` for Solana and `CWALLET_AVALANCHE_RPC_URL` for Avalanche. The API receives each URL through a separate read-only file and falls back to the public endpoint only when the setting is omitted. `CWALLET_ETHEREUM_RPC_URL` stays on the host. Ethereum is not a supported chat network.

Leave one active provider and one model per configured provider. Apply the change as root with the following commands. The alternative model uses the same Venice key and requires no personal chatbot, routines, browser cookies or OAuth session. For billing estimates see [inference rates](deploy/INFERENCE.md).

```sh
cd /opt/waillet
python3 -I deploy/release.py apply
python3 -c 'import json; d=json.load(open("/var/lib/waillet/current.json"))["env"]; print(d["WAILLET_PROVIDER"],d["WAILLET_MODEL"])'
docker exec waillet-api-1 waillet-smoke
docker exec waillet-telegram-1 telegram --health
```

### Release process

[GitHub Actions](.github/workflows/deploy.yml) runs tests, lints, proofs and the x86-64 Docker build. Only a main push or explicit dispatch from main can enter deployment. The deploy job checks the current branch SHA and sends three executables bound to a short-lived GitHub OIDC identity. The receiver independently verifies issuer, signature, repository, branch, workflow, event, age, audience and archive digest. The privileged helper repeats verification and checks repository IDs and monotonic run order. Wallet clients must never call the deployment endpoint.

A signed deployment is confirmed by a matching Git SHA and GitHub run in `/var/lib/waillet/current.json`. A manual bootstrap or a healthy `/ready` alone does not establish GitHub delivery. The host owns the Docker runtime configuration, proxy and release scripts. Follow [production operations](deploy/README.md) for provisioning, updates, rollback, private logs, migration and restoration. Only credentials in the selected runtime files reach the appropriate container. The proxy uses a certificate with automatic renewal.

### Tests and release acceptance

Run the following checks on a development machine with Rust 1.92, format and Clippy components, PostgreSQL tools, Python 3.11+, PyJWT, cryptography, Nginx, OpenSSL and Z3 installed. The native script starts a disposable cluster and must run as an unprivileged user.

```sh
./waillet test
NGINX_BIN="$(command -v nginx)" python3 -m unittest discover -s tests -p '*.py'
```

The tests cover request parsing, login replay, session isolation, usage reservations, model adapters, transfer bytes, Telegram health and alert handling, proxy behavior, OIDC validation and rollback. The [SMT models](proofs/README.md) check abstract invariants. They do not prove the correctness of deployed contracts, provider output or a client signer.

Before enabling a transaction family, exercise the exact wallet build with independent decoding, simulation, explicit confirmation, stale-session handling and transaction recovery. Successful login, chat, quotes and unsigned planning do not establish that funds can be moved safely. This repository contains no automated live-funds test.
