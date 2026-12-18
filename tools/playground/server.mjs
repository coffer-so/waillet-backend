import { generateKeyPairSync, randomUUID, sign } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { pathToFileURL } from "node:url";
import safeSuggestions from "./chat.js";

const host = "127.0.0.1:4178";
const origin = "http://" + host;
const upstream = "https://waillet-be.coffer.so/v1/";
const files = new Map([
  ["/", ["index.html", "text/html"]],
  ["/ethers.js", ["node_modules/ethers/dist/ethers.umd.min.js", "text/javascript"]],
  ["/demo.js", ["demo.js", "text/javascript"]],
  ["/chat.js", ["chat.js", "text/javascript"]],
  ["/style.css", ["style.css", "text/css"]]
]);
const sessions = new Map();
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const nonceFormat = /^[0-9a-f]{12}4[0-9a-f]{3}[89ab][0-9a-f]{15}$/;

class Problem extends Error {
  constructor(status, retry = 0) {
    super();
    this.status = status;
    this.retry = retry;
  }
}

function addressOf(publicKey) {
  const bytes = Buffer.from(publicKey.export({format:"jwk"}).x, "base64url");
  const alphabet = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
  let address = "";
  for (let n = BigInt("0x" + bytes.toString("hex")); n > 0n; n /= 58n) {
    address = alphabet[Number(n % 58n)] + address;
  }
  for (const byte of bytes) {
    if (byte !== 0) break;
    address = "1" + address;
  }
  return address;
}

// Only the fixed, locally reconstructed login challenge is ever signed.
async function login(wallet, send) {
  const { address, device } = wallet;
  const { nonce } = await send("challenge", {address, device});
  if (typeof nonce !== "string" || !nonceFormat.test(nonce)) throw new Problem(502);
  const challenge = ["CWallet login v1", "Network: solana:mainnet", "Audience: cwallet-agent",
    "Address: " + address, "Device: " + device, "Nonce: " + nonce].join("\n");
  const signature = sign(null, Buffer.from(challenge), wallet.privateKey).toString("base64");
  const { token, session } = await send("login", {address, device, nonce, signature});
  if (typeof token !== "string" || !token || !uuid.test(session)) throw new Problem(502);
  wallet.token = token;
  wallet.session = session;
}

async function request(route, data, token) {
  const body = JSON.stringify(data);
  if (Buffer.byteLength(body) > 4096) throw new Problem(413);
  const headers = {"Content-Type":"application/json", Accept:"application/json"};
  if (token) headers.Authorization = "Bearer " + token;
  const response = await fetch(upstream + route, {
    method:"POST", headers, body, redirect:"error", cache:"no-store",
    signal: AbortSignal.timeout(50_000)
  });
  if (!response.ok) {
    await response.body?.cancel();
    throw new Problem(response.status, Number(response.headers.get("retry-after")));
  }
  return response.json();
}

function chatBody(data) {
  const {message, chain, evm_address} = data;
  if (typeof message !== "string" || !message.trim() || message.length > 1024) throw new Problem(400);
  if (chain === "solana" && evm_address === undefined) return {message, chain};
  if (chain === "avalanche" && typeof evm_address === "string" && /^0x[\da-fA-F]{40}$/.test(evm_address)) {
    return {message, chain, evm_address};
  }
  throw new Problem(400);
}

async function action(wallet, route, data, send) {
  if (route === "connect") {
    await login(wallet, send);
    return {address:wallet.address};
  }
  const body = route === "chat" ? {...chatBody(data), session:wallet.session} : {};
  let reply;
  try {
    reply = await send(route, body, wallet.token);
  } catch (error) {
    if (error.status !== 401) throw error;
    await login(wallet, send);
    if (route === "chat" && body.session !== wallet.session) throw new Problem(409);
    reply = await send(route, body, wallet.token);
  }
  if (route === "reset") {
    if (!uuid.test(reply.session) || reply.session === wallet.session) throw new Problem(502);
    wallet.session = reply.session;
    return {};
  }
  if (reply.session !== wallet.session || typeof reply.answer !== "string" || !reply.answer.trim()) {
    throw new Problem(502);
  }
  const result = {answer:reply.answer, plan:reply.plan ?? null, action:reply.action ?? null};
  const suggestions = safeSuggestions(reply.suggestions, body.chain);
  if (suggestions.length) result.suggestions = suggestions;
  return result;
}

async function parseBody(req) {
  let size = 0;
  const chunks = [];
  for await (const chunk of req) {
    size += chunk.length;
    if (size > 4096) throw new Problem(413);
    chunks.push(chunk);
  }
  try {
    const data = JSON.parse(Buffer.concat(chunks).toString());
    if (data && typeof data === "object" && !Array.isArray(data)) return data;
  } catch {}
  throw new Problem(400);
}

function prune() {
  for (const [id, wallet] of sessions) {
    if (!wallet.busy && Date.now() - wallet.used > 30 * 60_000) sessions.delete(id);
  }
}
setInterval(prune, 60_000).unref();

export function playground(send = request) {
  return createServer({requestTimeout:10_000, headersTimeout:5_000}, async (req, res) => {
    res.setHeader("Cache-Control", "no-store");
    res.setHeader("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'");
    res.setHeader("X-Content-Type-Options", "nosniff");
    res.setHeader("Cross-Origin-Resource-Policy", "same-origin");
    res.setHeader("Referrer-Policy", "no-referrer");
    const json = (status, data) => {
      res.writeHead(status, {"Content-Type":"application/json; charset=utf-8"});
      res.end(JSON.stringify(data));
    };
    try {
      if (req.headersDistinct.host?.length !== 1 || req.headers.host !== host) throw new Problem(403);
      if (req.method === "GET" && files.has(req.url)) {
        const [file, type] = files.get(req.url);
        res.setHeader("Content-Type", type + "; charset=utf-8");
        return res.end(readFileSync(new URL(file, import.meta.url)));
      }
      if (req.method !== "POST" || !["/connect", "/chat", "/reset"].includes(req.url)) throw new Problem(404);
      if (req.headers.origin !== origin || req.headers["x-playground"] !== "1" ||
          req.headers["content-type"] !== "application/json" ||
          (req.headers["sec-fetch-site"] && req.headers["sec-fetch-site"] !== "same-origin")) throw new Problem(403);
      const data = await parseBody(req);
      const route = req.url.slice(1);
      const id = route === "connect" ? randomUUID() : req.headers["x-local-session"];
      if (route === "connect") {
        prune();
        if (sessions.size >= 24) throw new Problem(429, 60);
        const { privateKey, publicKey } = generateKeyPairSync("ed25519");
        sessions.set(id, {privateKey, address:addressOf(publicKey), device:randomUUID()});
      }
      const wallet = sessions.get(id);
      if (!wallet) throw new Problem(401);
      if (wallet.busy) throw new Problem(409);
      wallet.busy = true;
      wallet.used = Date.now();
      try {
        const result = await action(wallet, route, data, send);
        if (route === "connect") result.id = id;
        json(200, result);
      } catch (error) {
        if (route === "connect") sessions.delete(id);
        throw error;
      } finally {
        wallet.busy = false;
      }
    } catch (error) {
      const status = error instanceof Problem ? error.status : error.name === "TimeoutError" ? 504 : 502;
      if (status === 429) res.setHeader("Retry-After", Number.isSafeInteger(error.retry) && error.retry > 0 ? error.retry : 60);
      json(status, {error:status});
    }
  });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  playground().listen(4178, "127.0.0.1");
}
