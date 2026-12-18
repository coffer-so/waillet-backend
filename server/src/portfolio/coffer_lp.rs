//! Coffer LP (BPT) balances held by a wallet.
//!
//! An LP mint is accepted only when, on chain, it is the PDA
//! `["bpt_mint", pool]` of a Coffer pool program and its mint authority is
//! that same `pool`. Only the program can create an account at that address,
//! so a look-alike mint cannot pass. Pool names and token symbols from the MCP
//! are never returned.
//!
//! Sources (@coffer_so/sdk 2.2.3, https://www.npmjs.com/package/@coffer_so/sdk):
//! - LP mint PDA: `src/utils/pda.ts` `deriveLpMint`, seed `LP_MINT_SEED = "bpt_mint"`
//!   in `src/config/index.ts`.
//! - Program ids: `src/config/networks.ts` `MAINNET_V61_PROGRAMS` (production
//!   factory, upgraded in place from v5) and `MAINNET_V6_STANDALONE_PROGRAMS`.
//! - LP valuation `floor(nav_i * lp / supply)` on the mint supply:
//!   `src/math/lpPrice.ts` `lpPositionValue`.
//! - MCP shapes (https://mcp.coffer.so/mcp, `tools/list`): `coffer_get_wallet_positions`
//!   returns `{wallet, positions:[{pool, sharePct, valueUsd, ...}]}`;
//!   `coffer_get_pool` returns `{address, bpt:{mint, priceUsd}, ...}`.
//!
//! USD comes from the MCP. A wallet-positions value is used only when its
//! `sharePct` matches the on-chain share `amount / supply`. Otherwise one pool
//! is priced with `coffer_get_pool` (its `bpt.mint` must equal the verified LP
//! mint). Anything still unpriced stays `null` and sets `partial`.
use crate::{
    chain::{Asset, SPL, TOKEN_2022},
    Failure, Result, Services,
};
use serde_json::{json, Value};
use solana_pubkey::{pubkey, Pubkey};
use std::collections::BTreeMap;

const SEED: &[u8] = b"bpt_mint";
const PROGRAMS: [Pubkey; 2] = [
    pubkey!("8iQtGj9mcUfFUGaiCpPy89swC3s8YTC8FhVZWfgeZhwu"),
    pubkey!("6DhW1Ek5WLJSnFSpBBGYeVRbRiWtCXHbqyGJ6LcVZgH9"),
];
/// `getMultipleAccounts` accepts at most 100 keys.
const LIMIT: usize = 100;

#[derive(Debug, PartialEq)]
struct Held {
    mint: Pubkey,
    program: Pubkey,
    raw: u64,
    decimals: u8,
}

#[derive(Debug, PartialEq)]
struct Lp {
    pool: Pubkey,
    mint: Pubkey,
    raw: u64,
    decimals: u8,
    supply: u64,
}

fn lp_mint(pool: &Pubkey, program: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[SEED, pool.as_ref()], program).0
}

/// Positive SPL / Token-2022 balances, one per mint (first one wins).
fn held(assets: &[Asset]) -> Vec<Held> {
    let mut out: Vec<Held> = vec![];
    for a in assets {
        let program = match a.program {
            "spl" => SPL,
            "token2022" => TOKEN_2022,
            _ => continue,
        };
        let (Some(mint), Ok(raw)) = (
            a.mint.as_deref().and_then(|m| m.parse::<Pubkey>().ok()),
            a.amount.parse::<u64>(),
        ) else {
            continue;
        };
        if raw > 0 && !out.iter().any(|h| h.mint == mint) {
            out.push(Held {
                mint,
                program,
                raw,
                decimals: a.decimals,
            });
        }
    }
    out
}

