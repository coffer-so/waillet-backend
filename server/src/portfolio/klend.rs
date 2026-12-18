//! Read-only KLend port of @kamino-finance/klend-sdk 14.1.1.
//! See @codegen/klend/accounts/{Obligation,Reserve}, classes/market.ts
//! getAllUserObligations and classes/reserve.ts getTotalSupplySf. Use the
//! last on-chain reserve refresh, never a cached obligation USD balance.
use crate::{
    chain::{SPL, TOKEN_2022},
    prices::decimal,
    upstream::{parse, read},
    Failure, Result, Services,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use num_bigint::BigUint;
use serde_json::{json, Value};
use solana_pubkey::{pubkey, Pubkey};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const PROGRAM: Pubkey = pubkey!("KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD");
const OBLIGATION: [u8; 8] = [168, 206, 141, 106, 88, 76, 172, 167];
const RESERVE: [u8; 8] = [43, 242, 204, 202, 26, 247, 59, 127];
const MAX_OBLIGATIONS: usize = 64;
const MAX_LEGS: usize = 96;
const ONE: u128 = 1 << 60;
const WSOL: &str = "So11111111111111111111111111111111111111112";

fn key(s: &str) -> Result<Pubkey> {
    s.parse()
        .ok()
        .filter(|k| *k != Pubkey::default())
        .ok_or(Failure::Provider)
}

// Fixed offsets below only see full, type-checked account bodies.
fn decode(account: &Value, size: usize, discriminator: [u8; 8]) -> Result<Vec<u8>> {
    let pair = account["data"].as_array().ok_or(Failure::Provider)?;
    if account["owner"] != PROGRAM.to_string()
        || account["executable"] != false
        || account.get("space").is_some_and(|n| n != size)
        || pair.len() != 2
        || pair[1] != "base64"
    {
        return Err(Failure::Provider);
    }
    let bytes = STANDARD
        .decode(pair[0].as_str().ok_or(Failure::Provider)?)
        .map_err(|_| Failure::Provider)?;
    if bytes.len() != size || !bytes.starts_with(&discriminator) {
        return Err(Failure::Provider);
    }
    Ok(bytes)
}

fn bytes<const N: usize>(data: &[u8], offset: usize) -> [u8; N] {
    data[offset..offset + N]
        .try_into()
        .expect("fixed-size SDK layout")
}

fn address(data: &[u8], offset: usize) -> Pubkey {
    Pubkey::new_from_array(bytes(data, offset))
}

fn u64_at(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes(data, offset))
}

fn sf(data: &[u8], offset: usize) -> u128 {
    u128::from_le_bytes(bytes(data, offset))
}

enum Balance {
    Supply(u64),
    Borrow(u128, BigUint),
}

struct Leg {
    market: Pubkey,
    reserve: Pubkey,
    balance: Balance,
}

#[derive(Default)]
struct Book {
    count: usize,
    legs: Vec<Leg>,
}

impl Book {
    fn add(&mut self, account: &Value, owner: &Pubkey, scope: Option<Pubkey>) -> Result<()> {
        let data = decode(account, 3344, OBLIGATION)?;
        let market = address(&data, 32);
        if address(&data, 64) != *owner
            || market == Pubkey::default()
            || scope.is_some_and(|m| m != market)
        {
            return Err(Failure::Provider);
        }
        let before = self.legs.len();
        let mut seen = BTreeSet::new();
        // Eight ObligationCollateral entries, then five ObligationLiquidity entries.
        for start in (96..1184).step_by(136).chain((1208..2208).step_by(200)) {
            let reserve = address(&data, start);
            let supply = start < 1208;
            let balance = if supply {
                let amount = u64_at(&data, start + 32);
                if amount == 0 {
                    continue;
                }
                Balance::Supply(amount)
            } else {
                let amount = sf(&data, start + 88);
                if amount == 0 {
                    continue;
                }
                let index = BigUint::from_bytes_le(&data[start + 32..start + 64]);
                Balance::Borrow(amount, index)
            };
            if reserve == Pubkey::default()
                || !seen.insert((supply, reserve))
                || self.legs.len() >= MAX_LEGS
            {
                return Err(Failure::Provider);
            }
            self.legs.push(Leg {
                market,
                reserve,
                balance,
            });
        }
        self.count += usize::from(self.legs.len() > before);
        Ok(())
    }
}

