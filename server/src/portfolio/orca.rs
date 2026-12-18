//! Gross Whirlpools principal. Accrued fees, rewards and Token-2022 transfer
//! charges are separate from liquidity. No NFT metadata is fetched.
//! Layouts and PDAs: https://github.com/orca-so/whirlpools/tree/main/rust-sdk/client/src
//! Bundle discovery: https://github.com/orca-so/whirlpools/blob/main/rust-sdk/whirlpool/src/position.rs
use crate::{
    chain::{SPL, TOKEN_2022},
    Failure, Result, Services,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use orca_whirlpools_core::{
    try_get_token_estimates_from_liquidity, MAX_SQRT_PRICE, MAX_TICK_INDEX, MIN_SQRT_PRICE,
    MIN_TICK_INDEX,
};
use serde_json::{json, Value};
use solana_pubkey::{pubkey, Pubkey};
use std::collections::{BTreeMap, BTreeSet};

const LIMIT: usize = 48;
const POSITION: [u8; 8] = [170, 188, 143, 228, 122, 64, 247, 208];
const BUNDLE: [u8; 8] = [129, 169, 175, 65, 185, 95, 32, 100];
const POOL: [u8; 8] = [63, 149, 209, 12, 225, 128, 99, 9];

// Official mainnet deployments (mutable and immutable), paired with their
// distinct config accounts. Whirlpools under another config are not accepted.
const PROGRAMS: [(Pubkey, Pubkey); 2] = [
    (
        pubkey!("whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc"),
        pubkey!("2LecshUwdy9xi7meFgHtFJQNSKk4KdTrcpvaB56dP2NQ"),
    ),
    (
        pubkey!("iwhrLHdsgrvmnwU8GF2FSmyabSMjfHwFGJAX2ufJ3ZN"),
        pubkey!("8pm8erUsaMpmZ47LttHAPgnDx7xGZUvxY4q47vTCs5Nj"),
    ),
];

struct Reader<'a> {
    service: &'a Services,
    slot: u64,
}

impl Reader<'_> {
    async fn get(&mut self, keys: &[Pubkey]) -> Result<Vec<Value>> {
        if keys.is_empty() {
            return Ok(vec![]);
        }
        if keys.len() > 100 {
            return Err(Failure::Invalid);
        }
        let addresses = keys.iter().map(ToString::to_string).collect::<Vec<_>>();
        let mut reply = self
            .service
            .rpc(
                "getMultipleAccounts",
                json!([addresses,{
                    "encoding":"base64","commitment":"confirmed","minContextSlot":self.slot
                }]),
            )
            .await?;
        self.slot = reply["context"]["slot"]
            .as_u64()
            .filter(|n| *n >= self.slot)
            .ok_or(Failure::Provider)?;
        match reply["value"].take() {
            Value::Array(rows) if rows.len() == keys.len() => Ok(rows),
            _ => Err(Failure::Provider),
        }
    }
}

fn data(account: &Value, owner: Pubkey) -> Option<Vec<u8>> {
    if account["owner"] != owner.to_string()
        || account["executable"] != false
        || account["data"][1] != "base64"
    {
        return None;
    }
    STANDARD.decode(account["data"][0].as_str()?).ok()
}

fn decimals(account: &Value) -> Option<usize> {
    let owner = account["owner"].as_str()?.parse().ok()?;
    let bytes = data(account, owner)?;
    // Both programs share the 82-byte base mint. Extended mint accounts have
    // account type Mint (1) at offset 165. Never interpret a token account as a mint.
    if !matches!(owner, SPL | TOKEN_2022)
        || !(bytes.len() == 82 || owner == TOKEN_2022 && bytes.get(165) == Some(&1))
        || bytes[45] != 1
        || bytes[44] > 38
    {
        return None;
    }
    Some(bytes[44] as usize)
}

struct Position {
    program: Pubkey,
    pool: Pubkey,
    liquidity: u128,
    lower: i32,
    upper: i32,
}

