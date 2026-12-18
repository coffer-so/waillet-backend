"use strict";

// No provider, storage or RPC. This page can only sign a tightly constrained local
// test transaction. Only its hash is returned. The raw signature never leaves here.
(() => {
  const eth = window.ethers;
  if (!eth) return;
  const wallet = new eth.Wallet(eth.hexlify(eth.randomBytes(32)));
  const router = "0xbb00FF08d01D300023C629E8fFfFcb65A5a578cE";
  const wavax = "0xB31f66AA3C1e785363F0875A1B74E27b85FD66c7";
  const usdc = "0xB97EF9Ef8734C71904D8002F8b6Bc66Dd9c48a6E";
  const abi = new eth.Interface([
    "function multicall(uint256,bytes[]) payable returns (bytes[])",
    "function exactInputSingle((address,address,uint24,address,uint256,uint256,uint160)) payable returns (uint256)"
  ]);
  const used = new Set();

  function requireMatch(value) {
    if (!value) throw new Error("Unverified or expired transaction.");
  }

  // Match the entire original swap instruction before normalizing decimal commas.
  function russianSwap(command) {
    const fields = command.match(/^(?:обменяй|свапни|поменяй) ([0-9]+(?:[.,][0-9]{1,18})?) (w?avax) на (?:нативный )?usdc(?: с проскальзыванием ([0-9]+(?:[.,][0-9]{1,2})?)%)?(?: (?:в сети|на) avalanche)?$/);
    if (!fields || fields[1].length > 40 || fields[3]?.length > 40) return null;
    fields[1] = fields[1].replace(",", ".");
    if (fields[3]) fields[3] = fields[3].replace(",", ".");
    return fields;
  }

  function transaction(plan, message) {
    requireMatch(plan?.kind === "avalanche-swap" && plan.chainId === 43114);
    requireMatch(eth.getAddress(plan.from) === wallet.address && eth.getAddress(plan.to) === router);
    const command = message.trim().toLowerCase().replace(/\s+/g," ").replace(/[.!?]$/, "");
    // The Rust parser accepts the chain either before or after slippage, once.
    const normalized = command.replace(/( with [0-9]+(?:\.[0-9]{1,2})?% slippage) on avalanche$/, " on avalanche$1");
    const fields = russianSwap(command) ?? normalized.match(/^(?:please |can you )?(?:uniswap )?swap ([0-9]+(?:\.[0-9]+)?) (w?avax) (?:to|for|into|->) (?:native )?usdc(?: on avalanche)?(?: with ([0-9]+(?:\.[0-9]{1,2})?)% slippage)?$/);
    requireMatch(fields && plan.tokenIn === fields[2].toUpperCase() && plan.tokenOut === "USDC");
    const amount = eth.parseUnits(fields[1], 18);
    const bps = fields[3] === undefined ? 50 : Number(eth.parseUnits(fields[3], 2));
    requireMatch(bps >= 0 && bps <= 500 && bps === plan.slippageBps);
    requireMatch(amount > 0n && amount < (1n << 128n) && plan.amountIn === amount.toString());
    requireMatch(typeof plan.expectedOut === "string" && /^[1-9]\d{0,38}$/.test(plan.expectedOut));
    const minimum = BigInt(plan.expectedOut) * BigInt(10000 - bps) / 10000n;
    requireMatch(minimum > 0n && plan.minOut === minimum.toString());
    const now = Math.floor(Date.now()/1000);
    requireMatch(Number.isSafeInteger(plan.deadline) && plan.deadline > now && plan.deadline <= now + 150);
    const inner = abi.encodeFunctionData("exactInputSingle", [[wavax, usdc, 500, wallet.address, amount, minimum, 0]]);
    const data = abi.encodeFunctionData("multicall", [plan.deadline, [inner]]);
    const value = plan.tokenIn === "AVAX" ? amount : 0n;
    requireMatch(plan.data === data && plan.value === eth.toQuantity(value) && !used.has(data));
    requireMatch(typeof plan.gasPrice === "string" && /^0x[0-9a-f]{1,16}$/i.test(plan.gasPrice));
    const price = BigInt(plan.gasPrice);
    requireMatch(price > 0n && price <= 1_000_000_000_000n);
    // Disposable account, nonce zero. Fixed demo gas parameters are never sent to an RPC.
    return { type:0, chainId:43114, nonce:0, gasLimit:350000n, gasPrice:price, to:router, value, data };
  }

  window.demoWallet = Object.freeze({
    address:wallet.address,
    validate(plan, message) {
      try { transaction(plan, message); return true; } catch { return false; }
    },
    async sign(plan, message) {
      const tx = transaction(plan, message);
      used.add(tx.data);
      const signed = eth.Transaction.from(await wallet.signTransaction(tx));
      requireMatch(signed.from === wallet.address && signed.unsignedHash === eth.Transaction.from(tx).unsignedHash);
      return signed.hash;
    }
  });
})();