impl Balance {
    fn quantity(&self, d: &[u8]) -> Result<(&'static str, BigUint)> {
        // Use exact wide intermediates for Q60 liquidity and the 256-bit BigFractionBytes index.
        match self {
            Self::Supply(shares) => {
                let minted = u64_at(d, 2592);
                let mut supply = (u64_at(d, 224) as u128 * ONE)
                    .checked_add(sf(d, 232))
                    .ok_or(Failure::Provider)?;
                for offset in [344, 360, 376] {
                    supply = supply.checked_sub(sf(d, offset)).ok_or(Failure::Provider)?;
                }
                if minted == 0 || *shares > minted || supply == 0 {
                    return Err(Failure::Provider);
                }
                Ok(("supply", BigUint::from(supply) * *shares / minted))
            }
            Self::Borrow(principal, index) => {
                let current = BigUint::from_bytes_le(&d[296..328]);
                if index.bits() == 0 || current < *index {
                    return Err(Failure::Provider);
                }
                Ok(("borrow", BigUint::from(*principal) * current / index))
            }
        }
    }
}

fn symbol(data: &[u8], mint: &str) -> String {
    // Don't ingest arbitrary token metadata or allow reserve names to alias the spendable majors.
    match mint {
        crate::agent::USDC => "USDC".into(),
        WSOL => "SOL".into(),
        _ => {
            let name = std::str::from_utf8(&data[5032..5064])
                .unwrap_or_default()
                .trim_end_matches('\0');
            if (1..=16).contains(&name.len())
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                && !["SOL", "WSOL", "USDC"]
                    .iter()
                    .any(|s| name.eq_ignore_ascii_case(s))
            {
                name.into()
            } else {
                mint[..8].to_owned()
            }
        }
    }
}

fn details(leg: &Leg, d: &[u8], now: u64) -> Result<Value> {
    let mint = address(d, 128);
    let decimals = u64_at(d, 272);
    let program = address(d, 408);
    if u64_at(d, 8) != 1
        || address(d, 32) != leg.market
        || mint == Pubkey::default()
        || ![SPL, TOKEN_2022].contains(&program)
        || decimals > 18
    {
        return Err(Failure::Provider);
    }
    let mint = mint.to_string();
    match mint.as_str() {
        crate::agent::USDC if program != SPL || decimals != 6 => return Err(Failure::Provider),
        WSOL if program != SPL || decimals != 9 => return Err(Failure::Provider),
        _ => {}
    }
    let (kind, units) = leg.balance.quantity(d)?;
    // Report six sub-atomic digits of accrued interest, avoiding float conversion
    // of the token balance. USD is an optional presentation estimate only.
    if units.bits() == 0 || units.bits() > 128 {
        return Err(Failure::Provider);
    }
    // Preserve even a residual single Q60 quantum without erasing other loans.
    let extra = if units.bits() < 42 { 19 } else { 6 };
    let scaled = (&units * 10u128.pow(extra)) / ONE;
    let full = decimal(&scaled, decimals as usize + extra as usize);
    let amount = full.trim_end_matches('0').trim_end_matches('.');
    let price = sf(d, 248);
    let price_at = u64_at(d, 264);
    let usd = if price > 0
        && d[25] & 63 == 63
        && now.checked_sub(price_at).is_some_and(|age| age <= 900)
    {
        Some(amount.parse::<f64>().map_err(|_| Failure::Provider)? * (price as f64 / ONE as f64))
    } else {
        None
    };
    Ok(
        json!({"market":leg.market.to_string(),"reserve":leg.reserve.to_string(),
        "mint":mint,"symbol":symbol(d,&mint),"kind":kind,"amount":amount,"usd":usd,"priceAt":price_at}),
    )
}

fn values(result: &Value, minimum: u64) -> Result<(u64, &[Value])> {
    let slot = result["context"]["slot"]
        .as_u64()
        .filter(|s| *s >= minimum)
        .ok_or(Failure::Provider)?;
    Ok((slot, result["value"].as_array().ok_or(Failure::Provider)?))
}