fn position(account: &Value, mint: Pubkey, program: Pubkey) -> Option<Position> {
    let bytes = data(account, program)?;
    if bytes.len() != 216 || bytes[..8] != POSITION || bytes[40..72] != mint.to_bytes() {
        return None;
    }
    let lower = i32::from_le_bytes(bytes[88..92].try_into().ok()?);
    let upper = i32::from_le_bytes(bytes[92..96].try_into().ok()?);
    if lower < MIN_TICK_INDEX || upper > MAX_TICK_INDEX || lower >= upper {
        return None;
    }
    Some(Position {
        program,
        pool: Pubkey::try_from(&bytes[8..40]).ok()?,
        liquidity: u128::from_le_bytes(bytes[72..88].try_into().ok()?),
        lower,
        upper,
    })
}

struct Pool {
    a: Pubkey,
    b: Pubkey,
    sqrt: u128,
    spacing: i32,
}

fn pool(account: &Value, key: Pubkey, program: Pubkey) -> Option<Pool> {
    let bytes = data(account, program)?;
    let (_, config) = PROGRAMS.iter().find(|(id, _)| *id == program)?;
    if bytes.len() != 653 || bytes[..8] != POOL || bytes[8..40] != config.to_bytes() {
        return None;
    }
    let a = Pubkey::try_from(&bytes[101..133]).ok()?;
    let b = Pubkey::try_from(&bytes[181..213]).ok()?;
    let spacing = u16::from_le_bytes(bytes[41..43].try_into().ok()?) as i32;
    let sqrt = u128::from_le_bytes(bytes[65..81].try_into().ok()?);
    // Adaptive-fee pools use the fee tier seed, which may differ from tick spacing.
    let derived = Pubkey::create_program_address(
        &[
            b"whirlpool",
            config.as_ref(),
            a.as_ref(),
            b.as_ref(),
            &bytes[43..45],
            &bytes[40..41],
        ],
        &program,
    )
    .ok()?;
    if key != derived
        || a >= b
        || spacing == 0
        || !(MIN_SQRT_PRICE..=MAX_SQRT_PRICE).contains(&sqrt)
    {
        return None;
    }
    Some(Pool {
        a,
        b,
        sqrt,
        spacing,
    })
}

fn pda(program: Pubkey, seeds: &[&[u8]]) -> Result<Pubkey> {
    Pubkey::try_find_program_address(seeds, &program)
        .map(|p| p.0)
        .ok_or(Failure::Provider)
}

fn bitmap(account: &Value, mint: Pubkey, program: Pubkey) -> Option<[u8; 32]> {
    let bytes = data(account, program)?;
    // The program reserves 64 additional bytes beyond the SDK struct.
    if !matches!(bytes.len(), 72 | 136) || bytes[..8] != BUNDLE || bytes[8..40] != mint.to_bytes() {
        return None;
    }
    bytes[40..72].try_into().ok()
}

