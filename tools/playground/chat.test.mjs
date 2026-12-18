import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";

const source = name => readFileSync(new URL(name, import.meta.url), "utf8");
const html = source("index.html");
const sample = "swap 0.5 AVAX to native USDC with 1% slippage";
const from = "0x" + "1".repeat(40);
const to = "0x" + "2".repeat(40);
const hash = "0x" + "b".repeat(64);
const now = () => Math.floor(Date.now()/1000);
const proposal = () => ({
  kind:"avalanche-swap", chainId:43114, from, to, tokenIn:"AVAX", tokenOut:"USDC",
  amountIn:"500000000000000000", expectedOut:"3000000", minOut:"2970000", balance:"0",
  slippageBps:100, data:"0x1234", value:"0x6f05b59d3b20000", deadline:now()+120
});

const flush = () => new Promise(resolve => setImmediate(resolve));
function tag(name) {
  return {name, textContent:"", value:"", children:[], classList:{add(){},remove(){}},
    append(...items){this.children.push(...items);}, focus(){}};
}

async function page({signer = true, valid = true} = {}) {
  const elements = new Map([...html.matchAll(/id="(\w+)"/g)].map(([,id])=>["#"+id,tag(id)]));
  const get = key => elements.get(key);
  elements.set("form",tag("form"));
  get("#chain").value = "solana";
  get("#thread").querySelectorAll = () => get("#thread").children;
  const prompts = Array.from({length:3}, () => tag("button"));
  const document = {querySelector:get, querySelectorAll:()=>prompts, createElement:tag};
  const calls = [], signed = [], checked = [];
  let reply, tick;
  const window = {confirm:()=>false};
  if (signer) window.demoWallet = {
    address:from,
    validate(plan, text) { checked.push(text); return valid && text === sample; },
    async sign(plan, text) {signed.push({plan,text}); return hash;}
  };
  const fetch = async (path, opts) => {
    calls.push([path,JSON.parse(opts.body)]);
    if (path === "/connect") return Response.json({id:"test",address:"fixture"});
    if (path === "/reset") return Response.json({});
    assert.equal(path, "/chat");
    return Response.json(reply);
  };
  runInNewContext(source("chat.js"), {
    window,document,fetch,AbortSignal,crypto,
    setInterval(fn){tick=fn;return 1;},clearInterval(){tick=null;}
  });
  await flush();
  const chain = get("#chain");
  assert.equal(prompts[2].textContent,"Swap 0.1 SOL to USDC");
  chain.value = "avalanche";
  chain.onchange();
  assert.equal(prompts[2].textContent, "Demo · " + sample);
  const send = async (plan, message = sample, suggestions) => {
    reply = {answer:"Review.", action:suggestions ? null : "avalanche", plan, suggestions};
    get("#message").value = message;
    get("form").onsubmit({preventDefault(){}});
    await flush();
  };
  const articles = () => get("#thread").children;
  const walk = node => [node, ...node.children.flatMap(walk)];
  const all = () => walk(articles().at(-1));
  return {get, window, send, calls, signed, checked, tick:()=>tick?.(),
    choices:()=>all().filter(node=>node.className==="suggestion"),
    button:()=>all().find(node=>node.name==="button"),
    raw:()=>all().find(node=>node.name==="pre")?.textContent,
    text:()=>all().map(node=>node.textContent).join(" ")};
}

test("quote preserves transaction and decimal amounts, signs only after confirmation and makes no follow-up request", async () => {
  const ui = await page();
  const plan = proposal();
  await ui.send(plan);
  assert.deepEqual(JSON.parse(ui.raw()), plan);
  assert.match(ui.text(), /0.5 AVAX → 3 USDC/);
  assert.match(ui.text(), /2.97 USDC/);
  assert.match(ui.text(), /Insufficient balance/);
  assert.match(ui.text(), /Expires/);
  assert.ok(!ui.button().disabled);
  await ui.button().onclick();
  assert.equal(ui.signed.length, 0);
  ui.window.confirm = () => true;
  await ui.button().onclick();
  assert.deepEqual(ui.signed, [{plan,text:sample}]);
  assert.ok(ui.checked.every(text=>text===sample));
  assert.ok(ui.button().disabled);
  assert.match(ui.text(), /Signature verified locally/);
  assert.ok(ui.text().includes(hash));
  assert.deepEqual(ui.calls.map(item=>item[0]),["/connect","/chat"]);
});