async fn resolve(s: &Services, book: Book, slot: u64) -> Result<Value> {
    let keys: BTreeSet<_> = book.legs.iter().map(|l| l.reserve).collect();
    let mut reserves = BTreeMap::new();
    if !keys.is_empty() {
        let addresses = keys.iter().map(ToString::to_string).collect::<Vec<_>>();
        let result = s
            .rpc(
                "getMultipleAccounts",
                json!([addresses,
            {"commitment":"confirmed","encoding":"base64","minContextSlot":slot}]),
            )
            .await?;
        let (_, accounts) = values(&result, slot)?;
        if accounts.len() != keys.len() {
            return Err(Failure::Provider);
        }
        for (k, v) in keys.into_iter().zip(accounts) {
            reserves.insert(k, decode(v, 8624, RESERVE)?);
        }
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::Provider)?
        .as_secs();
    let mut rows = Vec::new();
    let (mut deposits, mut debt) = (Some(0.0), Some(0.0));
    for leg in &book.legs {
        let row = details(leg, &reserves[&leg.reserve], now)?;
        let total = if matches!(leg.balance, Balance::Supply(_)) {
            &mut deposits
        } else {
            &mut debt
        };
        *total = total.zip(row["usd"].as_f64()).map(|(a, b)| a + b);
        rows.push(row);
    }
    Ok(json!({"count":book.count,"depositsUsd":deposits,"debtUsd":debt,"rows":rows}))
}

pub(crate) async fn load(s: &Services, owner: &Pubkey, market: Option<&str>) -> Result<Value> {
    let scope = market.map(key).transpose().map_err(|_| Failure::Invalid)?;
    let mut filters = vec![
        json!({"dataSize":3344}),
        json!({"memcmp":{"offset":0,"bytes":"VEdzkJnDweW"}}),
        json!({"memcmp":{"offset":64,"bytes":owner.to_string()}}),
    ];
    if let Some(m) = scope {
        filters.push(json!({"memcmp":{"offset":32,"bytes":m.to_string()}}));
    }
    let result = s
        .rpc(
            "getProgramAccounts",
            json!([PROGRAM.to_string(),
        {"commitment":"confirmed","encoding":"base64","withContext":true,"filters":filters}]),
        )
        .await?;
    let (slot, accounts) = values(&result, 1)?;
    if accounts.len() > MAX_OBLIGATIONS {
        return Err(Failure::Provider);
    }
    let mut seen = BTreeSet::new();
    let mut book = Book::default();
    for row in accounts {
        if !seen.insert(key(row["pubkey"].as_str().ok_or(Failure::Provider)?)?) {
            return Err(Failure::Provider);
        }
        book.add(&row["account"], owner, scope)?;
    }
    resolve(s, book, slot).await
}

fn vanilla(owner: &Pubkey, market: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(
        &[
            &[0],
            &[0],
            owner.as_ref(),
            market.as_ref(),
            &[0; 32],
            &[0; 32],
        ],
        &PROGRAM,
    )
    .0
}

// SDK utils/ObligationType.ts getObligationPdaWithArgs. Historical seeds may
// refer to closed obligations. Never trust an index-provided arbitrary address.
fn leveraged(owner: &Pubkey, row: &Value) -> Option<(Pubkey, Pubkey)> {
    let tag = u8::try_from(row["tag"].as_u64()?).ok()?;
    let id = u8::try_from(row["pdaId"].as_u64()?).ok()?;
    let kind = match tag {
        1 | 3 => "mint",
        4 | 6 => "reserve",
        _ => return None,
    };
    if row["seedKind"] != kind
        || row
            .get("owner")
            .is_some_and(|v| v != owner.to_string().as_str())
    {
        return None;
    }
    let market = key(row["market"].as_str()?).ok()?;
    let coll = key(row["collSeed"].as_str()?).ok()?;
    let debt = key(row["debtSeed"].as_str()?).ok()?;
    let (pda, _) = Pubkey::find_program_address(
        &[
            &[tag],
            &[id],
            owner.as_ref(),
            market.as_ref(),
            coll.as_ref(),
            debt.as_ref(),
        ],
        &PROGRAM,
    );
    (row["obligation"] == pda.to_string()).then_some((pda, market))
}

