"use strict";
(() => {
// Share the exact same command allowlist with the local Node proxy.
function safeSuggestions(items, network) {
  if (!Array.isArray(items) || !["solana", "avalanche"].includes(network)) return [];
  const avalanche = network === "avalanche";
  const accepted = [];
  for (const item of items.slice(0, 3)) {
    const {command, demo} = item ?? {};
    if (typeof command !== "string" || command.length > 96 || typeof demo !== "boolean") continue;
    const match = avalanche
      ? /^Swap ([\d.]+) (W?AVAX) to native USDC with 1% slippage$/.exec(command)
        ?? /^Aave supply ([\d.]+) (WAVAX|USDC)$/.exec(command)
      : /^(?:Swap|Quote) ([\d.]+) (SOL|USDC) to (SOL|USDC)$/.exec(command)
        ?? /^Kamino supply ([\d.]+) (SOL|USDC)$/.exec(command);
    if (!match || match[2] === match[3] || !/^(?:0|[1-9]\d{0,38})(?:\.\d{1,18})?$/.test(match[1])) continue;
    const decimals = match[2] === "USDC" ? 6 : match[2] === "SOL" ? 9 : 18;
    const [whole, fraction = ""] = match[1].split(".");
    if (fraction.length > decimals) continue;
    const raw = BigInt(whole + fraction.padEnd(decimals, "0"));
    if (raw === 0n || raw >= (avalanche ? 1n << 128n : 1n << 64n)) continue;
    if (!accepted.some(previous => previous.command === command)) accepted.push({command, demo});
  }
  return accepted;
}

if (typeof window === "undefined") {
  module.exports = safeSuggestions;
  return;
}

const $ = selector => document.querySelector(selector);
const form = $("form"), message = $("#message"), thread = $("#thread"), chain = $("#chain");
const evm = $("#evm"), notice = $("#notice"), statusLine = $("#status");
const prompts = document.querySelectorAll(".suggestions button");
const swapExample = "swap 0.5 AVAX to native USDC with 1% slippage";
const demo = window.demoWallet;
const demoAddress = demo?.address || "0x" + Array.from(crypto.getRandomValues(new Uint8Array(20)),
  byte => byte.toString(16).padStart(2, "0")).join("");
let id, busy = false, remaining = 0;
let retireQuote = null;
let suggestions = [];
let prefilled = null;

function controls() {
  const disabled = !id || busy || remaining > 0;
  $("#send").disabled = disabled || !message.value.trim();
  $("#reset").disabled = !id || busy;
  for (const prompt of prompts) prompt.disabled = disabled;
  chain.disabled = evm.disabled = message.readOnly = busy;
  $("#send").textContent = remaining ? remaining + "s" : busy && id ? "Wait…" : "Send ↑";
}

function rateLimit(seconds) {
  if (remaining) return;
  remaining = seconds;
  const timer = setInterval(() => {
    remaining--;
    if (!remaining) clearInterval(timer);
    controls();
  }, 1000);
}

async function post(route, data = {}) {
  const headers = {"Content-Type":"application/json", "X-Playground":"1"};
  if (id) headers["X-Local-Session"] = id;
  const response = await fetch(route, {
    method:"POST", headers, body:JSON.stringify(data), redirect:"error",
    credentials:"omit", cache:"no-store", signal:AbortSignal.timeout(60000)
  });
  if (response.status === 429) rateLimit(Number(response.headers.get("retry-after")) || 60);
  if (!response.ok) throw response.status;
  return response.json();
}

async function run(work) {
  if (busy) return;
  busy = true;
  notice.textContent = "";
  controls();
  try {
    await work();
  } catch (status) {
    const errors = {
      400:"Request rejected. Check your message and public address.",
      401:"Temporary session expired. Reload to reconnect.",
      409:"Conversation changed. Start a new chat.",
      413:"Message is too large. Shorten it and try again.",
      429:"Rate limit reached. Wait before retrying. Daily limits may last longer.",
      502:"The API or model could not return a valid response.",
      503:"Service unavailable. Try again later.",
      504:"Request timed out. Check before resending."
    };
    notice.textContent = errors[status] || "Connection failed. Reload to reconnect.";
    if (!id || status === 401) {
      id = undefined;
      statusLine.textContent = "Disconnected · Reload to retry";
      statusLine.classList.remove("live");
    }
  } finally {
    busy = false;
    controls();
    message.focus();
  }
}

function bubble(text, mine = false) {
  const article = document.createElement("article");
  if (mine) article.className = "mine";
  article.textContent = text;
  thread.append(article);
  thread.scrollTop = thread.scrollHeight;
  return article;
}

function element(tag, text, className = "") {
  const node = document.createElement(tag);
  node.textContent = text;
  node.className = className;
  return node;
}

function retireSuggestions() {
  for (const button of suggestions) button.disabled = true;
  suggestions = [];
  if (message.value === prefilled) message.value = "";
  prefilled = null;
  controls();
}

function showSuggestions(article, items, request, turn) {
  const current = () => turn === suggestions && id && chain.value === request.chain &&
    (request.chain !== "avalanche" || evm.value.trim() === request.evm_address);
  if (!current()) return;
  for (const {command, demo} of safeSuggestions(items, request.chain)) {
    const button = element("button", "", "suggestion");
    button.type = "button";
    button.append(element("span", demo ? "Demo" : "From your balance", demo ? "example" : "balance"),
      element("span", command));
    button.onclick = () => {
      if (!current() || busy || button.disabled) return;
      prefilled = message.value = command;
      message.focus();
      controls();
    };
    turn.push(button);
    article.append(button);
  }
}

function rawPlan(article, plan) {
  const details = document.createElement("details");
  details.append(element("summary", "Unsigned transaction JSON"), element("pre", JSON.stringify(plan, null, 2)));
  article.append(details);
}

function decimal(raw, decimals) {
  const digits = raw.padStart(decimals + 1, "0");
  const fraction = digits.slice(-decimals).replace(/0+$/, "");
  return digits.slice(0, -decimals) + (fraction ? "." + fraction : "");
}

const quantity = raw => typeof raw === "string" && /^(0|[1-9]\d{0,77})$/.test(raw);
const address = raw => typeof raw === "string" && /^0x[0-9a-fA-F]{40}$/.test(raw);
const isDemo = raw => address(raw) && raw.toLowerCase() === demoAddress.toLowerCase();

function swapCard(article, plan, request) {
  retireQuote?.("Superseded by a newer quote.");
  const {amountIn, expectedOut, minOut, balance, deadline, tokenIn, slippageBps} = plan;
  if (plan.chainId !== 43114 || !["AVAX", "WAVAX"].includes(tokenIn) || plan.tokenOut !== "USDC" ||
      ![amountIn, expectedOut, minOut, balance].every(quantity) || !address(plan.from) || !address(plan.to) ||
      !Number.isSafeInteger(deadline) || deadline < 0 || deadline > 8_640_000_000_000 ||
      !Number.isInteger(slippageBps) || slippageBps < 0 || slippageBps >= 10000 ||
      BigInt(amountIn) === 0n || BigInt(minOut) === 0n || BigInt(minOut) > BigInt(expectedOut)) {
    article.append(element("p", "Invalid Avalanche quote. Signing disabled.", "warning"));
    return;
  }
  const pay = decimal(amountIn, 18) + " " + tokenIn;
  const receive = decimal(expectedOut, 6) + " USDC";
  const minimum = decimal(minOut, 6) + " USDC";
  const expiry = new Date(deadline * 1000).toLocaleTimeString();
  const card = element("section", "", "quote");
  const heading = element("div", "", "heading");
  const countdown = element("span", "", "countdown");
  heading.append(element("strong", "Avalanche · Unsigned swap"), countdown);
  card.append(heading, element("div", pay + " → " + receive, "amount"));
  const lines = document.createElement("dl");
  for (const [label, value] of [
    ["Minimum output", minimum], ["Slippage", decimal(String(slippageBps), 2) + "%"],
    ["Balance", decimal(balance, 18) + " " + tokenIn], ["Expires", expiry],
    ["From", plan.from], ["Router", plan.to]
  ]) lines.append(element("dt", label), element("dd", value));
  card.append(lines);
  if (BigInt(balance) < BigInt(amountIn) || plan.preflight === "insufficient-balance") {
    card.append(element("p", "Insufficient balance for this swap. A local test signature spends nothing.", "warning"));
  } else if (plan.preflight === "insufficient-avax-for-gas") {
    card.append(element("p", "Insufficient AVAX to pay the network fee.", "warning"));
  } else if (plan.preflight === "gas-estimated" && /^0x[0-9a-f]{1,16}$/i.test(plan.gasEstimate)) {
    lines.append(element("dt", "Gas estimate"), element("dd", BigInt(plan.gasEstimate).toString() + " units"));
  } else {
    card.append(element("p", "Gas estimate unavailable. Execution is unverified.", "warning"));
  }
  if (isDemo(plan.from)) {
    card.append(element("p", "Disposable demo wallet. Never fund it.", "hint"));
  }
  rawPlan(card, plan);
  const sign = element("button", "Sign · Test only", "sign");
  sign.type = "button";
  const result = element("p", "", "hint");
  card.append(sign, result);
  article.append(card);
  let timer;
  let closed = false;
  function retire(reason) {
    clearInterval(timer);
    if (Date.now() < deadline * 1000) countdown.textContent = "";
    sign.disabled = true;
    closed = true;
    if (retireQuote === retire) retireQuote = null;
    result.textContent = reason;
  }
  function check() {
    if (closed) return false;
    if (Date.now() >= deadline * 1000) {
      countdown.textContent = "Expired";
      retire("Quote expired. Request a fresh quote.");
    } else if (chain.value !== "avalanche" || !isDemo(request.evm_address) ||
        !isDemo(evm.value.trim()) || !isDemo(plan.from)) {
      retire("View only. Signing requires this page’s demo address.");
    } else if (!demo) {
      retire("Demo signer unavailable. View only.");
    } else {
      try {
        if (demo.validate(plan, request.message) === true) return true;
      } catch {}
      retire("Local verification failed. Signing disabled.");
    }
    return false;
  }
  retireQuote = retire;
  function tick() {
    const seconds = Math.ceil((deadline * 1000 - Date.now()) / 1000);
    countdown.textContent = seconds > 0 ? seconds + "s left" : "Expired";
    if (seconds <= 0) check();
  }
  tick();
  sign.disabled = true;
  if (!check()) return;
  sign.disabled = false;
  timer = setInterval(tick, 1000);
  result.textContent = "Verified locally. Test only. No funds needed, no broadcast.";
  sign.onclick = async () => {
    if (busy || !check()) return;
    if (!window.confirm(["Sign this test swap locally?", pay + " → " + receive, "Minimum " + minimum,
        "Expires " + expiry, "No broadcast. No funds move."].join("\n")) || !check()) return;
    retire("Signing locally…");
    sign.textContent = "Test signature";
    try {
      const hash = await demo.sign(plan, request.message);
      if (typeof hash !== "string" || !/^0x[0-9a-fA-F]{64}$/.test(hash)) throw new Error();
      result.textContent = "Signature verified locally. No broadcast.\nTransaction hash " + hash;
      result.className = "verified";
    } catch {
      result.textContent = "Test signing failed. No broadcast.";
      result.className = "warning";
    }
  };
}

function showPlan(article, plan, request) {
  if (plan.kind === "avalanche-swap" && request.chain === "avalanche") {
    swapCard(article, Object.freeze(plan), request);
    return;
  }
  if (plan.kind === "avalanche-aave" && request.chain === "avalanche" && quantity(plan.amount) &&
      ["USDC", "WAVAX"].includes(plan.asset) && ["supply", "repay", "withdraw", "borrow"].includes(plan.operation)) {
    article.append(element("p", "Aave · Unsigned " + plan.operation, "heading"),
      element("div", decimal(plan.amount, plan.asset === "USDC" ? 6 : 18) + " " + plan.asset, "amount"),
      element("p", "View only. No transaction sent.", "hint"));
    if (typeof plan.risk === "string") article.append(element("p", plan.risk, "hint"));
    if (plan.approval) article.append(element("p", plan.approvalReset
      ? "Requires an allowance reset and approval before execution."
      : "Requires a token approval before execution.", "warning"));
  }
  rawPlan(article, plan);
}

evm.oninput = () => {
  retireSuggestions();
  retireQuote?.("Address changed. Request a fresh quote.");
  $("#addressHint").textContent = !evm.value.trim() || isDemo(evm.value.trim())
    ? "Disposable demo address. Never fund it. Enter another public address to inspect it."
    : "View only. Clear to use the demo address.";
};
chain.onchange = () => {
  retireQuote?.("Network changed. Request a fresh quote.");
  const avalanche = chain.value === "avalanche";
  evm.hidden = !avalanche;
  $("#addressHint").hidden = false;
  if (avalanche && !evm.value.trim()) evm.value = demoAddress;
  prompts[2].textContent = avalanche ? "Demo · " + swapExample : "Swap 0.1 SOL to USDC";
  evm.oninput();
  if (!avalanche) $("#addressHint").textContent = "Temporary Solana wallet. Never fund it. Keys are discarded.";
};
chain.onchange();
message.oninput = controls;
message.onkeydown = event => {
  if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    form.requestSubmit();
  }
};
for (const prompt of prompts) {
  prompt.onclick = () => {
    prefilled = message.value = prompt === prompts[2] && chain.value === "avalanche" ? swapExample : prompt.textContent;
    message.focus();
    controls();
  };
}

form.onsubmit = event => {
  event.preventDefault();
  if (!id || busy || remaining || !message.value.trim()) return;
  const data = {message:message.value.trim(), chain:chain.value};
  if (data.chain === "avalanche") {
    data.evm_address = evm.value.trim() || demoAddress;
    evm.value = data.evm_address;
    if (!/^0x[0-9a-fA-F]{40}$/.test(data.evm_address)) {
      notice.textContent = "Enter 0x and 40 hex digits or leave the address blank.";
      return;
    }
  }
  run(async () => {
    retireSuggestions();
    const turn = suggestions;
    $("#intro").hidden = true;
    const question = bubble(data.message, true);
    message.value = "";
    try {
      const {answer, plan, action, suggestions: choices} = await post("/chat", data);
      const article = bubble(answer);
      if (plan && typeof plan === "object" && !Array.isArray(plan)) {
        showPlan(article, plan, data);
      } else if (action) {
        const help = data.chain === "avalanche" && /\beth\b/i.test(data.message)
          ? "ETH is unsupported on this route. Try " + swapExample + "."
          : "No unsigned transaction was returned.";
        article.append(element("p", help, "hint"));
      }
      if (!plan && (data.chain === "solana" || isDemo(data.evm_address))) {
        article.append(element("p", "Test wallet only. Never send funds to this address, even for gas.", "warning"));
      }
      showSuggestions(article, choices, data, turn);
      thread.scrollTop = thread.scrollHeight;
    } catch (error) {
      question.remove();
      $("#intro").hidden = Boolean(thread.querySelector("article"));
      message.value = data.message;
      throw error;
    }
  });
};

$("#reset").onclick = () => run(async () => {
  retireSuggestions();
  retireQuote?.("Chat reset.");
  await post("/reset");
  thread.querySelectorAll("article").forEach(article => article.remove());
  $("#intro").hidden = false;
  message.value = "";
});

run(async () => {
  const wallet = await post("/connect");
  id = wallet.id;
  $("#address").textContent = wallet.address.slice(0, 6) + "…" + wallet.address.slice(-6);
  $("#address").title = wallet.address;
  statusLine.textContent = "Connected · Test wallet";
  statusLine.classList.add("live");
});

})();