/// Distinguish ordinary tokens (including immutable mints) from an RPC gap.
/// A mint on the curve cannot be any Coffer PDA.
fn verify(h: &Held, account: &Value) -> Result<Option<Lp>> {
    if h.mint.is_on_curve() {
        return Ok(None);
    }
    if account["owner"] != h.program.to_string() || account["executable"] != false {
        return Err(Failure::Provider);
    }
    let parsed = &account["data"]["parsed"];
    let info = &parsed["info"];
    if parsed["type"] != "mint" || info["isInitialized"] != true {
        return Err(Failure::Provider);
    }
    if info.get("mintAuthority") == Some(&Value::Null) {
        return Ok(None);
    }
    let pool: Pubkey = info["mintAuthority"]
        .as_str()
        .and_then(|v| v.parse().ok())
        .ok_or(Failure::Provider)?;
    if !PROGRAMS.iter().any(|p| lp_mint(&pool, p) == h.mint) {
        return Ok(None);
    }
    if info["decimals"].as_u64() != Some(u64::from(h.decimals)) {
        return Err(Failure::Provider);
    }
    let supply: u64 = info["supply"]
        .as_str()
        .and_then(|v| v.parse().ok())
        .ok_or(Failure::Provider)?;
    if supply < h.raw {
        return Err(Failure::Provider);
    }
    Ok(Some(Lp {
        pool,
        mint: h.mint,
        raw: h.raw,
        decimals: h.decimals,
        supply,
    }))
}

fn mainnet(v: &Value) -> bool {
    v.get("network").is_none_or(|network| network == "mainnet")
}

fn wallet_matches(w: &Value, owner: &Pubkey) -> bool {
    mainnet(w)
        && w["wallet"] == owner.to_string()
        && w["positions"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|r| r.is_object() && mainnet(r)))
}

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}

fn cents(n: f64) -> f64 {
    (n * 100.0).round() / 100.0
}

/// Wallet-positions USD per pool, kept only when the reported share matches
/// the on-chain share (rounding to 4 dp plus 0.5 % drift between snapshots).
fn wallet_usd(wallet: Option<&Value>, owner: &Pubkey, lp: &Lp) -> Option<f64> {
    let w = wallet?;
    if !wallet_matches(w, owner) {
        return None;
    }
    let p = w["positions"]
        .as_array()?
        .iter()
        .find(|p| p["pool"] == lp.pool.to_string())?;
    let (value, reported) = (finite(&p["valueUsd"])?, finite(&p["sharePct"])?);
    if lp.supply == 0 {
        return None;
    }
    let share = lp.raw as f64 * 100.0 / lp.supply as f64;
    ((share - reported).abs() <= f64::max(1e-4, reported * 0.005)).then(|| cents(value))
}

/// Reconcile the MCP against verified positions, not just candidate mints.
fn unseen(wallet: Option<&Value>, lps: &[Lp]) -> bool {
    let Some(w) = wallet else {
        return false;
    };
    w["positions"].as_array().is_some_and(|rows| {
        rows.iter().any(|p| {
            if finite(&p["valueUsd"]) == Some(0.0) && finite(&p["sharePct"]) == Some(0.0) {
                return false;
            }
            let Some(pool) = p["pool"].as_str().and_then(|s| s.parse::<Pubkey>().ok()) else {
                return true;
            };
            !lps.iter().any(|lp| lp.pool == pool)
        })
    })
}

fn ui(lp: &Lp) -> String {
    crate::avalanche::decimal(lp.raw.into(), lp.decimals.into())
}