async fn positions(
    reader: &mut Reader<'_>,
    mints: &[Pubkey],
    partial: &mut bool,
) -> Result<Vec<Position>> {
    let candidates: BTreeSet<_> = mints.iter().take(LIMIT).copied().collect();
    // Prioritize standalone positions for both deployments before bundle PDAs.
    // 48 NFTs -> at most 96 standalone keys. Report any omitted bundle probes.
    let mut keys = vec![];
    let mut probes = vec![];
    for bundled in [false, true] {
        for &mint in &candidates {
            for (program, _) in PROGRAMS {
                if keys.len() == 100 {
                    *partial = true;
                    break;
                }
                let seed: &[u8] = if bundled {
                    b"position_bundle"
                } else {
                    b"position"
                };
                keys.push(pda(program, &[seed, mint.as_ref()])?);
                probes.push((mint, program, bundled));
            }
        }
    }
    let mut found = Vec::new();
    let mut children = Vec::new();
    for ((mint, program, bundled), account) in probes.into_iter().zip(reader.get(&keys).await?) {
        if account.is_null() {
            continue;
        }
        if !bundled {
            found.push(position(&account, mint, program).ok_or(Failure::Provider)?);
            continue;
        }
        let bits = bitmap(&account, mint, program).ok_or(Failure::Provider)?;
        for index in 0..256 {
            if bits[index / 8] & (1 << (index % 8)) == 0 {
                continue;
            }
            if children.len() + found.len() >= LIMIT {
                *partial = true;
                break;
            }
            let key = pda(
                program,
                &[
                    b"bundled_position",
                    mint.as_ref(),
                    index.to_string().as_bytes(),
                ],
            )?;
            children.push((key, mint, program));
        }
    }
    let keys = children.iter().map(|t| t.0).collect::<Vec<_>>();
    for ((_, mint, program), account) in children.into_iter().zip(reader.get(&keys).await?) {
        found.push(position(&account, mint, program).ok_or(Failure::Provider)?);
    }
    if found.len() > LIMIT {
        *partial = true;
        found.truncate(LIMIT);
    }
    Ok(found)
}

