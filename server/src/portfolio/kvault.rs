//! Read-only Kamino Earn (KVault) port of @kamino-finance/klend-sdk 14.0.3.
//! See @codegen/kvault/accounts/VaultState (span 62544 + 8) and
//! classes/vault.ts (SHARES_SEED, computeVaultHoldings). Shares come only from
//! the caller's owner-checked wallet scan; vault and reserve state only from
//! program-owned, type-checked accounts. No provider or metadata text is used.
//!
//! Value is net AUM at the vault's last fee charge (`prevAumSf`), a lower bound
//! that excludes interest accrued since. Shares staked in a vault farm are not
//! in the wallet and are not seen. At most two RPC calls.
use crate::{
    chain::{Asset, SPL, TOKEN_2022},
    prices::decimal,
    Failure, Result, Services,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use num_bigint::BigUint;
use serde_json::{json, Value};
use solana_pubkey::{pubkey, Pubkey};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{SystemTime, UNIX_EPOCH},
};

const PROGRAM: Pubkey = pubkey!("KvauGMspG5k6rtzrqqn7WNn3oZdyKqLKwK2XWQ8FLjd");
const KLEND: Pubkey = pubkey!("KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD");
const VAULT: [u8; 8] = [228, 196, 82, 165, 98, 210, 235, 152];
const VAULT_B58: &str = "fGKsWeCxBaF";
const RESERVE: [u8; 8] = [43, 242, 204, 202, 26, 247, 59, 127];
const VAULT_SIZE: usize = 62552;
const RESERVE_SIZE: usize = 8624;
// Fixed header through vaultAllocationStrategy[0].reserve.
const SLICE: usize = 344;
const MAX_VAULTS: usize = 4096;
const MAX_ROWS: usize = 32;
const STALE_SECS: u64 = 86_400;
const ONE: u128 = 1 << 60;
const WSOL: &str = "So11111111111111111111111111111111111111112";

fn bytes<const N: usize>(d: &[u8], o: usize) -> [u8; N] {
    d[o..o + N].try_into().expect("fixed-size SDK layout")
}
fn address(d: &[u8], o: usize) -> Pubkey {
    Pubkey::new_from_array(bytes(d, o))
}
fn u64_at(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(bytes(d, o))
}
fn sf(d: &[u8], o: usize) -> u128 {
    u128::from_le_bytes(bytes(d, o))
}

fn decode(
    account: &Value,
    owner: Pubkey,
    len: usize,
    space: usize,
    disc: [u8; 8],
) -> Result<Vec<u8>> {
    let pair = account["data"].as_array().ok_or(Failure::Provider)?;
    if account["owner"] != owner.to_string()
        || account["executable"] != false
        || account.get("space").is_some_and(|n| n != space)
        || pair.len() != 2
        || pair[1] != "base64"
    {
        return Err(Failure::Provider);
    }
    let d = STANDARD
        .decode(pair[0].as_str().ok_or(Failure::Provider)?)
        .map_err(|_| Failure::Provider)?;
    if d.len() != len || !d.starts_with(&disc) {
        return Err(Failure::Provider);
    }
    Ok(d)
}

fn values(result: &Value, minimum: u64) -> Result<(u64, &[Value])> {
    let slot = result["context"]["slot"]
        .as_u64()
        .filter(|s| *s >= minimum)
        .ok_or(Failure::Provider)?;
    Ok((slot, result["value"].as_array().ok_or(Failure::Provider)?))
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Failure::Provider)
}

fn symbol(mint: &str) -> String {
    match mint {
        crate::agent::USDC => "USDC".into(),
        WSOL => "SOL".into(),
        _ => mint[..8].to_owned(),
    }
}

struct Row {
    vault: Pubkey,
    mint: Pubkey,
    decimals: u64,
    reserve: Pubkey,
    amount: String,
    stale: bool,
}

