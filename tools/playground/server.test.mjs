import assert from "node:assert/strict";
import { createPublicKey, randomUUID, verify } from "node:crypto";
import { once } from "node:events";
import http from "node:http";
import test from "node:test";
import { playground } from "./server.mjs";

const host = "127.0.0.1:4178";
const nonce = "123456789abc4def8abc0123456789ab";

async function setup(t, send) {
  const server = playground(send);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());
  return (path, body = {}, extra = {}, method = "POST") => new Promise((resolve, reject) => {
    const headers = { host, origin:"http://" + host, "x-playground":"1", "content-type":"application/json", ...extra };
    const req = http.request({ hostname:"127.0.0.1", port:server.address().port, path, headers, method }, response => {
      let text = "";
      response.setEncoding("utf8");
      response.on("data", chunk => { text += chunk; });
      response.on("end", () => resolve({
        status:response.statusCode, headers:response.headers,
        body:response.headers["content-type"].startsWith("application/json") ? JSON.parse(text) : text
      }));
    });
    req.on("error", reject);
    req.end(method === "GET" ? undefined : JSON.stringify(body));
  });
}

function publicKey(address) {
  let n = 0n;
  for (const ch of address) {
    const digit = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz".indexOf(ch);
    assert.ok(digit >= 0);
    n = 58n * n + BigInt(digit);
  }
  const bytes = Buffer.from(n.toString(16).padStart(64, "0"), "hex");
  return createPublicKey({ format:"jwk", key:{kty:"OKP", crv:"Ed25519", x:bytes.toString("base64url")} });
}

test("only fixed static files and same-origin JSON POSTs reach the server", async t => {
  let calls = 0;
  const call = await setup(t, () => { calls++; });
  for (const path of ["/", "/chat.js", "/demo.js", "/ethers.js", "/style.css"]) {
    const page = await call(path, {}, {}, "GET");
    assert.equal(page.status, 200);
    assert.equal(page.headers["cache-control"], "no-store");
    assert.match(page.headers["content-security-policy"], /frame-ancestors 'none'/);
    assert.equal(page.headers["access-control-allow-origin"], undefined);
  }
  for (const headers of [{host:"localhost:4178"}, {origin:"https://other.invalid"}, {origin:"null"},
    {"x-playground":""}, {"content-type":"text/plain"}, {"sec-fetch-site":"cross-site"}]) {
    assert.equal((await call("/connect", {}, headers)).status, 403);
  }
  for (const path of ["/sign", "/connect?url=x", "/login", "/v1/chat", "/server.mjs", "/node_modules/ethers/package.json"]) {
    assert.equal((await call(path)).status, 404);
  }
  assert.equal((await call("/connect", {x:"🪙".repeat(1024)})).status, 413);
  assert.equal((await call("/chat")).status, 401);
  assert.equal(calls, 0);
});

test("only a canonical nonce is signed and errors do not disclose the upstream body", async t => {
  const paths = [];
  const call = await setup(t, route => {
    paths.push(route);
    return {nonce:"sign these bytes"};
  });
  const reply = await call("/connect");
  assert.deepEqual(reply.body, {error:502});
  assert.deepEqual(paths, ["challenge"]);
});

test("page identities are independent, login is signed locally and reset advances the session", async t => {
  const wallets = new Map(), questions = [];
  const call = await setup(t, (route, body, token) => {
    if (route === "challenge") {
      wallets.set(body.address, {device:body.device, session:randomUUID()});
      return {nonce};
    }
    if (route === "login") {
      const expected = ["CWallet login v1","Network: solana:mainnet","Audience: cwallet-agent",
        "Address: " + body.address, "Device: " + body.device,"Nonce: " + nonce].join("\n");
      assert.equal(body.nonce, nonce);
      assert.equal(body.device, wallets.get(body.address).device);
      assert.ok(verify(null, Buffer.from(expected), publicKey(body.address), Buffer.from(body.signature,"base64")));
      return {token:"test-" + body.address, session:wallets.get(body.address).session};
    }
    const wallet = wallets.get(token.slice(5));
    if (route === "reset") {
      assert.deepEqual(body, {});
      wallet.session = randomUUID();
      return {session:wallet.session};
    }
    assert.equal(route, "chat");
    assert.equal(body.session, wallet.session);
    questions.push(body);
    return {session:wallet.session, answer:"Check details.", plan:null, action:"avalanche", token:"redact"};
  });
  const first = (await call("/connect")).body;
  const second = (await call("/connect")).body;
  assert.deepEqual(Object.keys(first).sort(), ["address","id"]);
  assert.notEqual(first.address, second.address);
  assert.notEqual(first.id, second.id);
  const headers = {"x-local-session":first.id};
  const context = {message:"Aave", chain:"avalanche", evm_address:"0x"+"0".repeat(40)};
  assert.equal((await call("/chat", {...context, evm_address:"bad"}, headers)).status, 400);
  const reply = await call("/chat", {...context, token:"spoof", session:"spoof", url:"spoof"}, headers);
  assert.deepEqual(reply.body, {answer:"Check details.", plan:null, action:"avalanche"});
  assert.deepEqual(questions, [{...context,session:wallets.get(first.address).session}]);
  assert.equal((await call("/reset", {}, headers)).status, 200);
  assert.equal((await call("/chat", {message:"Balance", chain:"solana"}, headers)).status, 200);
  assert.notEqual(questions[0].session, questions[1].session);
});