/// Input mints must come from the authenticated wallet's verified SPL and
/// Token-2022 holdings (amount=1, decimals=0). Max four bounded RPC requests.
pub(crate) async fn load(s: &Services, mints: &[Pubkey]) -> Result<Value> {
    let mut reader = Reader {
        service: s,
        slot: 0,
    };
    let mut partial = mints.len() > LIMIT;
    let positions = positions(&mut reader, mints, &mut partial).await?;
    let keys: BTreeMap<_, _> = positions.iter().map(|p| (p.pool, p.program)).collect();
    let addresses: Vec<_> = keys.keys().copied().collect();
    let mut pools = BTreeMap::new();
    let mut tokens = BTreeSet::new();
    for ((key, program), account) in keys.into_iter().zip(reader.get(&addresses).await?) {
        let state = pool(&account, key, program).ok_or(Failure::Provider)?;
        tokens.extend([state.a, state.b]);
        pools.insert(key, (program, state));
    }
    let tokens = tokens.into_iter().collect::<Vec<_>>();
    let mint_data = reader.get(&tokens).await?;
    let scale: BTreeMap<_, _> = tokens
        .into_iter()
        .zip(mint_data)
        .filter_map(|(key, account)| decimals(&account).map(|d| (key, d)))
        .collect();
    let mut rows = vec![];
    for p in positions {
        let (program, pool) = pools.get(&p.pool).ok_or(Failure::Provider)?;
        if *program != p.program || p.lower % pool.spacing != 0 || p.upper % pool.spacing != 0 {
            return Err(Failure::Provider);
        }
        let (a, b) =
            try_get_token_estimates_from_liquidity(p.liquidity, pool.sqrt, p.lower, p.upper, false)
                .map_err(|_| Failure::Provider)?;
        let amount = |raw: u64, mint| {
            scale
                .get(&mint)
                .map(|d| crate::avalanche::decimal(raw.into(), *d))
        };
        partial |= !scale.contains_key(&pool.a) || !scale.contains_key(&pool.b);
        rows.push(json!({
            "pool":p.pool.to_string(),"mintA":pool.a.to_string(),"mintB":pool.b.to_string(),
            "liquidity":p.liquidity.to_string(),"amountA":amount(a,pool.a),"amountB":amount(b,pool.b)
        }));
    }
    Ok(json!({"count":rows.len(),"rows":rows,"partial":partial}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};

    // Public vectors from Orca's client/src/pda/{position,position_bundle}.rs.
    const NFT: Pubkey = pubkey!("6sf6fSK6tTubFA2LMCeTzt4c6DeNVyA6WpDDgtWs7a5p");
    const SINGLE: &str = "2EtH4ZZStW8Ffh2CbbW4baekdtWgPLcBXfYQ6FRmMVsq";
    const BUNDLE_ID: &str = "At1QvbnANV6imkdNkfB4h1XsY4jbTzPAmScgjLCnM7jy";
    const CHILD: &str = "9Zj8oWYVQdBCtqMn9Z3YyGo8o7hVXLEUZ5x5no5ykVm6";
    const A: Pubkey = pubkey!("So11111111111111111111111111111111111111112");
    const B: Pubkey = pubkey!("2b1kV6DkPAnxd5ixfnxCpjxmKwqjjaYmCZfHsFu24GXo");
    const ID: Pubkey = pubkey!("JDQ9GDphXV5ENDrAQtRFvT98m3JwsVJJk8BYHoX8uTAg");

    fn account(program: Pubkey, bytes: &[u8]) -> Value {
        json!({"owner":program.to_string(),"executable":false,"data":[STANDARD.encode(bytes),"base64"]})
    }

    fn pos_bytes() -> [u8; 216] {
        let mut bytes = [0; 216];
        bytes[..8].copy_from_slice(&POSITION);
        bytes[8..40].copy_from_slice(ID.as_ref());
        bytes[40..72].copy_from_slice(NFT.as_ref());
        bytes[72..88].copy_from_slice(&1_000_000u128.to_le_bytes());
        bytes[88..92].copy_from_slice(&(-10i32).to_le_bytes());
        bytes[92..96].copy_from_slice(&10i32.to_le_bytes());
        bytes
    }

    fn whirlpool(sqrt: u128) -> [u8; 653] {
        let (program, config) = PROGRAMS[0];
        let (key, bump) = Pubkey::find_program_address(
            &[
                b"whirlpool",
                config.as_ref(),
                A.as_ref(),
                B.as_ref(),
                &2u16.to_le_bytes(),
            ],
            &program,
        );
        assert_eq!(key, ID);
        let mut bytes = [0; 653];
        bytes[..8].copy_from_slice(&POOL);
        bytes[8..40].copy_from_slice(config.as_ref());
        bytes[40] = bump;
        bytes[41] = 2;
        bytes[43] = 2;
        bytes[65..81].copy_from_slice(&sqrt.to_le_bytes());
        bytes[101..133].copy_from_slice(A.as_ref());
        bytes[181..213].copy_from_slice(B.as_ref());
        bytes
    }

    fn fixture(sqrt: u128) -> BTreeMap<String, Value> {
        let (program, _) = PROGRAMS[0];
        let mut mint_a = [0; 82];
        mint_a[44] = 9;
        mint_a[45] = 1;
        let mut mint_b = [0; 170];
        mint_b[44] = 6;
        mint_b[45] = 1;
        mint_b[165] = 1;
        BTreeMap::from([
            (SINGLE.into(), account(program, &pos_bytes())),
            (ID.to_string(), account(program, &whirlpool(sqrt))),
            (A.to_string(), account(SPL, &mint_a)),
            (B.to_string(), account(TOKEN_2022, &mint_b)),
        ])
    }

    async fn service(records: BTreeMap<String, Value>) -> Services {
        let route = post(move |Json(req): Json<Value>| async move {
            assert_eq!(req["method"], "getMultipleAccounts");
            let keys = req["params"][0].as_array().unwrap();
            assert!(!keys.is_empty() && keys.len() <= 100);
            let config = &req["params"][1];
            assert_eq!(config["commitment"], "confirmed");
            assert_eq!(config["encoding"], "base64");
            let slot = config["minContextSlot"].as_u64().unwrap() + 1;
            assert!(slot <= 4);
            let values = keys
                .iter()
                .map(|k| records.get(k.as_str().unwrap()))
                .collect::<Vec<_>>();
            Json(json!({"jsonrpc":"2.0","id":1,"result":{"context":{"slot":slot},"value":values}}))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile =
            crate::model::Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap();
        let mut s = Services::production(profile);
        s.rpc_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/", route))
                .await
                .unwrap()
        });
        s
    }

    #[tokio::test]
    async fn official_integer_quotes_and_mint_decimals() {
        // orca_whirlpools_core::quote::liquidity::test_decrease_liquidity_quote
        for (price, a, b) in [
            (18354745142194483561, "0.000000999", "0"),
            (1u128 << 64, "0.000000499", "0.000499"),
            (18539204128674405812, "0", "0.000999"),
        ] {
            let s = service(fixture(price)).await;
            let v = load(&s, &[NFT, NFT]).await.unwrap();
            assert_eq!(
                v,
                json!({"count":1,"partial":false,"rows":[{"pool":ID.to_string(),
                "mintA":A.to_string(),"mintB":B.to_string(),"liquidity":"1000000","amountA":a,"amountB":b}]})
            );
        }
    }

    #[tokio::test]
    async fn bundles_follow_bitmap_and_unknown_decimals_never_become_zero() {
        let mut records = fixture(1 << 64);
        let mut bundle = [0; 136];
        bundle[..8].copy_from_slice(&BUNDLE);
        bundle[8..40].copy_from_slice(NFT.as_ref());
        bundle[40] = 1;
        let child = records.remove(SINGLE).unwrap();
        records.insert(CHILD.into(), child);
        records.insert(BUNDLE_ID.into(), account(PROGRAMS[0].0, &bundle));
        records.remove(&B.to_string());
        let v = load(&service(records).await, &[NFT]).await.unwrap();
        assert_eq!(v["count"], 1);
        assert_eq!(v["partial"], true);
        assert_eq!(v["rows"][0]["amountA"], "0.000000499");
        assert!(v["rows"][0]["amountB"].is_null());
    }

    #[tokio::test]
    async fn empty_coverage_limits_and_provider_faults_are_distinct() {
        let s = service(BTreeMap::new()).await;
        assert_eq!(
            load(&s, &[]).await.unwrap(),
            json!({"count":0,"rows":[],"partial":false})
        );
        let nft = (1..=49)
            .map(|i| Pubkey::new_from_array([i; 32]))
            .collect::<Vec<_>>();
        let v = load(&s, &nft).await.unwrap();
        assert_eq!(v["partial"], true);
        let mut records = fixture(1 << 64);
        records.get_mut(SINGLE).unwrap()["owner"] = json!(SPL.to_string());
        assert!(load(&service(records).await, &[NFT]).await.is_err());
    }

    #[test]
    fn reject_unbound_mints_wrong_deployment_and_malformed_accounts() {
        let (program, _) = PROGRAMS[0];
        let good = pos_bytes();
        assert!(position(&account(program, &good), B, program).is_none());
        assert!(position(&account(program, &good[..90]), NFT, program).is_none());
        let mut bad = good;
        bad[92..96].copy_from_slice(&(-10i32).to_le_bytes());
        assert!(position(&account(program, &bad), NFT, program).is_none());
        let mut pool_data = whirlpool(1 << 64);
        assert!(pool(&account(program, &pool_data), A, program).is_none());
        assert!(pool(&account(PROGRAMS[1].0, &pool_data), ID, PROGRAMS[1].0).is_none());
        pool_data[41] = 0;
        assert!(pool(&account(program, &pool_data), ID, program).is_none());
        assert!(pool(&account(program, &whirlpool(0)), ID, program).is_none());
        let mut mint = [0; 166];
        mint[45] = 1;
        mint[165] = 2;
        assert!(decimals(&account(TOKEN_2022, &mint)).is_none());
        assert!(decimals(&account(SPL, &mint)).is_none());
        assert!(decimals(&account(SPL, &[])).is_none());
        let immutable = pubkey!("6LdmNS8p3qLYrGcPeYby6zHRvZPq7cYDZTiBXCC3FNDs");
        assert_eq!(
            pda(PROGRAMS[1].0, &[b"position", immutable.as_ref()])
                .unwrap()
                .to_string(),
            "28nFQJH8FHYxUvXc5orSZzcjmzWoByvzfBwi75Ep3f9u"
        );
    }
}