/// Binds wallet-held shares to a vault header. `shares` is raw units.
fn row(vault: Pubkey, d: &[u8], shares: u64, asset_decimals: u8, now: u64) -> Result<Row> {
    let mint = address(d, 80);
    let decimals = u64_at(d, 112);
    let program = address(d, 152);
    let issued = u64_at(d, 232);
    let (pda, _) = Pubkey::find_program_address(&[b"shares", vault.as_ref()], &PROGRAM);
    let (authority, _) = Pubkey::find_program_address(&[b"authority", vault.as_ref()], &PROGRAM);
    if address(d, 184) != pda
        || address(d, 40) != authority
        || u64_at(d, 216) != u64::from(asset_decimals)
        || mint == Pubkey::default()
        || ![SPL, TOKEN_2022].contains(&program)
        || decimals > 18
        || shares == 0
        || issued < shares
    {
        return Err(Failure::Provider);
    }
    let text = mint.to_string();
    if (text == crate::agent::USDC && (program != SPL || decimals != 6))
        || (text == WSOL && (program != SPL || decimals != 9))
    {
        return Err(Failure::Provider);
    }
    // prevAumSf is net of pending fees (see computeVaultHoldings).
    let lamports = BigUint::from(sf(d, 280)) * shares / (BigUint::from(issued) * ONE);
    let full = decimal(&lamports, decimals as usize);
    let amount = full.trim_end_matches('0').trim_end_matches('.').to_owned();
    let charged = u64_at(d, 272);
    let stale = charged == 0
        || charged > now.saturating_add(300)
        || now.saturating_sub(charged) > STALE_SECS;
    Ok(Row {
        vault,
        mint,
        decimals,
        reserve: address(d, 312),
        amount,
        stale,
    })
}

/// Optional USD from the first allocation's refreshed KLend reserve price.
fn usd(r: &Row, d: &[u8], now: u64) -> Option<f64> {
    let price = sf(d, 248);
    let at = u64_at(d, 264);
    (u64_at(d, 8) == 1
        && address(d, 128) == r.mint
        && u64_at(d, 272) == r.decimals
        && price > 0
        && d[25] & 63 == 63
        && now.checked_sub(at).is_some_and(|age| age <= 900))
    .then(|| r.amount.parse::<f64>().ok())
    .flatten()
    .map(|a| a * (price as f64 / ONE as f64))
    .filter(|v| v.is_finite())
}