async fn discover(s: &Services, path: &str) -> Value {
    let fetch = async {
        let req = s
            .http
            .get(format!("{}/v2/kamino-market{path}", s.kamino_url));
        parse(&read(req, 262_144).await?)
    };
    tokio::time::timeout(Duration::from_millis(750), fetch)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(Value::Null)
}

pub(crate) async fn load_discovered(
    s: &Services,
    owner: &Pubkey,
    index: Option<&Value>,
) -> Result<Value> {
    let path = format!("/users/{owner}/obligation-seeds");
    let (markets, seeds) = tokio::join!(discover(s, ""), discover(s, &path));
    load_index(
        s,
        owner,
        Some((&markets, &seeds)),
        index.unwrap_or(&json!([])),
    )
    .await
}

fn primary_keys(owner: &Pubkey, market: Pubkey, index: &Value) -> Result<BTreeMap<Pubkey, Pubkey>> {
    let rows = index
        .as_array()
        .filter(|r| r.len() < MAX_OBLIGATIONS)
        .ok_or(Failure::Provider)?;
    let mut keys = BTreeMap::new();
    for row in rows {
        let state = row.get("state").unwrap_or(row);
        if state["owner"] != owner.to_string()
            || state["lendingMarket"] != market.to_string()
            || keys
                .insert(
                    key(row["obligationAddress"].as_str().ok_or(Failure::Provider)?)?,
                    market,
                )
                .is_some()
        {
            return Err(Failure::Provider);
        }
    }
    Ok(keys)
}

fn add_discovered(
    keys: &mut BTreeMap<Pubkey, Pubkey>,
    owner: &Pubkey,
    markets: &Value,
    seeds: &Value,
) {
    // At Solana's batch limit still correct stale REST labels for keys we
    // already hold. Both discovery inputs have their own bounded work limit.
    let mut record = |pda, market| {
        if keys.len() < 100 || keys.contains_key(&pda) {
            keys.insert(pda, market);
        }
    };
    for row in markets.as_array().into_iter().flatten().take(256) {
        if row
            .get("programId")
            .is_some_and(|p| p != PROGRAM.to_string().as_str())
        {
            continue;
        }
        if let Some(m) = row["lendingMarket"].as_str().and_then(|v| key(v).ok()) {
            record(vanilla(owner, &m), m);
        }
    }
    for row in seeds.as_array().into_iter().flatten().take(256) {
        if let Some((pda, m)) = leveraged(owner, row) {
            record(pda, m);
        }
    }
}

