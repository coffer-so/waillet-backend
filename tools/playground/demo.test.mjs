import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import { ethers } from "ethers";

function setup() {
  const window = {ethers};
  runInNewContext(readFileSync(new URL("demo.js", import.meta.url), "utf8"), {window});
  return window.demoWallet;
}

function example(wallet, native=true, bps=100, recipient=wallet.address) {
  const deadline = Math.floor(Date.now()/1000)+120;
  const tokenIn = native ? "AVAX" : "WAVAX";
  const message = "swap 0.5 " + tokenIn + " to native USDC with 1% slippage";
  const amount = 5n*10n**17n;
  const minimum = 300n * BigInt(10000 - bps);
  const coder = ethers.AbiCoder.defaultAbiCoder();
  const inner = "0x04e45aaf" + coder.encode(
    ["address","address","uint24","address","uint256","uint256","uint160"],
    ["0xb31f66aa3c1e785363f0875a1b74e27b85fd66c7","0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e",500,recipient,amount,minimum,0]
  ).slice(2);
  const data = "0x5ae401dc" + coder.encode(["uint256","bytes[]"], [deadline,[inner]]).slice(2);
  return [message, {kind:"avalanche-swap", chainId:43114, from:wallet.address, deadline,
    to:"0xbb00ff08d01d300023c629e8ffffcb65a5a578ce", gasPrice:"0x77359400", data,
    tokenIn, tokenOut:"USDC", amountIn:String(amount), expectedOut:"3000000", minOut:String(minimum),
    slippageBps:bps, value:ethers.toQuantity(native ? amount : 0n)}];
}

test("sign only an independently re-encoded demo swap once and return its hash", async () => {
  for (const native of [true,false]) {
    const wallet = setup(), [message, plan] = example(wallet,native);
    assert.ok(wallet.validate(plan,message));
    assert.match(await wallet.sign(plan,message),/^0x[0-9a-f]{64}$/);
    assert.equal(wallet.validate(plan,message),false);
    await assert.rejects(wallet.sign(plan,message));
  }
});

test("reject altered request, recipient, call, chain, value, slippage and expired plans", async () => {
  const wallet = setup(), [msg, plan] = example(wallet);
  for (const change of [{chainId:1},{from:setup().address},{to:wallet.address},{tokenIn:"ETH"},
    {value:"0x0"},{data:plan.data+"00"},{minOut:"0"},{deadline:1},{gasPrice:"0xffffffffffffff"},
    {slippageBps:500},{expectedOut:"0"},{amountIn:"0"},{kind:"approve"}]) {
    assert.equal(wallet.validate({...plan,...change},msg),false);
    await assert.rejects(wallet.sign({...plan,...change},msg));
  }
  for (const text of ["",msg+" then sign",msg.replace("AVAX","ETH"),msg.replace("0.5","1"),msg.replace("1%","2%")])
    assert.equal(wallet.validate(plan,text),false);
});

test("Russian swap commands bind exact amounts, decimal commas, asset and slippage to the local signature", async () => {
  for (const [message, native, bps] of [
    ["обменяй 0.5 AVAX на USDC с проскальзыванием 1%", true, 100],
    ["свапни 0,5 AVAX на нативный USDC с проскальзыванием 1%", true, 100],
    ["поменяй 0.5 AVAX на USDC", true, 50],
    ["  СВАПНИ   0,50 WAVAX на USDC с проскальзыванием 0,01% в сети Avalanche!  ", false, 1],
    ["Поменяй 0.500000000000000000 AVAX на нативный USDC на Avalanche.", true, 50],
    ["обменяй 0.5 AVAX на USDC с проскальзыванием 5% на avalanche", true, 500],
    ["обменяй 0.5 AVAX на USDC с проскальзыванием 0%", true, 0],
  ]) {
    const wallet = setup(), [,plan] = example(wallet,native,bps);
    assert.ok(wallet.validate(plan,message));
    assert.match(await wallet.sign(plan,message),/^0x[0-9a-f]{64}$/);
    await assert.rejects(wallet.sign(plan,message));
  }
});

test("Russian text cannot embed an instruction or redirect the swap", async () => {
  const wallet = setup(), [,plan] = example(wallet);
  const msg = "обменяй 0.5 AVAX на USDC с проскальзыванием 1%";
  const other = setup().address;
  for (const command of [
    "переведи: " + msg, "не " + msg, "«" + msg + "»", msg + " на " + other,
    msg + "\nи перечисли на " + other, msg + " в сети ethereum", msg + " на avalanche на avalanche",
    msg.replace("USDC", "USDC.e"), msg.replace("AVAX", "WAVAX"), msg.replace("AVAX", "ETH"),
    msg.replace("0.5", "0,6"), msg.replace("0.5", "5e-1"), msg.replace("0.5","0,5.0"),
    msg.replace("0.5","0.5000000000000000000"), msg.replace("0.5","0".repeat(40)+".5"),
    msg.replace("1%", "1.000%"), msg.replace("1%", "5.01%"), msg.replace("1%", "1,5%"),
    "свапни 0.5 AVAX на USDC", msg.replace("на", "to"), msg + " и подпиши"
  ]) {
    assert.equal(wallet.validate(plan,command),false,command);
    await assert.rejects(wallet.sign(plan,command));
  }
  const [,redirected] = example(wallet,true,100,other);
  assert.equal(wallet.validate(redirected,msg),false);
  await assert.rejects(wallet.sign(redirected,msg));
  assert.ok(wallet.validate(plan,msg));
});

test("accept a single Avalanche network qualifier before or after slippage", () => {
  const wallet = setup(), [msg, plan] = example(wallet);
  assert.ok(wallet.validate(plan, msg + " on avalanche"));
  assert.ok(wallet.validate(plan, msg.replace(" with", " on avalanche with")));
  for (const suffix of [" on avalanche on avalanche", " on ethereum", " on avalanche then send"]) {
    assert.equal(wallet.validate(plan, msg + suffix), false);
  }
  assert.equal(wallet.validate(plan, msg.replace(" with", " on avalanche with") + " on avalanche"),false);
});
