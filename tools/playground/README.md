# Waillet chat playground

Requires Node.js 22 or newer and npm. Install the pinned local signing dependency, then launch from the repository root.

```sh
(cd tools/playground && npm ci --ignore-scripts)
node tools/playground/server.mjs
```

Open [http://127.0.0.1:4178/](http://127.0.0.1:4178/). Use this exact address. Press Enter to send, Shift+Enter for a line break. Selecting Avalanche fills a disposable demo address generated in this page. Replace it with any public EVM address, or clear it to restore the demo address. Both chains share one signer limit. Allow two seconds per turn in demo mode or two turns per rolling minute by default. Respect the countdown on HTTP 429. **New chat** resets the active conversation for both chains and keeps the same address.

- Each page load creates a fresh, unfunded Ed25519 wallet and signs the fixed login challenge for `https://waillet-be.coffer.so`. Never fund this address or enter wallet secrets. The local server signs only the login challenge.
- The Solana private key and automatically renewed JWT stay in the local Node process. The page holds an opaque local session ID in memory. Idle sessions expire after 30 minutes. The playground does not log or persist requests.
- Select Avalanche and try `swap 0.5 AVAX to native USDC with 1% slippage`. Review the quote, minimum output, expiry, wallet balance and raw transaction. **Sign · Test only** requires a second confirmation and the original demo address. It checks the proposal against the message, signs and verifies locally, then displays the transaction hash. The demo needs no funds. Nothing is broadcast. The disposable EVM key stays in the page and disappears on reload.
- On Solana try `Swap 0.1 SOL to USDC`. The playground previews the comparison through the legacy API. In the extension, `Swap 0.1 SOL to USDC` and `Свапни половину SOL на USDC` request a [quotes block](../../SPEC.md#sol-and-usdc-quote-comparison) for local review and a fresh price check. `Quote 0.1 SOL to USDC` always requests a read-only comparison.
- Other addresses, Aave proposals and Solana transactions are view-only. A reply with only an action contains no transaction to sign. If the local signer fails to load, Avalanche remains available with a random public address for preview only.
- Messages reach production, may go to the configured model and consume real quotas. Closing the page does not reset server history. Use **New chat** before closing to clear the active chat. A rate limit may outlast the displayed retry interval.
- Stop a foreground instance with Ctrl+C. For the temporary macOS background instance, use `launchctl remove so.waillet.playground`. To restart in the background from the repository root, run

```sh
launchctl submit -l so.waillet.playground -o /dev/null -e /dev/null -- "$(command -v node)" "$PWD/tools/playground/server.mjs"
```

Run the offline checks with `node --test tools/playground/*.test.mjs`. Tests use loopback and simulated upstream responses.