// Keep independent discovery usable when the primary REST index is malformed.
// Drop the entire invalid index. All candidates still require RPC verification.
async fn load_index(
    s: &Services,
    owner: &Pubkey,
    discovery: Option<(&Value, &Value)>,
    index: &Value,
) -> Result<Value> {
    let market = key(super::PRIMARY)?;
    let mut keys = match primary_keys(owner, market, index) {
        Ok(keys) => keys,
        Err(_) if discovery.is_some() => BTreeMap::new(),
        Err(error) => return Err(error),
    };
    keys.insert(vanilla(owner, &market), market);
    if let Some((markets, seeds)) = discovery {
        add_discovered(&mut keys, owner, markets, seeds);
    }
    let primary_only = keys.values().all(|m| *m == market);
    let addresses = keys.keys().map(ToString::to_string).collect::<Vec<_>>();
    let result = s
        .rpc(
            "getMultipleAccounts",
            json!([addresses,{"commitment":"confirmed","encoding":"base64"}]),
        )
        .await?;
    let (slot, accounts) = values(&result, 1)?;
    if accounts.len() != keys.len() {
        return Err(Failure::Provider);
    }
    let mut book = Book::default();
    for (expected, account) in keys.into_values().zip(accounts) {
        if account.is_null() {
            continue;
        }
        book.add(account, owner, Some(expected))?;
    }
    let mut response = resolve(s, book, slot).await?;
    if primary_only {
        response["scopeMarket"] = json!(market.to_string());
    }
    response["partial"] = json!(true);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;
    use axum::{
        routing::{get, post},
        Json, Router,
    };

    const USER: Pubkey = Pubkey::new_from_array([22; 32]);
    const POOL: Pubkey = Pubkey::new_from_array([11; 32]);
    const MARKET: Pubkey = pubkey!("7u3HeHxYDLhnCoErrtycNokbQYbWGzLs6JSDqGAv5PfF");
    // Independent web3.js derivation using the Waillet extension's vanilla seeds.
    const VANILLA: &str = "H3dS3rn44LW4gbMWeYjdvi52N7B8MuzbPyLPvaNnS1Gu";

    fn account(d: &[u8]) -> Value {
        json!({"owner":PROGRAM.to_string(),"space":d.len(),"executable":false,
          "data":[STANDARD.encode(d),"base64"]})
    }

    fn obligation() -> Vec<u8> {
        let mut d = vec![0; 3344];
        d[..8].copy_from_slice(&OBLIGATION);
        d[32..64].copy_from_slice(MARKET.as_ref());
        d[64..96].copy_from_slice(USER.as_ref());
        // Sparse entries at the last possible offsets. Obligation cached USD fields all zero.
        d[1048..1080].copy_from_slice(POOL.as_ref());
        d[1080..1088].copy_from_slice(&2_000_000u64.to_le_bytes());
        d[2008..2040].copy_from_slice(POOL.as_ref());
        d[2040..2056].copy_from_slice(&ONE.to_le_bytes());
        d[2096..2112].copy_from_slice(&(ONE * 200_000).to_le_bytes());
        d
    }

    fn reserve() -> Vec<u8> {
        let mut d = vec![0; 8624];
        d[..8].copy_from_slice(&RESERVE);
        d[8] = 1;
        d[25] = 63;
        d[32..64].copy_from_slice(MARKET.as_ref());
        d[128..160].copy_from_slice(key(crate::agent::USDC).unwrap().as_ref());
        d[224..232].copy_from_slice(&5_000_000u64.to_le_bytes());
        d[232..248].copy_from_slice(&(ONE * 1_300_000).to_le_bytes());
        d[248..264].copy_from_slice(&ONE.to_le_bytes());
        d[264..272].copy_from_slice(&1000u64.to_le_bytes());
        d[272] = 6;
        d[296..312].copy_from_slice(&(ONE * 5 / 4).to_le_bytes());
        for fee in [344, 360, 376] {
            d[fee..fee + 16].copy_from_slice(&(100_000 * ONE).to_le_bytes());
        }
        d[408..440].copy_from_slice(SPL.as_ref());
        d[2592..2600].copy_from_slice(&4_000_000u64.to_le_bytes());
        d
    }

    #[test]
    fn exact_fees_receipts_borrow_index_and_age() {
        let mut book = Book::default();
        book.add(&account(&obligation()), &USER, None).unwrap();
        assert_eq!(book.count, 1);
        assert_eq!(book.legs.len(), 2);
        let mut d = reserve();
        let supply = details(&book.legs[0], &d, 1001).unwrap();
        assert_eq!(supply["amount"], "3");
        assert_eq!(supply["symbol"], "USDC");
        assert_eq!(supply["usd"], 3.0);
        let debt = details(&book.legs[1], &d, 1001).unwrap();
        assert_eq!(debt["amount"], "0.25");
        assert_eq!(debt["usd"], 0.25);
        for now in [999, 1901] {
            assert!(details(&book.legs[0], &d, now).unwrap()["usd"].is_null());
        }
        d[25] = 0;
        assert!(details(&book.legs[0], &d, 1001).unwrap()["usd"].is_null());
        d[128..160].copy_from_slice(POOL.as_ref());
        d[5032..5037].copy_from_slice(b"cbBTC");
        assert_eq!(details(&book.legs[0], &d, 1001).unwrap()["symbol"], "cbBTC");
        d[5032..5037].copy_from_slice(b"USDC\0");
        assert_ne!(details(&book.legs[0], &d, 1001).unwrap()["symbol"], "USDC");
    }

    #[test]
    fn canonical_decimals_and_distinct_markets_are_enforced() {
        let mut book = Book::default();
        let mut raw = obligation();
        book.add(&account(&raw), &USER, None).unwrap();
        raw[32..64].copy_from_slice(POOL.as_ref());
        book.add(&account(&raw), &USER, None).unwrap();
        assert_eq!(book.count, 2);
        assert_eq!(book.legs.len(), 4);
        let mut d = reserve();
        assert!(details(&book.legs[2], &d, 1001).is_err());
        d[272] = 9;
        assert!(details(&book.legs[0], &d, 1001).is_err());
        d[128..160].copy_from_slice(key(WSOL).unwrap().as_ref());
        let sol = details(&book.legs[0], &d, 1001).unwrap();
        assert_eq!(sol["symbol"], "SOL");
        assert_eq!(sol["amount"], "0.003");
        d[408..440].copy_from_slice(TOKEN_2022.as_ref());
        assert!(details(&book.legs[0], &d, 1001).is_err());
    }

    #[test]
    fn rejects_wrong_owner_market_type_duplicates_and_bad_arithmetic() {
        let data = obligation();
        let add = |a: &Value, owner: &Pubkey, scope| Book::default().add(a, owner, scope);
        assert!(add(&account(&data), &POOL, None).is_err());
        assert!(add(&account(&data), &USER, Some(POOL)).is_err());
        assert!(add(&account(&data[..3343]), &USER, None).is_err());
        let mut foreign = account(&data);
        foreign["owner"] = json!(SPL.to_string());
        assert!(add(&foreign, &USER, None).is_err());
        let mut duplicate = data.clone();
        duplicate.copy_within(1048..1088, 96);
        assert!(add(&account(&duplicate), &USER, None).is_err());
        let mut book = Book::default();
        book.add(&account(&data), &USER, None).unwrap();
        for (start, end) in [(0, 1), (32, 64), (64, 96), (1048, 1080), (2008, 2040)] {
            let mut d = data.clone();
            d[start..end].fill(0);
            assert!(add(&account(&d), &USER, None).is_err());
        }
        for (start, end) in [
            (8, 16),
            (32, 64),
            (128, 160),
            (224, 248),
            (408, 440),
            (2592, 2600),
        ] {
            let mut d = reserve();
            d[start..end].fill(0);
            assert!(details(&book.legs[0], &d, 1001).is_err());
        }
        let mut d = reserve();
        d[296..328].fill(0);
        assert!(details(&book.legs[1], &d, 1001).is_err());
        assert!(Balance::Borrow(1, BigUint::default())
            .quantity(&reserve())
            .is_err());
        assert!(values(&json!({"context":{"slot":1},"value":[]}), 2).is_err());
    }

    fn services() -> Services {
        Services::production(
            Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        )
    }

    async fn fixture(case: &'static str) -> Services {
        let rpc = move |Json(req): Json<Value>| async move {
            let p = &req["params"];
            let rows = if req["method"] == "getProgramAccounts" {
                assert_eq!(p[0], PROGRAM.to_string());
                assert_eq!(
                    p[1]["filters"][2]["memcmp"],
                    json!({"offset":64,"bytes":USER.to_string()})
                );
                let item = json!({"pubkey":MARKET.to_string(),"account":account(&obligation())});
                match case {
                    "empty" => json!([]),
                    "dupe" => json!([item, item]),
                    _ => json!([item]),
                }
            } else {
                assert_eq!(req["method"], "getMultipleAccounts");
                if p[1]["minContextSlot"].is_null() {
                    assert_eq!(p[0], json!([VANILLA]));
                    if case == "empty" {
                        json!([null])
                    } else {
                        json!([account(&obligation())])
                    }
                } else {
                    assert_eq!(p[0], json!([POOL.to_string()]));
                    assert_eq!(p[1]["minContextSlot"], 99);
                    if case == "badReserve" {
                        json!([null])
                    } else {
                        json!([account(&reserve())])
                    }
                }
            };
            Json(json!({"jsonrpc":"2.0","id":1,"result":{"context":{"slot":99},"value":rows}}))
        };
        let routes = Router::new().route("/rpc", post(rpc));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = services();
        s.rpc_url = format!("http://{}/rpc", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        s
    }

    #[tokio::test]
    async fn scan_and_market_fallback_see_even_fresh_unindexed_supply() {
        let s = fixture("").await;
        let result = load(&s, &USER, None).await.unwrap();
        assert_eq!(result["count"], 1);
        assert_eq!(result["rows"][0]["amount"], "3");
        assert_eq!(result["rows"][1]["kind"], "borrow");
        assert!(result["depositsUsd"].is_null());
        let market = load_index(&s, &USER, None, &json!([])).await.unwrap();
        assert_eq!(result["rows"], market["rows"]);
        assert_eq!(market["scopeMarket"], MARKET.to_string());
        assert_eq!(
            load(&fixture("empty").await, &USER, None).await.unwrap()["count"],
            0
        );
        for case in ["dupe", "badReserve"] {
            assert!(load(&fixture(case).await, &USER, None).await.is_err());
        }
        let row = json!({"obligationAddress":VANILLA,"state":{"owner":USER.to_string(),"lendingMarket":MARKET.to_string()}});
        assert_eq!(
            load_index(&s, &USER, None, &json!([row])).await.unwrap(),
            market
        );
        assert!(load_index(&s, &USER, None, &json!([row, row]))
            .await
            .is_err());
        assert!(load_index(&s, &POOL, None, &json!([row])).await.is_err());
        let foreign = json!([{"owner":POOL.to_string(), "obligationAddress": POOL.to_string()}]);
        let fallback = load_index(&s, &USER, Some((&json!([]), &json!([]))), &foreign)
            .await
            .unwrap();
        assert_eq!(fallback, market);
        let empty = fixture("empty").await;
        assert_eq!(
            load_index(&empty, &USER, None, &json!([])).await.unwrap()["count"],
            0
        );
        let closed = load_index(&empty, &USER, None, &json!([row]))
            .await
            .unwrap();
        assert_eq!(closed["count"], 0);
        assert_eq!(closed["partial"], true);
        assert!(load(&s, &USER, Some("invalid")).await.is_err());
    }

    #[test]
    fn official_seed_is_bound_to_owner_market_and_type() {
        let owner = key("AcNSmd5CxwLs21TYUmhWt7CW2v159TdYRkvQxb1iBYRj").unwrap();
        let mut row = json!({"obligation":"32UDMgfoDAFoJxMBVfqie1xL7S9VoV4iwsLLtz6CmSMX",
            "market":MARKET.to_string(),"tag":1,"pdaId":0,
            "collSeed":"bSo13r4TkiE4KumL71LsHTPpL2euBYLFx6h9HP3piy1",
            "debtSeed":WSOL,"seedKind":"mint"});
        assert_eq!(leveraged(&owner, &row).unwrap().1, MARKET);
        assert!(leveraged(&USER, &row).is_none());
        row["tag"] = json!(4);
        assert!(leveraged(&owner, &row).is_none());
        row["seedKind"] = json!("reserve");
        assert!(leveraged(&owner, &row).is_none());
    }

    #[test]
    fn full_batch_allows_market_corrections_but_no_extra_address() {
        let market = Pubkey::new_from_array([44; 32]);
        let secondary = vanilla(&USER, &market);
        let mut keys = (1..=99)
            .map(|id| (Pubkey::new_from_array([id; 32]), MARKET))
            .collect::<BTreeMap<_, _>>();
        keys.insert(secondary, MARKET);
        let markets =
            json!([{"lendingMarket":POOL.to_string()}, {"lendingMarket":market.to_string()}]);
        add_discovered(&mut keys, &USER, &markets, &Value::Null);
        assert_eq!(keys.len(), 100);
        assert_eq!(keys[&secondary], market);
        assert!(!keys.contains_key(&vanilla(&USER, &POOL)));
    }

    #[tokio::test]
    async fn discovery_includes_nonprimary_and_leverage_and_checks_market() {
        let market = Pubkey::new_from_array([44; 32]);
        let secondary = vanilla(&USER, &market).to_string();
        let (lev, _) = Pubkey::find_program_address(
            &[
                &[4],
                &[7],
                USER.as_ref(),
                market.as_ref(),
                POOL.as_ref(),
                MARKET.as_ref(),
            ],
            &PROGRAM,
        );
        let seed = json!({"tag":4,"pdaId":7,"seedKind":"reserve","market":market.to_string(),
            "collSeed":POOL.to_string(),"debtSeed":MARKET.to_string(),"obligation":lev.to_string()});
        let markets =
            json!([{"lendingMarket":market.to_string()},{"lendingMarket":market.to_string()}]);
        let seeds = json!([seed,seed,{"obligation":POOL.to_string()}]);
        let stale = json!([{"owner":USER.to_string(), "lendingMarket":MARKET.to_string(),
            "obligationAddress":secondary}]);
        let rpc = move |Json(req): Json<Value>| {
            let secondary = secondary.clone();
            async move {
                let addresses = req["params"][0].as_array().unwrap();
                let values = if req["params"][1]["minContextSlot"].is_null() {
                    assert_eq!(addresses.len(), 3);
                    assert!(addresses.contains(&json!(VANILLA)));
                    assert!(addresses.contains(&json!(secondary)));
                    assert!(addresses.contains(&json!(lev.to_string())));
                    let mut raw = obligation();
                    raw[32..64].copy_from_slice(market.as_ref());
                    addresses
                        .iter()
                        .map(|id| {
                            if id == &secondary {
                                account(&raw)
                            } else {
                                Value::Null
                            }
                        })
                        .collect::<Vec<_>>()
                } else {
                    assert_eq!(addresses, &[json!(POOL.to_string())]);
                    let mut raw = reserve();
                    raw[32..64].copy_from_slice(market.as_ref());
                    vec![account(&raw)]
                };
                Json(
                    json!({"jsonrpc":"2.0","id":1,"result":{"context":{"slot":99},"value":values}}),
                )
            }
        };
        let routes = Router::new()
            .route("/rpc", post(rpc))
            .route(
                "/v2/kamino-market",
                get(move || async move { Json(markets) }),
            )
            .route(
                &format!("/v2/kamino-market/users/{USER}/obligation-seeds"),
                get(move || async move { Json(seeds) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = services();
        s.kamino_url = format!("http://{}", listener.local_addr().unwrap());
        s.rpc_url = format!("{}/rpc", s.kamino_url);
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let result = load_discovered(&s, &USER, None).await.unwrap();
        assert_eq!(result["count"], 1);
        assert_eq!(result["partial"], true);
        assert_eq!(result["rows"][0]["market"], market.to_string());
        assert!(result["scopeMarket"].is_null());
        assert_eq!(result["rows"][0]["amount"], "3");
        let recovered = load_discovered(&s, &USER, Some(&stale)).await.unwrap();
        assert_eq!(recovered, result);
    }

    #[tokio::test]
    #[ignore = "reads the official Kamino OpenAPI example on Solana mainnet"]
    async fn compare_live_obligations_and_discovery() {
        // Public example from /v2/kamino-market/users/{userPubkey}/obligation-seeds.
        // No wallet keys or model credentials. Holdings change, so compare
        // market, asset and leg identities instead of pinning dollar amounts.
        let owner = pubkey!("AcNSmd5CxwLs21TYUmhWt7CW2v159TdYRkvQxb1iBYRj");
        let s = Services::production(
            Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        );
        let full = load(&s, &owner, None).await.unwrap();
        let fallback = load_discovered(&s, &owner, None).await.unwrap();
        let identities = |v: &Value| {
            let mut rows = v["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| format!("{} {} {}", r["market"], r["mint"], r["kind"]))
                .collect::<Vec<_>>();
            rows.sort_unstable();
            rows
        };
        assert!(full["count"].as_u64().unwrap() > 0);
        assert_eq!(identities(&full), identities(&fallback));
        assert_eq!(fallback["partial"], true);
    }

    #[tokio::test]
    async fn stalled_discovery_keeps_primary_and_limits_http_wait() {
        let mut s = fixture("").await;
        let routes = Router::new().fallback(|| async { std::future::pending::<String>().await });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        s.kamino_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            load_discovered(&s, &USER, Some(&json!([]))),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result["scopeMarket"], MARKET.to_string());
        assert_eq!(result["count"], 1);
        assert_eq!(result["partial"], true);
    }
}