pub(crate) async fn load(s: &Services, owner: &Pubkey, assets: &[Asset]) -> Result<Value> {
    if *owner == Pubkey::default() {
        return Err(Failure::Invalid);
    }
    // Candidate share balances: classic SPL, nonzero, fungible.
    let mut held = BTreeMap::new();
    for a in assets {
        let Some(mint) = a.mint.as_deref().and_then(|m| m.parse::<Pubkey>().ok()) else {
            continue;
        };
        let Ok(amount) = a.amount.parse::<u64>() else {
            continue;
        };
        if a.program == "spl"
            && a.decimals > 0
            && amount > 0
            && held.insert(mint, (amount, a.decimals)).is_some()
        {
            return Err(Failure::Provider);
        }
    }
    if held.is_empty() {
        return Ok(json!({"count":0,"rows":[],"partial":false}));
    }
    let result = s
        .rpc(
            "getProgramAccounts",
            json!([PROGRAM.to_string(), {"commitment":"confirmed","encoding":"base64","withContext":true,
                "dataSlice":{"offset":0,"length":SLICE},
                "filters":[{"dataSize":VAULT_SIZE},{"memcmp":{"offset":0,"bytes":VAULT_B58}}]}]),
        )
        .await?;
    let (slot, accounts) = values(&result, 1)?;
    if accounts.len() > MAX_VAULTS {
        return Err(Failure::Provider);
    }
    let now = now()?;
    let (mut seen, mut mints) = (BTreeSet::new(), BTreeSet::new());
    let mut rows = Vec::new();
    let mut partial = false;
    for item in accounts {
        let vault = item["pubkey"]
            .as_str()
            .and_then(|k| k.parse::<Pubkey>().ok())
            .filter(|k| *k != Pubkey::default())
            .ok_or(Failure::Provider)?;
        let d = decode(&item["account"], PROGRAM, SLICE, VAULT_SIZE, VAULT)?;
        let shares_mint = address(&d, 184);
        if !seen.insert(vault) || !mints.insert(shares_mint) {
            return Err(Failure::Provider);
        }
        if let Some(&(shares, dec)) = held.get(&shares_mint) {
            if rows.len() >= MAX_ROWS {
                partial = true;
                continue;
            }
            rows.push(row(vault, &d, shares, dec, now)?);
        }
    }
    partial |= rows.iter().any(|r| r.stale);
    let reserves: Vec<Pubkey> = rows
        .iter()
        .map(|r| r.reserve)
        .filter(|k| *k != Pubkey::default())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut prices = BTreeMap::new();
    if !reserves.is_empty() {
        let keys: Vec<_> = reserves.iter().map(ToString::to_string).collect();
        let fetched = s
            .rpc(
                "getMultipleAccounts",
                json!([keys, {"commitment":"confirmed","encoding":"base64","minContextSlot":slot}]),
            )
            .await
            .and_then(|r| {
                let (_, accounts) = values(&r, slot)?;
                if accounts.len() != reserves.len() {
                    return Err(Failure::Provider);
                }
                reserves
                    .iter()
                    .zip(accounts)
                    .map(|(k, a)| Ok((*k, decode(a, KLEND, RESERVE_SIZE, RESERVE_SIZE, RESERVE)?)))
                    .collect::<Result<BTreeMap<_, _>>>()
            });
        match fetched {
            Ok(map) => prices = map,
            Err(_) => partial = true,
        }
    }
    let out: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mint = r.mint.to_string();
            let usd = prices.get(&r.reserve).and_then(|d| usd(r, d, now));
            json!({"vault":r.vault.to_string(),"mint":mint,"amount":r.amount,
                "symbol":symbol(&mint),"usd":usd})
        })
        .collect();
    Ok(json!({"count":out.len(),"rows":out,"partial":partial}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;
    use axum::{routing::post, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    const USER: Pubkey = Pubkey::new_from_array([22; 32]);
    const V: Pubkey = Pubkey::new_from_array([7; 32]);
    const OTHER: Pubkey = Pubkey::new_from_array([8; 32]);
    const RES: Pubkey = Pubkey::new_from_array([9; 32]);

    fn usdc() -> Pubkey {
        crate::agent::USDC.parse().unwrap()
    }
    fn shares(v: Pubkey) -> Pubkey {
        Pubkey::find_program_address(&[b"shares", v.as_ref()], &PROGRAM).0
    }

    fn header(v: Pubkey, charged: u64) -> Vec<u8> {
        let mut d = vec![0; SLICE];
        d[..8].copy_from_slice(&VAULT);
        let auth = Pubkey::find_program_address(&[b"authority", v.as_ref()], &PROGRAM).0;
        d[40..72].copy_from_slice(auth.as_ref());
        d[80..112].copy_from_slice(usdc().as_ref());
        d[112..120].copy_from_slice(&6u64.to_le_bytes());
        d[152..184].copy_from_slice(SPL.as_ref());
        d[184..216].copy_from_slice(shares(v).as_ref());
        d[216..224].copy_from_slice(&6u64.to_le_bytes());
        d[232..240].copy_from_slice(&4_000_000u64.to_le_bytes());
        d[272..280].copy_from_slice(&charged.to_le_bytes());
        // 5 USDC net AUM for 4 shares → 1.25 per share.
        d[280..296].copy_from_slice(&(5_000_000 * ONE).to_le_bytes());
        d[312..344].copy_from_slice(RES.as_ref());
        d
    }

    fn reserve(at: u64) -> Vec<u8> {
        let mut d = vec![0; RESERVE_SIZE];
        d[..8].copy_from_slice(&RESERVE);
        d[8] = 1;
        d[25] = 63;
        d[128..160].copy_from_slice(usdc().as_ref());
        d[248..264].copy_from_slice(&ONE.to_le_bytes());
        d[264..272].copy_from_slice(&at.to_le_bytes());
        d[272] = 6;
        d
    }

    fn account(owner: Pubkey, d: &[u8], space: usize) -> Value {
        json!({"owner":owner.to_string(),"space":space,"executable":false,"data":[STANDARD.encode(d),"base64"]})
    }

    fn asset(mint: Pubkey, amount: &str) -> Asset {
        Asset {
            symbol: "x".into(),
            mint: Some(mint.to_string()),
            amount: amount.into(),
            decimals: 6,
            program: "spl",
        }
    }

    #[test]
    fn binds_shares_to_pda_and_values_prev_aum() {
        let t = 10_000;
        let r = row(V, &header(V, t), 2_000_000, 6, t + 5).unwrap();
        assert_eq!(r.amount, "2.5");
        assert!(!r.stale);
        assert_eq!(usd(&r, &reserve(t), t + 5), Some(2.5));
        assert_eq!(usd(&r, &reserve(t), t + 901), None);
        let mut bad = reserve(t);
        bad[25] = 0;
        assert_eq!(usd(&r, &bad, t + 5), None);
        assert!(
            row(V, &header(V, t), 2_000_000, 6, t + STALE_SECS + 1)
                .unwrap()
                .stale
        );
        assert!(row(V, &header(V, 0), 2_000_000, 6, t).unwrap().stale);
        // Foreign vault key, wrong decimals, oversize balance, zero shares.
        assert!(row(OTHER, &header(V, t), 1, 6, t).is_err());
        assert!(row(V, &header(V, t), 1, 9, t).is_err());
        assert!(row(V, &header(V, t), 4_000_001, 6, t).is_err());
        assert!(row(V, &header(V, t), 0, 6, t).is_err());
        for (a, b) in [(40, 72), (80, 112), (152, 184), (184, 216)] {
            let mut d = header(V, t);
            d[a..b].fill(0);
            assert!(row(V, &d, 1, 6, t).is_err());
        }
        let mut d = header(V, t);
        d[112] = 9;
        assert!(row(V, &d, 1, 6, t).is_err(), "non-canonical USDC decimals");
        assert!(decode(
            &account(SPL, &header(V, t), VAULT_SIZE),
            PROGRAM,
            SLICE,
            VAULT_SIZE,
            VAULT
        )
        .is_err());
        assert!(decode(
            &account(PROGRAM, &header(V, t)[..SLICE - 1], VAULT_SIZE),
            PROGRAM,
            SLICE,
            VAULT_SIZE,
            VAULT
        )
        .is_err());
        assert!(decode(
            &account(PROGRAM, &header(V, t), 1),
            PROGRAM,
            SLICE,
            VAULT_SIZE,
            VAULT
        )
        .is_err());
    }

    async fn fixture(case: &'static str, calls: Arc<AtomicUsize>) -> Services {
        let rpc = move |Json(req): Json<Value>| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                let p = &req["params"];
                let t = now().unwrap();
                let rows = if req["method"] == "getProgramAccounts" {
                    assert_eq!(p[0], PROGRAM.to_string());
                    assert_eq!(p[1]["dataSlice"], json!({"offset":0,"length":SLICE}));
                    assert_eq!(p[1]["filters"][0], json!({"dataSize":VAULT_SIZE}));
                    let item = |v: Pubkey| json!({"pubkey":v.to_string(),"account":account(PROGRAM,&header(v,t),VAULT_SIZE)});
                    match case {
                        "dupe" => json!([item(V), item(V)]),
                        "foreign" => {
                            json!([{"pubkey":V.to_string(),"account":account(SPL,&header(V,t),VAULT_SIZE)}])
                        }
                        _ => json!([item(V), item(OTHER)]),
                    }
                } else {
                    assert_eq!(req["method"], "getMultipleAccounts");
                    assert_eq!(p[0], json!([RES.to_string()]));
                    assert_eq!(p[1]["minContextSlot"], 99);
                    match case {
                        "badReserve" => json!([null]),
                        _ => json!([account(KLEND, &reserve(t), RESERVE_SIZE)]),
                    }
                };
                Json(json!({"jsonrpc":"2.0","id":1,"result":{"context":{"slot":99},"value":rows}}))
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = Services::production(
            Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        );
        s.rpc_url = format!("http://{}/rpc", listener.local_addr().unwrap());
        s.kamino_url = "http://127.0.0.1:9/unused".into();
        tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/rpc", post(rpc)))
                .await
                .unwrap()
        });
        s
    }

    #[tokio::test]
    async fn two_calls_owner_bound_rows_and_degraded_usd() {
        let calls = Arc::new(AtomicUsize::new(0));
        let s = fixture("", calls.clone()).await;
        let wallet = [asset(shares(V), "2000000"), asset(usdc(), "7")];
        let out = load(&s, &USER, &wallet).await.unwrap();
        assert_eq!(out["count"], 1);
        assert_eq!(out["partial"], false);
        assert_eq!(
            out["rows"][0],
            json!({"vault":V.to_string(),"mint":crate::agent::USDC,"amount":"2.5","symbol":"USDC","usd":2.5})
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // No candidate shares: no HTTP at all. No match: one call.
        let calls = Arc::new(AtomicUsize::new(0));
        let s = fixture("", calls.clone()).await;
        assert_eq!(load(&s, &USER, &[]).await.unwrap()["count"], 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            load(&s, &USER, &[asset(usdc(), "7")]).await.unwrap()["count"],
            0
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(load(&s, &Pubkey::default(), &wallet).await.is_err());

        let out = load(
            &fixture("badReserve", Default::default()).await,
            &USER,
            &wallet,
        )
        .await
        .unwrap();
        assert_eq!(out["partial"], true);
        assert!(out["rows"][0]["usd"].is_null());
        assert_eq!(out["rows"][0]["amount"], "2.5");
        for case in ["dupe", "foreign"] {
            assert!(
                load(&fixture(case, Default::default()).await, &USER, &wallet)
                    .await
                    .is_err()
            );
        }
    }
}