test("view-only and expired states disable signing", async () => {
  for (const options of [{valid:false}, {signer:false}, {foreign:true}, {expired:true}]) {
    const ui = await page(options);
    if (options.foreign) ui.get("#evm").value = to;
    const plan = proposal();
    plan.from = ui.get("#evm").value;
    if (options.expired) plan.deadline = now()-1;
    await ui.send(plan);
    assert.ok(ui.button().disabled);
    assert.equal(ui.signed.length,0);
  }
  const ui = await page();
  await ui.send(proposal());
  ui.get("#evm").value = to;
  ui.get("#evm").oninput();
  assert.ok(ui.button().disabled);
});

test("no transaction for an action alone, no Sign on Aave and no stale signing after a chain switch", async () => {
  const ui = await page();
  await ui.send(null,"swap 0.5 ETH to USDC");
  assert.match(ui.text(), /ETH is unsupported/);
  assert.equal(ui.button(), undefined);
  assert.equal(ui.raw(), undefined);
  await ui.send({kind:"avalanche-aave", operation:"supply", amount:"1000000", asset:"USDC", to, data:"0x1234",value:"0x0"});
  assert.match(ui.text(),/1 USDC/);
  assert.equal(ui.button(), undefined);
  assert.equal(JSON.parse(ui.raw()).operation, "supply");
  await ui.send(proposal());
  ui.get("#chain").value = "solana";
  ui.get("#chain").onchange();
  assert.ok(ui.button().disabled);
});

test("only explicit balance and demo suggestions prefill the editable composer", async () => {
  const ui = await page();
  const suggestions = [
    {command:"Swap 0.123456789012345678 AVAX to native USDC with 1% slippage",demo:false},
    {command:"Aave supply 0.2 USDC",demo:true}
  ];
  await ui.send(null,"Balance",suggestions);
  assert.equal(ui.choices().length,2);
  assert.match(ui.text(),/From your balance/);
  assert.match(ui.text(),/Demo/);
  const input = ui.get("#message");
  assert.equal(input.value,"");
  for (const [i, button] of ui.choices().entries()) {
    assert.equal(button.type,"button");
    button.onclick();
    assert.equal(input.value,suggestions[i].command);
    assert.equal(input.readOnly,false);
    input.value = "edited draft";
    input.oninput();
  }
  assert.deepEqual(ui.calls.map(call=>call[0]),["/connect","/chat"]);
  assert.deepEqual(ui.signed,[]);
  assert.deepEqual(ui.checked,[]);
});

test("old suggestions cannot prefill after a new turn, address, chain or chat reset", async () => {
  for (const change of ["turn","address","chain","reset"]) {
    const ui = await page();
    await ui.send(null,"Balance",[{command:"Aave supply 0.2 WAVAX",demo:false}]);
    const old = ui.choices()[0];
    old.onclick();
    if (change === "turn") await ui.send(null,"Positions");
    if (change === "address") {
      ui.get("#evm").value = to;
      ui.get("#evm").oninput();
    }
    if (change === "chain") {
      ui.get("#chain").value = "solana";
      ui.get("#chain").onchange();
    }
    if (change === "reset") await ui.get("#reset").onclick();
    assert.ok(old.disabled,change);
    old.onclick();
    assert.equal(ui.get("#message").value,"",change);
  }
});

test("late, malformed and cross-chain suggestions are ignored", async () => {
  const ui = await page();
  const option = {command:"Aave supply 0.2 USDC",demo:true};
  const pending = ui.send(null,"Balance",[option]);
  ui.get("#evm").oninput();
  await pending;
  assert.equal(ui.choices().length,0);
  ui.get("#chain").value = "solana";
  ui.get("#chain").onchange();
  for (const options of [null,undefined,{},[option,null,{command:"Swap 0.1 SOL to USDC",demo:"true"}]]) {
    await ui.send(null,"Balance",options);
    assert.equal(ui.choices().length,0);
  }
  for (const command of ["Swap 0.1 SOL to USDC","Quote 0.1 SOL to USDC"]) {
    await ui.send(null,"Balance",[{command,demo:false}]);
    const calls = ui.calls.length;
    ui.choices()[0].onclick();
    assert.equal(ui.get("#message").value,command);
    assert.equal(ui.calls.length,calls);
  }
});

test("both disposable wallets warn against funding independently of model text", async () => {
  const ui = await page();
  await ui.send(null, "What should I do?", []);
  assert.match(ui.text(), /Never send funds/);
  const chain = ui.get("#chain");
  chain.value = "solana";
  chain.onchange();
  assert.equal(ui.get("#addressHint").hidden, false);
  assert.match(ui.get("#addressHint").textContent, /Never fund/);
  await ui.send(null, "What should I do?", []);
  assert.match(ui.text(), /Never send funds/);
  chain.value = "avalanche";
  chain.onchange();
  ui.get("#evm").value = to;
  ui.get("#evm").oninput();
  await ui.send(null, "Read this address", []);
  assert.doesNotMatch(ui.text(), /Never send funds/);
});