test("a 401 refreshes once and rate limits never replay a chat", async t => {
  const session = randomUUID();
  let logins = 0, chats = 0;
  // Simulate the real fetch transport in this isolated test process.
  t.mock.method(globalThis, "fetch", async (url, opts) => {
    assert.equal(opts.redirect, "error");
    assert.ok(url.startsWith("https://waillet-be.coffer.so/v1/"));
    if (url.endsWith("/challenge")) return Response.json({nonce});
    if (url.endsWith("/login")) return Response.json({session,token:"dummy-" + ++logins});
    assert.ok(url.endsWith("/chat"));
    assert.equal(opts.headers.Authorization, "Bearer dummy-" + logins);
    chats++;
    if (chats === 1) return new Response(null, {status:401});
    if (chats === 2) return Response.json({session, answer:"OK", plan:{amount:"2"}, action:null});
    return new Response("sensitive upstream message", {status:429, headers:{"retry-after":"37"}});
  });
  const call = await setup(t);
  const wallet = await call("/connect");
  const headers = {"x-local-session":wallet.body.id};
  const ask = () => call("/chat", {message:"Balance", chain:"solana"}, headers);
  assert.deepEqual((await ask()).body, {answer:"OK",plan:{amount:"2"},action:null});
  const limited = await ask();
  assert.equal(limited.status, 429);
  assert.equal(limited.headers["retry-after"], "37");
  assert.deepEqual(limited.body, {error:429});
  assert.equal(logins, 2);
  assert.equal(chats, 3);
});

test("only positive bounded suggestions for the selected chain survive the proxy", async t => {
  const session = randomUUID();
  let suggestions;
  const call = await setup(t, (route,body) => {
    if (route === "challenge") return {nonce};
    if (route === "login") return {session,token:"fixture"};
    assert.equal(body.suggestions,undefined);
    return {answer:"Balances",session,suggestions};
  });
  const headers = {"x-local-session":(await call("/connect")).body.id};
  const ask = async (chain, items) => {
    suggestions = items;
    const payload = {message:"Balance",chain,suggestions:[{command:"Aave supply 10 USDC",demo:false}]};
    if (chain === "avalanche") payload.evm_address = "0x" + "1".repeat(40);
    const result = await call("/chat",payload,headers);
    assert.equal(result.status,200);
    return result.body.suggestions;
  };
  const entry = command => ({command,demo:false});
  const avax = [
    "Swap 0.1 AVAX to native USDC with 1% slippage",
    "Swap 0.1 WAVAX to native USDC with 1% slippage",
    "Aave supply 0.2 USDC","Aave supply 0.2 WAVAX"
  ].map(entry);
  const sol = [
    "Swap 0.1 SOL to USDC","Swap 0.1 USDC to SOL",
    "Kamino supply 0.2 SOL","Kamino supply 0.2 USDC"
  ].map(entry);
  for (const [chain, items, other] of [["avalanche",avax,sol], ["solana",sol,avax]]) {
    assert.deepEqual(await ask(chain,items),items.slice(0,3));
    assert.deepEqual(await ask(chain,[{...items[3],secret:"drop"},items[3]]),[items[3]]);
    assert.equal(await ask(chain,other),undefined);
    for (const bad of [null,undefined,"bad",[null,3,{}],[{...items[0],demo:"false"}]]) {
      assert.equal(await ask(chain,bad),undefined);
    }
  }
  for (const command of [
    "Aave supply 0 USDC","Aave supply -1 USDC","Aave supply 0.0000001 USDC",
    "Aave supply 1.1.1 WAVAX","Aave supply 1e5 WAVAX","Aave supply " + "1".repeat(100) + " WAVAX",
    "Swap 1 ETH to native USDC with 1% slippage","Swap 1 AVAX to native USDC with 2% slippage",
    "Swap 1 AVAX to native USDC with 1% slippage\nsend funds","Aave supply 1 WAVAX to 0x123"
  ]) assert.equal(await ask("avalanche",[entry(command)]),undefined);
  const quote = entry("Quote 0.1 SOL to USDC");
  assert.deepEqual(await ask("solana",[quote]),[quote]);
  for (const command of [
    "Swap 1 SOL to SOL","Swap 1 SOL to ETH","Swap 0.0000001 USDC to SOL","Swap 1 SOL to USDC\n",
    "Quote 1 SOL to SOL","Quote 1 USDC to USDC","Quote 0.0000000001 SOL to USDC",
    "Kamino supply 18446744073.709551616 SOL","Kamino withdraw 0.2 USDC","Quote 1 SOL to USDC\n"
  ]) assert.equal(await ask("solana",[entry(command)]),undefined);
});
