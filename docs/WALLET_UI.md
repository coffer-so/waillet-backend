# Wallet UI v1

The production endpoint is `POST https://waillet-be.coffer.so/v1/chat`. Both chat modes use the existing Bearer token and return one JSON object. Set `uiVersion: 1` to request typed blocks. Omitting it on a message keeps the original response shape. Enable v1 only after the client has a v1 decoder. The [standalone Coffer FAQ](../SPEC.md#public-coffer-faq) has no connection to this session or its cards.

[Response schema and wallet-open request](wallet-ui.schema.json) · [Unsigned examples](examples/) · [Login and reset](../SPEC.md#sign-in-with-a-solana-wallet) · [Local approval](../SPEC.md#wallet-approval-boundary)

## Avalanche actions in Waillet 0.1.1

Include `avalancheActions` with integer value 1 for both Avalanche request types. Omit it on Solana. The [transaction contract](../SPEC.md#avalanche-transaction-requests) defines the optional per-user Aave positions, full withdrawal marker and swap fee. Old clients can continue to omit this capability.

```json
{"session":"7df217dc-d131-4f34-8148-6abc3ae50000","uiVersion":1,"chain":"avalanche","evm_address":"0x1111111111111111111111111111111111111111","avalancheActions":1,"message":"withdraw all USDC from Aave"}
```

Show supplied and borrowed tokens separately from Aave collateral. Use the actual deposit when displaying a full redemption. Independently validate the operation and full versus exact amount using the current message. For swaps verify the fee tier, output contract, decimals and minimum output locally. Check gas and simulate again before signing. A prefill is editable and can never open signing by itself.

## First request after unlock

1. Unlock locally. Read the selected public address, active chain and storage schema version. Complete [challenge and login](../SPEC.md#sign-in-with-a-solana-wallet). Hold the JWT in the background context. Never transmit the vault, seed, private key, raw storage, keychain data or signature beyond the dedicated login proof.
2. On each wallet open, show one incoming chat bubble in a loading state. Dispatch this event once from the extension background context. Coalesce duplicate renders. Use the same event on account or chain switch, bound to the new account. Use the authenticated session UUID, replacing the example value.
3. Replace that bubble with the result. Never append a fake user message or persist the welcome in chat history. Discard outdated responses after changing account, session, network or lock state. Opening does not call an LLM, consume a chat turn, modify history, extend the session or create a transaction. The API checks the active address/device/session before and after the reads.

```json
{"event":"wallet_open","session":"7df217dc-d131-4f34-8148-6abc3ae50000","uiVersion":1,"storageVersion":1,"chain":"solana","locale":"ru"}
```

`storageVersion` is the negotiated local storage **schema** version, currently integer 1. It is echoed on welcome. The backend does not read or migrate extension storage. The separate `uiVersion` selects the wire format. Supported scripted headings use `en` (default) or `ru`. The client can translate fixed labels. For Avalanche use `"chain":"avalanche"` and include `"evm_address":"0x..."` with the full nonzero public C-Chain address. Never include an EVM address on Solana. The Solana owner comes from the JWT. A submitted EVM address is public read context and must match the selected local signing key before any review. Responses always cover **one** selected account on one network. The wallet owns the list of accounts.

[Full welcome response](examples/wallet-open.json). The five blocks appear in order.

| Block | Display |
|---|---|
| `text` | `answer` as plain text, once. |
| `portfolio` | Token balance in USD, per-token price and raw amount. Use the known subtotal label when incomplete. |
| `positions` | Separate protocol and staking rows. No addition to the token total. |
| `priceChanges` | 24-hour price movements joined by chain and asset identifier. This excludes transfers, cost basis and wallet profit or loss. |
| `opportunities` | Up to two lending and two DEX markets ranked by observed APY within each group. Display protocol, assets, APY, TVL, sample time and risk context. No execution control. |

Opening is limited to one event per authenticated Solana address per chain per ten seconds per API process and shares the normal read quota. A different EVM address on the same login does not reset this window. On 429 keep any matching in-memory result, respect `Retry-After` and avoid a retry loop. On 409 discard pending results and reload the current login. On 401 reauthenticate. On unknown schema or 400/422 avoid silently downgrading an action into a legacy plan. A wallet open with a message is invalid.

## Extension integration

### Current extension behavior

[Extension main at `e774219`](https://github.com/coffer-so/waillet-extension/tree/e774219a9fe65a411fa78261abfef09e71723065/src) still uses legacy chat. Its [API origin][env] comes from `VITE_AGENT_API_URL` and defaults to `http://127.0.0.1:8787`. Configure the production origin and extension host permission together. Deploying the backend alone leaves these client behaviors unchanged.

| Client code | Current behavior |
|---|---|
| [`shared/api/queries/chat/index.ts`][api] and [`shared/types/agent.ts`][types] | Sends `session`, `message`, `chain` and an Avalanche-only `evm_address`. Reads `session`, `answer`, `plan` and `action`. Ignores `suggestions` and `ui`. |
| [`Chat/lib/createAgentTransport.ts`][transport] and [`MessagePart/partRegistry.ts`][registry] | The AI SDK awaits the full JSON response, then streams `reply.answer` locally. The only registered data parts are `data-proposal` and `data-notice`. No server streaming endpoint is needed. |
| [`Chat/hooks/useAgentChat.ts`][turn] and [`Chat/lib/buildProposals.ts`][build] | Unlock triggers login only. Any non-null plan goes to the Solana verifier. With a null plan, the [local parser][parser] accepts Coffer swaps, AVAX or USDC sends on Avalanche and Aave USDC supply or withdrawal from the original message. Local requests wait for [stream completion][finish] before entering review. |
| [`BalanceBar`][bar], [`usePortfolio.ts`][portfolio] and [`TokensModal`][tokens] | The balance bar sums priced assets across both chains using local adapters and price queries. The token modal shows the active chain. The v1 welcome covers one account on one chain and reports any missing prices. Keep its subtotal separate. |

### Check both clients before a backend change

Read the remote refs without changing either working tree. If a revision changed or a branch disappeared, review the current request and response handlers before release.

```sh
git ls-remote --symref git@github.com:coffer-so/frontend.git HEAD refs/heads/feature/home-ai-faq-1218
git ls-remote --symref git@github.com:coffer-so/waillet-extension.git HEAD
```

- **Site, 2026-12-18.** [Main `bb092caf`](https://github.com/coffer-so/frontend/blob/bb092caf4f3ab3cb0ed326183d09e42ba6f2e55d/src/pages/lite/Explore/ExploreLite.tsx#L20) still renders HowItWorks. The [FAQ branch at `9a5fbfa1`](https://github.com/coffer-so/frontend/blob/9a5fbfa11f3ccdf06cadb07416ea19937b09bafc/src/shared/api/queries/faq/askCoffer.ts#L17-L46) sends only `question` to the [anonymous FAQ](../SPEC.md#public-coffer-faq) and reads `answer`. Check CORS from both allowed origins and test 429 responses. The client caps `Retry-After` at one hour even when the daily limit lasts longer. The [production workflow](https://github.com/coffer-so/frontend/blob/bb092caf4f3ab3cb0ed326183d09e42ba6f2e55d/.github/workflows/deploy-prod.yml#L22-L27) pulls main. Verify the live build separately.
- **Chrome, `e774219`.** [Nginx](../deploy/edge/tls.conf.in) discards any incoming `X-Waillet-Client`. Only on `/v1/chat` with an origin matching `^chrome-extension://[a-p]{32}$` does it forward `X-Waillet-Client: chrome`. The backend receives no extension ID. This hint grants no permissions.
- **Check both chat modes.** For unversioned Chrome requests, the [compatibility adapter](../server/src/legacy_chrome.rs) removes EVM plans before [proposal handling][build]. Only funded, supported Aave USDC supply or withdrawal plans retain `action` for local construction. Other EVM plans become text-only previews. Existing handoffs without a plan, including sends, stay unchanged. `uiVersion: 1` always selects the full v1 response.

The local API also recognizes the same Chrome origin directly when Nginx is absent. A build targeting loopback only reaches a running local API. For production set `VITE_AGENT_API_URL=https://waillet-be.coffer.so` and verify the corresponding host permission in the built manifest.

### Migration and fallback

1. **Negotiate per request.** Extend the request and reply types. Keep legacy messages unchanged until the bundled Draft 2020-12 decoder and renderers are ready. Validate a v1 reply against the original request, current account, chain and session before updating state. A malformed or unsupported response gets a local notice and no actions. Never replay a failed message through legacy chat. Apply any rollback to subsequent messages.
2. **Load welcome separately.** After [`ensureSession()`][session], use a dedicated read with the `walletOpenRequest` definition and the [local schema version][vault]. The normal message helper requires text. On HTTP 409, reauthenticate, reload server history and discard conflicting cards. Never reset or replay the request automatically. For welcome, preserve history, refresh the login on conflict and retain `Retry-After` on 429 before the [Axios interceptor][axios] drops the headers. If unavailable, keep the existing balance bar and composer usable. Replace one ephemeral assistant message through `setMessages`. Keep restored history text-only.
3. **Map blocks to local parts.** Keep the existing `writeText` path for `answer` and skip the matching `text` block in `extras`. Add typed registry components for portfolio, positions, price changes, opportunities, quotes, suggestions and builders. Use a fixed mapping to local components. Ignore executable markup and never interpret server strings as callbacks. Invalidate pending parts on lock, account change, chain change or reset.
4. **Gate every proposal.** Route a validated v1 transaction by kind before calling the legacy plan handler. Keep previews read-only. The [Solana verifier][verify] requires one instruction and does not compare the plan to the user's text. Add independent intent checks, explicit support for associated token account creation and token extensions, and a separate Avalanche decoder before enabling those reviews. Queue only locally verified requests tied to the pending turn. Disable unsupported builders and leave `prefill` as a draft.

[env]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/shared/config/env.ts#L4-L8
[api]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/shared/api/queries/chat/index.ts#L57-L72
[types]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/shared/types/agent.ts#L1-L26
[transport]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/pages/Home/components/Chat/lib/createAgentTransport.ts#L152-L180
[registry]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/pages/Home/components/Chat/components/MessagePart/partRegistry.ts#L8-L21
[turn]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/pages/Home/components/Chat/hooks/useAgentChat.ts#L155-L190
[build]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/pages/Home/components/Chat/lib/buildProposals.ts#L22-L54
[parser]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/pages/Home/components/Chat/lib/parseCommand.ts#L58-L67
[finish]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/pages/Home/components/Chat/hooks/useAgentChat.ts#L93-L105
[bar]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/pages/Home/components/BalanceBar/BalanceBar.tsx#L37-L61
[portfolio]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/pages/Home/lib/usePortfolio.ts#L8-L34
[tokens]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/pages/Home/components/TokensModal/TokensModal.tsx#L19-L33
[session]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/providers/AgentProvider/AgentProvider.tsx#L89-L100
[vault]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/shared/lib/vault/store.ts#L8-L20
[send]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/shared/api/queries/chat/sendChatMessage.ts#L12-L34
[axios]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/shared/api/instances/agent.ts#L53-L66
[verify]: https://github.com/coffer-so/waillet-extension/blob/e774219a9fe65a411fa78261abfef09e71723065/src/shared/chains/solana/transferPlan.ts#L133-L167

Example request adapter. Call this from an extension context with host permission. Supply a bundled JSON Schema 2020-12 validator and a current-account check. Server times are Unix seconds unless specified.

```ts
async function askWallet(ctx, input, validateV1, stillCurrent) {
  const account = ctx.chain === "solana" ? ctx.solanaAddress : ctx.evmAddress
  const body = {
    session: ctx.session,
    chain: ctx.chain,
    ...(ctx.chain === "avalanche" ? {evm_address: account} : {}),
    uiVersion: 1,
    ...(input.kind === "open"
      ? {event: "wallet_open", storageVersion: ctx.storageVersion, locale: ctx.locale === "ru" ? "ru" : "en"}
      : {message: input.text})
  }
  const response = await fetch("https://waillet-be.coffer.so/v1/chat", {
    method: "POST", redirect: "error", credentials: "omit", cache: "no-store",
    headers: {"Authorization": "Bearer " + ctx.token, "Content-Type": "application/json"},
    body: JSON.stringify(body), signal: ctx.abort.signal
  })
  if (!response.ok) throw Object.assign(new Error("Wallet request failed"), {
    status: response.status, retryAfter: Number(response.headers.get("Retry-After"))
  })
  const v = await response.json()
  if (!validateV1(v) || !stillCurrent(ctx) || v.session !== ctx.session ||
      v.ui.version !== 1 || v.ui.account !== account || v.ui.chain !== ctx.chain ||
      (input.kind === "open" ? v.event !== "wallet_open" || v.storageVersion !== ctx.storageVersion
        : v.event !== undefined)) throw new Error("Discard wallet response")
  return v
}
```

## User messages and controls

```json
{"session":"7df217dc-d131-4f34-8148-6abc3ae50000","uiVersion":1,"message":"Покажи мой баланс"}
```

A message keeps `answer`, `session`, `plan`, `action` and `suggestions` and adds `ui`. A new `ui.id` identifies this response for deduplication. Never treat it as an authorization or a replay token. Only display blocks actually present. Keep the pending original request locally. Unknown kinds or incompatible schemas must never reach signing. Do not recover actions from restored text. The model may request the read-only dashboard. It cannot provide amounts, calldata, recipient addresses, instructions or controls.

| Type and linked example | Behavior |
|---|---|
| [portfolio](examples/solana-portfolio.json), [positions](examples/avalanche-portfolio.json) | Try `Balance`, `Positions`, `Покажи мой баланс` or `Где я застейкал?`. The assistant can also select this combined view in a natural-language answer. |
| [quotes](examples/quotes.json) | `Quote 0.1 SOL to USDC` displays a read-only comparison. For `Swap 0.1 SOL to USDC` or `Свапни половину SOL на USDC`, match the block against the original local request and active wallet. Show available Coffer and Jupiter routes in human decimal units. Recheck the price on local review before asking for approval. Explicit quotes have no swap controls. If routes are empty, an explicit swap can offer **Recheck** to fetch a fresh price. |
| [builder](examples/builder.json) | `control=open` opens a wallet-owned form. `send` with missing data, Coffer swap/add/remove/create, Jupiter swap, Kamino supply/withdraw/borrow/repay, Avalanche wrap/unwrap/LP or reverse swap require local validation and construction. There are no transaction bytes on these blocks. Disable unsupported forms. |
| [transaction](examples/solana-send.json) | `source=plan` references the one top-level object. `preview` has no signing control. `review` opens the local decoder, simulation and confirmation flow. Only that flow may expose Sign. |
| [suggestions](examples/solana-portfolio.json) | `control=prefill` copies an example into the composer. Never submit automatically. Mark `demo=true` as illustrative. |

Send accepts `Send 0.1 SOL to <wallet>`, `Transfer 1 <mint> to <wallet>`, `Переведи 1 USDC на <адрес>` or `Отправь 0,1 AVAX на кошелёк <адрес>`. Enter full addresses. English uses a decimal point. Russian also accepts the decimal comma. No grouping, exponent, inferred recipient, contact lookup, percentages or chained actions. The extension should convert its contacts or other languages to a complete command visibly confirmed by the user. An unsupported token alias never resolves by fuzzy match. A failed eligibility check may instead open the empty Send form. Invalid or unavailable RPC data can return 502.

### Transaction verification

- A review expires 45 seconds after issue or at the earlier swap deadline. Revalidate the actual chain height and deadline. Check `from` or `sender` and network, reconstruct the user's explicit intent independently, simulate the exact bytes with current RPC state, display all asset deltas, recipient, fees, spending approvals and risk. Discard expired or replaced cards. Require a separate local confirmation for each step. No server endpoint signs or broadcasts.
- **Solana** [send example](examples/solana-send.json). Accept SOL, canonical USDC and explicit SPL or compatible Token-2022 mints. `amount`, `fee`, `rent` are integer strings in base units, lamports and lamports respectively. `message` contains a Base64 legacy unsigned message. Check the sole signer, fee payer, canonical system or token program and last valid block height. Require one transfer instruction. The only allowed prefix when `createDestination=true` is idempotent creation of the recipient's program-specific ATA, paid by the sender. Recompute both ATAs. Verify the mint and decimals of TransferChecked. Supported extensions are mint metadata and immutable owner on token accounts. Transfer fees, hooks, frozen balances, multisig, secondary source accounts and other unsupported extensions are rejected. The recipient must be a nonzero on-curve wallet. An unfunded new native account must receive enough to meet rent requirements.
- **Avalanche** [send example](examples/avalanche-send.json). Require chain 43114. Native AVAX uses the recipient as `to`, exact hex value and empty `0x` calldata to a code-free address. USDC, WAVAX or an explicit ERC-20 contract use the contract as `to`, zero native value and exactly `transfer(address,uint256)` selector `0xa9059cbb`. Check the encoded recipient and integer amount, token code, decimals, balances, gas and current nonce. The API checks mixed-case checksums, rejects reserved and self addresses, pins simulation and requires the standard success result. Nonstandard ERC-20s can fail. A successful call cannot establish a token's authenticity or its economic behavior.
- **Avalanche DeFi** [swap](examples/avalanche-swap.json) and [Aave](examples/avalanche-aave.json) follow the [protocol-specific checks](../SPEC.md#avalanche-transaction-requests). Review `steps` in order. `approvalReset` and `approval` refer to fields in `plan`, and `plan` refers to its main transaction. Never batch-sign all steps. Wait for confirmation and re-read state before each subsequent step. Request a fresh plan when needed.

### Send form and conversation

Use one stable device UUID and a separate active session per wallet. Reload up to 24 text pairs on login. Only an explicit new chat resets history. A restored conversation has no executable cards.

For a Send builder, parse the original user message locally and bind the chain, account, token identifier, decimal amount and recipient. Use the same editable form for a short confirmation only if the previous live user turn in that exact Solana session was an unambiguous transfer. Clear this state on lock, conflicting revision, reset, account switch or network change. Do not obtain destinations or amounts from assistant text, history restored from the server or an example. If the selected asset disappears, require reselection. Every send requires local review.

## Data quality and privacy

- Keep raw token amounts as decimal strings and use integer arithmetic. Identify assets by network, program and full mint or contract. The native asset uses null. Symbols are display hints. Do not price flagged assets. Never generate HTML from labels. `coverage` describes the selected sources only. A complete wallet row set is bounded at 512 Solana entries and two Avalanche index pages of 100 tokens in addition to AVAX, USDC and WAVAX. A partial response preserves valid rows. Missing data stays null. [Unavailable example](examples/unavailable.json).
- [Avalanche Data API](https://build.avax.network/docs/api-reference/data-api/evm-balances/listErc20Balances) receives the public C-Chain address. The indexer can lag the pinned RPC block. Solana reads native, SPL and Token-2022 accounts. [Stake accounts](https://solana.com/developers/docs/references/staking/stake-accounts) match the withdrawal authority. Delegation can be activating or deactivating. The [direct readers](../SPEC.md#portfolio-sources) cover Coffer LP, Kamino across markets, Earn and Farms, Orca, Meteora and Raydium. `indexed` can contain direct LP, Earn and Farm rows even without a Vybe key. Detail arrays stop at 64 entries. Avalanche covers Aave V3 collateral, debt and health, plus a Uniswap V3 position NFT count. NFT ownership alone does not establish active liquidity. Aave `Usd8` fields use eight decimal places. Protocol summaries may overlap and are excluded from token totals.
- [DefiLlama prices](https://api-docs.defillama.com/) receives asset IDs only. Up to 135 spot identifiers, quotes at most one hour old, 60 seconds of forward clock skew and minimum confidence 0.5. The displayed `knownUsd` aggregates priced assets then rounds to cents. `totalUsd` is null for incomplete discovery or any unpriced nonzero holding. `unpriced` counts those holdings. Historical changes use up to 30 unique priced assets and a one-hour time tolerance. A missing change is unknown. Always display `priceAt` and `thenAt` when available.
- [DefiLlama yields](https://github.com/DefiLlama/yield-server) provides an independently cached public comparison sample, refreshed on demand every ten minutes. `asOf` is retrieval time. The upstream pool UUID identifies a dataset record. The selection includes allowlisted lending markets and DEX pools with verified asset IDs, at least $250,000 TVL, annualized APY above 0 and at most 100%, excluding flagged outliers and frozen markets. `held` checks positive holdings of all specified assets. Wrapped assets are distinct. A match does not establish spendability or suitability. Yields are variable, may include incentives, and do not account for price divergence, liquidation risk, gas or individual entry conditions. An unavailable source returns an empty list and a null observation time.
- The welcome deadline is 25 seconds. It allows five wallet refresh requests, up to 20 additional read-only calls for Solana protocol positions with at most three in flight, and up to seven optional reads for the dashboard. Private wallet data never enters the shared yield cache. No model is called, and reading the welcome does not hold a database transaction while waiting for providers.

### SOL/USDC pool mint metadata

The Coffer 50/50 pool builder fixes the mint URI to `https://waillet-be.coffer.so/v1/metadata/coffer-sol-usdc.json`. This public GET returns static name, symbol and description fields. It accepts no address or uploaded content. The wallet does not fetch metadata or token images.