/// `wallet`: raw `coffer_get_wallet_positions` reply. `assets`: owned SPL and
/// Token-2022 balances. At most one `getMultipleAccounts` and one
/// `coffer_get_pool` call.
pub(crate) async fn load(
    s: &Services,
    owner: &Pubkey,
    assets: &[Asset],
    wallet: Option<&Value>,
) -> Result<Value> {
    let mut held = held(assets);
    let wallet = wallet.filter(|w| wallet_matches(w, owner));
    let mut partial = false;
    if held.len() > LIMIT {
        // Mints that are LP of a pool the MCP reports go first.
        let pools: Vec<Pubkey> = wallet
            .and_then(|w| w["positions"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|p| p["pool"].as_str()?.parse().ok())
            .collect();
        let known: Vec<Pubkey> = pools
            .iter()
            .flat_map(|pool| PROGRAMS.iter().map(move |p| lp_mint(pool, p)))
            .collect();
        held.sort_by_key(|h| !known.contains(&h.mint));
        held.truncate(LIMIT);
        partial = true;
    }
    if held.is_empty() {
        partial = unseen(wallet, &[]);
        return Ok(json!({"count":0,"usd":(!partial).then_some(0.0),"rows":[],"partial":partial}));
    }
    let keys: Vec<String> = held.iter().map(|h| h.mint.to_string()).collect();
    let reply = s
        .rpc(
            "getMultipleAccounts",
            json!([keys, {"encoding":"jsonParsed","commitment":"confirmed"}]),
        )
        .await?;
    let accounts = reply["value"]
        .as_array()
        .filter(|v| v.len() == held.len())
        .ok_or(Failure::Provider)?;
    let mut lps = Vec::new();
    for (h, account) in held.iter().zip(accounts) {
        match verify(h, account) {
            Ok(Some(lp)) => lps.push(lp),
            Ok(None) => {}
            Err(_) => partial = true,
        }
    }
    partial |= unseen(wallet, &lps);

    let mut usd: BTreeMap<Pubkey, Option<f64>> = lps
        .iter()
        .map(|lp| (lp.mint, wallet_usd(wallet, owner, lp)))
        .collect();
    if let Some(lp) = lps.iter().find(|lp| usd[&lp.mint].is_none()) {
        let price = s
            .tool("coffer_get_pool", json!({"pool":lp.pool.to_string()}))
            .await
            .ok()
            .filter(|v| {
                mainnet(v)
                    && mainnet(&v["bpt"])
                    && v["address"] == lp.pool.to_string()
                    && v["bpt"]["mint"] == lp.mint.to_string()
            })
            .and_then(|v| finite(&v["bpt"]["priceUsd"]));
        if let (Some(price), Ok(amount)) = (price, ui(lp).parse::<f64>()) {
            usd.insert(lp.mint, Some(cents(amount * price)));
        }
    }

    let rows: Vec<Value> = lps
        .iter()
        .map(|lp| {
            json!({"pool":lp.pool.to_string(),"lpMint":lp.mint.to_string(),"amount":ui(lp),"usd":usd[&lp.mint]})
        })
        .collect();
    let total = usd
        .values()
        .try_fold(0.0, |sum, v| v.map(|v| sum + v))
        .map(cents);
    partial |= total.is_none();
    Ok(json!({"count":rows.len(),"usd":total.filter(|_|!partial),"rows":rows,"partial":partial}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};
    use std::sync::{Arc, Mutex};

    // Live mainnet pair (USBigTech): mint is the PDA of the pool under 8iQt…
    const POOL: Pubkey = pubkey!("51wBgQnydFCcy5yhkCSD4DJgKu3VogE141FbgvJPLkGZ");
    const MINT: Pubkey = pubkey!("YjhEmNmDGjSLegEg9og2UHS1mKKTzWNSknD1yErq15N");

    fn asset(mint: &Pubkey, raw: u64, decimals: u8, program: &'static str) -> Asset {
        Asset {
            symbol: "x".into(),
            mint: Some(mint.to_string()),
            amount: raw.to_string(),
            decimals,
            program,
        }
    }

    fn mint_account(program: &Pubkey, authority: &Pubkey, supply: u64, decimals: u8) -> Value {
        json!({"owner":program.to_string(),"executable":false,"data":{"program":"spl-token-2022","parsed":{
            "type":"mint","info":{"decimals":decimals,"isInitialized":true,
            "mintAuthority":authority.to_string(),"supply":supply.to_string()}}}})
    }

    #[test]
    fn pda_matches_live_lp_mint() {
        assert_eq!(lp_mint(&POOL, &PROGRAMS[0]), MINT);
    }

    #[test]
    fn verify_rejects_look_alikes() {
        let h = Held {
            mint: MINT,
            program: TOKEN_2022,
            raw: 5,
            decimals: 9,
        };
        let ok = mint_account(&TOKEN_2022, &POOL, 10, 9);
        assert_eq!(
            verify(&h, &ok).unwrap(),
            Some(Lp {
                pool: POOL,
                mint: MINT,
                raw: 5,
                decimals: 9,
                supply: 10
            })
        );
        // Wrong program owner, wrong authority, decimals mismatch, supply below balance, non-mint.
        assert!(verify(&h, &mint_account(&SPL, &POOL, 10, 9)).is_err());
        assert_eq!(
            verify(&h, &mint_account(&TOKEN_2022, &Pubkey::new_unique(), 10, 9)).unwrap(),
            None
        );
        assert!(verify(&h, &mint_account(&TOKEN_2022, &POOL, 10, 6)).is_err());
        assert!(verify(&h, &mint_account(&TOKEN_2022, &POOL, 4, 9)).is_err());
        assert!(verify(&h, &Value::Null).is_err());
        let mut immutable = ok.clone();
        immutable["data"]["parsed"]["info"]["mintAuthority"] = Value::Null;
        assert_eq!(verify(&h, &immutable).unwrap(), None);
        // A foreign mint whose authority is a real pool is not the PDA.
        let fake = Held {
            mint: Pubkey::new_unique(),
            ..h
        };
        assert_eq!(verify(&fake, &ok).unwrap(), None);
    }

    #[test]
    fn closed_mcp_position_requires_explicit_zero_share_and_value() {
        let mut wallet = json!({"positions":[{"pool":POOL.to_string(),"sharePct":0,"valueUsd":0}]});
        assert!(!unseen(Some(&wallet), &[]));
        wallet["positions"][0]["sharePct"] = Value::Null;
        assert!(unseen(Some(&wallet), &[]));
    }

    #[test]
    fn wallet_usd_requires_matching_owner_pool_and_share() {
        let owner = Pubkey::new_unique();
        let lp = Lp {
            pool: POOL,
            mint: MINT,
            raw: 250,
            decimals: 9,
            supply: 1000,
        };
        let w = |wallet: &Pubkey, share: f64| json!({"wallet":wallet.to_string(),"positions":[{"pool":POOL.to_string(),"poolName":"<b>x</b>","sharePct":share,"valueUsd":12.345}]});
        assert_eq!(wallet_usd(Some(&w(&owner, 25.0)), &owner, &lp), Some(12.35));
        assert_eq!(wallet_usd(Some(&w(&owner, 25.1)), &owner, &lp), Some(12.35));
        assert_eq!(wallet_usd(Some(&w(&owner, 26.0)), &owner, &lp), None);
        assert_eq!(
            wallet_usd(Some(&w(&Pubkey::new_unique(), 25.0)), &owner, &lp),
            None
        );
        assert_eq!(wallet_usd(None, &owner, &lp), None);
        let mut foreign = w(&owner, 25.0);
        foreign["network"] = json!("devnet");
        assert_eq!(wallet_usd(Some(&foreign), &owner, &lp), None);
        foreign["network"] = json!("mainnet");
        foreign["positions"][0]["network"] = json!("testnet");
        assert_eq!(wallet_usd(Some(&foreign), &owner, &lp), None);
    }

    #[test]
    fn held_filters_and_dedups() {
        let m = Pubkey::new_unique();
        let mut native = asset(&m, 1, 9, "spl");
        native.mint = None;
        let got = held(&[
            asset(&m, 0, 9, "spl"),
            asset(&m, 7, 9, "token2022"),
            asset(&m, 8, 9, "spl"),
            native,
        ]);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].raw, got[0].program), (7, TOKEN_2022));
    }

    #[tokio::test]
    async fn load_uses_one_rpc_and_one_pool_call() {
        let owner = Pubkey::new_unique();
        // Second verified LP under the standalone program, not in wallet positions.
        let pool2 = Pubkey::new_unique();
        let mint2 = lp_mint(&pool2, &PROGRAMS[1]);
        let other = Pubkey::new_unique();
        let mut accounts = std::collections::HashMap::new();
        accounts.insert(
            MINT.to_string(),
            mint_account(&TOKEN_2022, &POOL, 4_000_000_000, 9),
        );
        accounts.insert(
            mint2.to_string(),
            mint_account(&SPL, &pool2, 10_000_000_000, 6),
        );
        accounts.insert(other.to_string(), mint_account(&SPL, &POOL, 1_000, 6));
        let accounts = Arc::new(accounts);
        let calls = Arc::new(Mutex::new(vec![]));
        let (a, c, c2) = (accounts.clone(), calls.clone(), calls.clone());
        let price = Arc::new(Mutex::new(json!(2.0)));
        let p2 = price.clone();
        let network = Arc::new(Mutex::new("mainnet"));
        let n2 = network.clone();
        let router = Router::new()
            .route(
                "/rpc",
                post(move |Json(v): Json<Value>| {
                    let (a, c) = (a.clone(), c.clone());
                    async move {
                        c.lock().unwrap().push(v["method"].as_str().unwrap().to_owned());
                        assert_eq!(v["params"][1]["encoding"], "jsonParsed");
                        let value: Vec<Value> = v["params"][0]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|k| a.get(k.as_str().unwrap()).cloned().unwrap_or(Value::Null))
                            .collect();
                        Json(json!({"jsonrpc":"2.0","id":1,"result":{"context":{"slot":1},"value":value}}))
                    }
                }),
            )
            .route(
                "/mcp",
                post(move |Json(v): Json<Value>| {
                    let (c, p,n) = (c2.clone(), p2.clone(),n2.clone());
                    async move {
                        let args = &v["params"]["arguments"];
                        c.lock().unwrap().push(format!("{}:{}", v["params"]["name"].as_str().unwrap(), args["pool"].as_str().unwrap()));
                        let body = json!({"network":*n.lock().unwrap(),"address":args["pool"],"name":"<script>","bpt":{"mint":lp_mint(&args["pool"].as_str().unwrap().parse().unwrap(), &PROGRAMS[1]).to_string(),"priceUsd":*p.lock().unwrap()}});
                        Json(json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":body.to_string()}]}}))
                    }
                }),
            );
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", tcp.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(tcp, router).await.unwrap() });
        let mut s = Services::production(
            crate::model::Profile::load(include_str!("../../agent.toml")).unwrap(),
        );
        s.rpc_url = format!("{base}/rpc");
        s.mcp_url = format!("{base}/mcp");

        let assets = [
            asset(&MINT, 1_000_000_000, 9, "token2022"),
            asset(&mint2, 2_500_000, 6, "spl"),
            asset(&other, 5, 6, "spl"),
        ];
        let wallet = json!({"wallet":owner.to_string(),"positions":[
            {"pool":POOL.to_string(),"poolName":"evil","sharePct":25.0,"valueUsd":980.0}
        ]});
        let out = load(&s, &owner, &assets, Some(&wallet)).await.unwrap();
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "getMultipleAccounts".to_string(),
                format!("coffer_get_pool:{pool2}")
            ]
        );
        assert_eq!(
            out,
            json!({"count":2,"usd":985.0,"partial":false,"rows":[
                {"pool":POOL.to_string(),"lpMint":MINT.to_string(),"amount":"1","usd":980.0},
                {"pool":pool2.to_string(),"lpMint":mint2.to_string(),"amount":"2.5","usd":5.0}
            ]})
        );

        // A missing second mint is not evidence that the first position is the whole portfolio.
        let missing_pool = Pubkey::new_unique();
        let missing = lp_mint(&missing_pool, &PROGRAMS[0]);
        let held_assets = [
            asset(&MINT, 1_000_000_000, 9, "token2022"),
            asset(&missing, 1, 6, "spl"),
        ];
        let incomplete = load(&s, &owner, &held_assets, Some(&wallet)).await.unwrap();
        assert_eq!(incomplete["partial"], true);
        assert!(incomplete["usd"].is_null());
        assert_eq!(incomplete["count"], 1);
        let mut mismatch = wallet.clone();
        mismatch["positions"][0]["pool"] = json!(missing_pool.to_string());
        let out = load(&s, &owner, &assets[1..], Some(&mismatch))
            .await
            .unwrap();
        assert_eq!(out["partial"], true);
        assert!(out["usd"].is_null());
        // A non-mainnet pool quote must not fill a mainnet valuation.
        *network.lock().unwrap() = "devnet";
        let foreign = load(&s, &owner, &assets[1..], None).await.unwrap();
        assert!(foreign["rows"][0]["usd"].is_null());
        assert!(foreign["usd"].is_null());
        *network.lock().unwrap() = "mainnet";

        // Unpriced pool: usd null, total null, partial. No wallet reply.
        *price.lock().unwrap() = Value::Null;
        calls.lock().unwrap().clear();
        let out = load(&s, &owner, &assets[1..], None).await.unwrap();
        assert_eq!(calls.lock().unwrap().len(), 2);
        assert_eq!(out["count"], 1);
        assert_eq!(out["rows"][0]["usd"], Value::Null);
        assert_eq!(out["usd"], Value::Null);
        assert_eq!(out["partial"], true);

        // Wallet reports a valued pool the wallet's assets do not show: partial.
        calls.lock().unwrap().clear();
        let out = load(&s, &owner, &[], Some(&wallet)).await.unwrap();
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(out, json!({"count":0,"usd":null,"rows":[],"partial":true}));
        // Nothing held, nothing reported: no calls.
        let out = load(&s, &owner, &[], None).await.unwrap();
        assert_eq!(out, json!({"count":0,"usd":0.0,"rows":[],"partial":false}));
        assert!(calls.lock().unwrap().is_empty());
    }
}
