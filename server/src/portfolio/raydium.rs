//! Raydium CLMM wallet LP positions with token amounts. RPC data only, no prose.
//!
//! Sources (layout and math mirror the official program and SDK):
//! - PDA seeds `["position", nft_mint]`, PersonalPositionState layout:
//!   https://github.com/raydium-io/raydium-clmm/blob/master/programs/amm/src/states/personal_position.rs
//! - PoolState layout (mint_0/1 @73/105, decimals @233/234, sqrt_price_x64 @253):
//!   https://github.com/raydium-io/raydium-clmm/blob/master/programs/amm/src/states/pool.rs
//!   https://github.com/raydium-io/raydium-sdk-V2/blob/master/src/raydium/clmm/layout.ts
//! - Tick -> sqrt price Q64.64:
//!   https://github.com/raydium-io/raydium-clmm/blob/master/programs/amm/src/libraries/tick_math.rs
//! - Amounts from liquidity (SDK `LiquidityMathUtil.getAmountsForLiquidity`, roundUp=false):
//!   https://github.com/raydium-io/raydium-clmm/blob/master/programs/amm/src/libraries/liquidity_math.rs
//!   https://github.com/raydium-io/raydium-sdk-V2/blob/master/src/raydium/clmm/libraries/liquidityMath.ts
//! - Discriminators = sha256("account:<Name>")[..8] (Anchor).
use crate::{Failure, Result, Services};
use base64::{engine::general_purpose::STANDARD, Engine};
use num_bigint::BigUint;
use serde_json::{json, Value};
use solana_pubkey::{pubkey, Pubkey};

pub(crate) const PROGRAM: Pubkey = pubkey!("CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK");
const MAX_MINTS: usize = 48;
const POSITION_DISC: [u8; 8] = [70, 111, 150, 126, 230, 15, 25, 117];
const POOL_DISC: [u8; 8] = [247, 237, 227, 245, 215, 195, 222, 70];
const POSITION_LEN: usize = 281;
const POOL_LEN: usize = 1544;
const MIN_SQRT_PRICE_X64: u128 = 4_295_048_016;
const MAX_SQRT_PRICE_X64: u128 = 79_226_673_521_066_979_257_578_248_091;
const MIN_TICK: i32 = -443636;
const MAX_TICK: i32 = 443636;

#[derive(Debug, PartialEq)]
struct Position {
    pool: Pubkey,
    tick_lower: i32,
    tick_upper: i32,
    liquidity: u128,
}

#[derive(Debug, PartialEq)]
struct Pool {
    mint_a: Pubkey,
    mint_b: Pubkey,
    decimals_a: u8,
    decimals_b: u8,
    sqrt_price_x64: u128,
}

fn position_pda(mint: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[b"position", mint.as_ref()], &PROGRAM)
}

fn key(d: &[u8], at: usize) -> Pubkey {
    Pubkey::new_from_array(d[at..at + 32].try_into().unwrap())
}
fn u128_at(d: &[u8], at: usize) -> u128 {
    u128::from_le_bytes(d[at..at + 16].try_into().unwrap())
}
fn i32_at(d: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(d[at..at + 4].try_into().unwrap())
}

/// `Ok(None)`: no account / not program-owned (not a CLMM position).
/// `Err`: malformed RPC account or program data.
fn account_data(row: &Value) -> std::result::Result<Option<Vec<u8>>, ()> {
    if row.is_null() {
        return Ok(None);
    }
    let owner = row["owner"]
        .as_str()
        .ok_or(())?
        .parse::<Pubkey>()
        .map_err(|_| ())?;
    if owner != PROGRAM {
        return Ok(None);
    }
    let data = &row["data"];
    if row["executable"] != false || data[1] != "base64" {
        return Err(());
    }
    let raw = data[0].as_str().ok_or(())?;
    STANDARD.decode(raw).map(Some).map_err(|_| ())
}

fn parse_position(d: &[u8], mint: &Pubkey, bump: u8) -> Option<Position> {
    if d.len() != POSITION_LEN
        || d[..8] != POSITION_DISC
        || d[8] != bump
        || key(d, 9) != *mint
        || key(d, 41) == Pubkey::default()
    {
        return None;
    }
    Some(Position {
        pool: key(d, 41),
        tick_lower: i32_at(d, 73),
        tick_upper: i32_at(d, 77),
        liquidity: u128_at(d, 81),
    })
}

fn parse_pool(d: &[u8]) -> Option<Pool> {
    if d.len() != POOL_LEN || d[..8] != POOL_DISC {
        return None;
    }
    let pool = Pool {
        mint_a: key(d, 73),
        mint_b: key(d, 105),
        decimals_a: d[233],
        decimals_b: d[234],
        sqrt_price_x64: u128_at(d, 253),
    };
    (pool.mint_a != pool.mint_b
        && pool.mint_a != Pubkey::default()
        && pool.mint_b != Pubkey::default()
        && pool.decimals_a <= 18
        && pool.decimals_b <= 18
        && (MIN_SQRT_PRICE_X64..MAX_SQRT_PRICE_X64).contains(&pool.sqrt_price_x64))
    .then_some(pool)
}

/// Raydium `tick_math::get_sqrt_price_at_tick`, bit-exact.
fn sqrt_price_at_tick(tick: i32) -> Option<u128> {
    if !(MIN_TICK..=MAX_TICK).contains(&tick) {
        return None;
    }
    const STEPS: [(u32, u128); 18] = [
        (0x2, 0xfff97272373d4000),
        (0x4, 0xfff2e50f5f657000),
        (0x8, 0xffe5caca7e10f000),
        (0x10, 0xffcb9843d60f7000),
        (0x20, 0xff973b41fa98e800),
        (0x40, 0xff2ea16466c9b000),
        (0x80, 0xfe5dee046a9a3800),
        (0x100, 0xfcbe86c7900bb000),
        (0x200, 0xf987a7253ac65800),
        (0x400, 0xf3392b0822bb6000),
        (0x800, 0xe7159475a2caf000),
        (0x1000, 0xd097f3bdfd2f2000),
        (0x2000, 0xa9f746462d9f8000),
        (0x4000, 0x70d869a156f31c00),
        (0x8000, 0x31be135f97ed3200),
        (0x10000, 0x9aa508b5b85a500),
        (0x20000, 0x5d6af8dedc582c),
        (0x40000, 0x2216e584f5fa),
    ];
    let abs = tick.unsigned_abs();
    let mut ratio: u128 = if abs & 1 != 0 {
        0xfffcb933bd6fb800
    } else {
        1 << 64
    };
    for (bit, k) in STEPS {
        if abs & bit != 0 {
            ratio = ratio.checked_mul(k)? >> 64;
        }
    }
    if tick > 0 {
        ratio = u128::MAX / ratio;
    }
    Some(ratio)
}

/// SDK `getAmountsFromLiquidity(current, a, b, liquidity, roundUp=false)`.
fn amounts(current: u128, lower: u128, upper: u128, liquidity: u128) -> (BigUint, BigUint) {
    let (a, b) = if lower > upper {
        (upper, lower)
    } else {
        (lower, upper)
    };
    let l = BigUint::from(liquidity);
    let amount_0 = |lo: u128, hi: u128| ((&l << 64u32) * BigUint::from(hi - lo) / hi) / lo;
    let amount_1 = |lo: u128, hi: u128| (&l * BigUint::from(hi - lo)) >> 64u32;
    let zero = BigUint::default();
    if current <= a {
        (amount_0(a, b), zero)
    } else if current < b {
        (amount_0(current, b), amount_1(a, current))
    } else {
        (zero, amount_1(a, b))
    }
}

fn ui(raw: &BigUint, decimals: u8) -> String {
    let digits = raw.to_string();
    let d = decimals as usize;
    if d == 0 {
        return digits;
    }
    let padded = format!("{digits:0>width$}", width = d + 1);
    let (whole, frac) = padded.split_at(padded.len() - d);
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        whole.to_string()
    } else {
        format!("{whole}.{frac}")
    }
}

fn value_rows(result: &Value, expected: usize, minimum_slot: u64) -> Result<(u64, &[Value])> {
    let slot = result["context"]["slot"]
        .as_u64()
        .filter(|n| *n >= minimum_slot)
        .ok_or(Failure::Provider)?;
    let rows = result["value"]
        .as_array()
        .filter(|v| v.len() == expected)
        .ok_or(Failure::Provider)?;
    Ok((slot, rows))
}

fn row(position: &Position, pool_key: &Pubkey, pool: &Pool) -> (Value, bool) {
    let (amount_a, amount_b) = match (
        sqrt_price_at_tick(position.tick_lower),
        sqrt_price_at_tick(position.tick_upper),
    ) {
        (Some(lo), Some(hi)) if position.tick_lower < position.tick_upper => {
            let (a, b) = amounts(pool.sqrt_price_x64, lo, hi, position.liquidity);
            if a.bits() > 64 || b.bits() > 64 {
                (Value::Null, Value::Null)
            } else {
                (
                    Value::from(ui(&a, pool.decimals_a)),
                    Value::from(ui(&b, pool.decimals_b)),
                )
            }
        }
        _ => (Value::Null, Value::Null),
    };
    let ok = !amount_a.is_null();
    (
        json!({
            "pool": pool_key.to_string(),
            "mintA": pool.mint_a.to_string(),
            "mintB": pool.mint_b.to_string(),
            "amountA": amount_a,
            "amountB": amount_b,
            "liquidity": position.liquidity.to_string(),
        }),
        ok,
    )
}

/// `mints`: verified wallet-held NFT mints (amount 1, decimals 0). At most 2 RPC calls.
pub(crate) async fn load(s: &Services, mints: &[Pubkey]) -> Result<Value> {
    let mut unique: Vec<Pubkey> = Vec::with_capacity(mints.len());
    for m in mints {
        if !unique.contains(m) {
            unique.push(*m);
        }
    }
    if unique.len() > MAX_MINTS {
        return Err(Failure::Invalid);
    }
    if unique.is_empty() {
        return Ok(json!({"count":0,"rows":[],"partial":false}));
    }
    let pdas: Vec<(Pubkey, u8)> = unique.iter().map(position_pda).collect();
    let keys: Vec<String> = pdas.iter().map(|(k, _)| k.to_string()).collect();
    let mut opts = json!({"encoding":"base64","commitment":"confirmed"});
    let result = s.rpc("getMultipleAccounts", json!([keys, opts])).await?;
    let (slot, accounts) = value_rows(&result, keys.len(), 0)?;
    let mut partial = false;
    let mut positions = vec![];
    for ((row, mint), (_, bump)) in accounts.iter().zip(&unique).zip(&pdas) {
        match account_data(row) {
            Ok(None) => {}
            Ok(Some(d)) => match parse_position(&d, mint, *bump) {
                Some(p) => positions.push(p),
                None => partial = true,
            },
            Err(()) => partial = true,
        }
    }
    if positions.is_empty() {
        return Ok(json!({"count":0,"rows":[],"partial":partial}));
    }
    let mut pool_keys: Vec<Pubkey> = vec![];
    for p in &positions {
        if !pool_keys.contains(&p.pool) {
            pool_keys.push(p.pool);
        }
    }
    let keys: Vec<String> = pool_keys.iter().map(Pubkey::to_string).collect();
    opts["minContextSlot"] = json!(slot);
    let result = s.rpc("getMultipleAccounts", json!([keys, opts])).await?;
    let (_, accounts) = value_rows(&result, keys.len(), slot)?;
    let pools: Vec<Option<Pool>> = accounts
        .iter()
        .map(|r| account_data(r).ok().flatten().and_then(|d| parse_pool(&d)))
        .collect();
    let mut rows = vec![];
    for p in &positions {
        let i = pool_keys.iter().position(|k| *k == p.pool).unwrap();
        match &pools[i] {
            Some(pool) => {
                let (r, ok) = row(p, &pool_keys[i], pool);
                partial |= !ok;
                rows.push(r);
            }
            None => partial = true,
        }
    }
    Ok(json!({"count":rows.len(),"rows":rows,"partial":partial}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};

    #[test]
    fn tick_math_matches_raydium_bounds_and_curve() {
        // Raydium tick_math MIN/MAX_SQRT_PRICE_X64.
        assert_eq!(sqrt_price_at_tick(MIN_TICK), Some(4295048016));
        assert_eq!(
            sqrt_price_at_tick(MAX_TICK),
            Some(79226673521066979257578248091)
        );
        assert_eq!(sqrt_price_at_tick(0), Some(1 << 64));
        assert_eq!(sqrt_price_at_tick(MAX_TICK + 1), None);
        assert_eq!(sqrt_price_at_tick(MIN_TICK - 1), None);
        for t in [-400000, -77777, -1, 1, 2, 5, 100, 12345, 300000] {
            let got = sqrt_price_at_tick(t).unwrap() as f64;
            let want = 1.0001f64.powf(t as f64 / 2.0) * 2f64.powi(64);
            assert!(((got - want) / want).abs() < 1e-9, "tick {t}");
        }
    }

    #[test]
    fn amounts_follow_sdk_branches_and_floor() {
        let q = 1u128 << 64;
        let lo = sqrt_price_at_tick(-100).unwrap();
        let hi = sqrt_price_at_tick(100).unwrap();
        let l = 1_000_000_000_000u128;
        // Below range: token A only.
        let (a, b) = amounts(lo - 1, lo, hi, l);
        assert!(a > BigUint::default() && b == BigUint::default());
        // Above range: token B only, floor(L*(hi-lo)/2^64).
        let (a, b) = amounts(hi, lo, hi, l);
        assert_eq!(a, BigUint::default());
        assert_eq!(b, (BigUint::from(l) * BigUint::from(hi - lo)) >> 64u32);
        // In range at price 1: symmetric up to floor.
        let (a, b) = amounts(q, lo, hi, l);
        let want_a = ((BigUint::from(l) << 64u32) * BigUint::from(hi - q) / hi) / q;
        assert_eq!(a, want_a);
        assert_eq!(b, (BigUint::from(l) * BigUint::from(q - lo)) >> 64u32);
        // Swapped bounds are sorted like the SDK.
        assert_eq!(amounts(q, hi, lo, l), amounts(q, lo, hi, l));
        assert_eq!(
            amounts(q, lo, hi, 0),
            (BigUint::default(), BigUint::default())
        );
    }

    #[test]
    fn ui_amounts_are_exact() {
        assert_eq!(ui(&BigUint::from(0u8), 6), "0");
        assert_eq!(ui(&BigUint::from(1u8), 9), "0.000000001");
        assert_eq!(ui(&BigUint::from(1_500_000u32), 6), "1.5");
        assert_eq!(ui(&BigUint::from(12_000_000u32), 6), "12");
        assert_eq!(ui(&BigUint::from(42u8), 0), "42");
        assert_eq!(ui(&BigUint::from(u64::MAX), 18), "18.446744073709551615");
    }

    fn position_bytes(
        mint: &Pubkey,
        bump: u8,
        pool: &Pubkey,
        lo: i32,
        hi: i32,
        l: u128,
    ) -> Vec<u8> {
        let mut d = vec![0u8; 281];
        d[..8].copy_from_slice(&POSITION_DISC);
        d[8] = bump;
        d[9..41].copy_from_slice(mint.as_ref());
        d[41..73].copy_from_slice(pool.as_ref());
        d[73..77].copy_from_slice(&lo.to_le_bytes());
        d[77..81].copy_from_slice(&hi.to_le_bytes());
        d[81..97].copy_from_slice(&l.to_le_bytes());
        d
    }

    fn pool_bytes(a: &Pubkey, b: &Pubkey, da: u8, db: u8, sqrt: u128) -> Vec<u8> {
        let mut d = vec![0u8; 1544];
        d[..8].copy_from_slice(&POOL_DISC);
        d[73..105].copy_from_slice(a.as_ref());
        d[105..137].copy_from_slice(b.as_ref());
        d[233] = da;
        d[234] = db;
        d[253..269].copy_from_slice(&sqrt.to_le_bytes());
        d
    }

    fn acct(owner: &Pubkey, d: &[u8]) -> Value {
        json!({"owner":owner.to_string(),"executable":false,"lamports":1,"data":[STANDARD.encode(d),"base64"]})
    }

    #[test]
    fn validates_position_and_pool_layouts() {
        let mint = Pubkey::new_unique();
        let pool = Pubkey::new_unique();
        let (_, bump) = position_pda(&mint);
        let d = position_bytes(&mint, bump, &pool, -10, 10, 7);
        assert_eq!(
            parse_position(&d, &mint, bump),
            Some(Position {
                pool,
                tick_lower: -10,
                tick_upper: 10,
                liquidity: 7
            })
        );
        assert_eq!(parse_position(&d, &Pubkey::new_unique(), bump), None);
        assert_eq!(parse_position(&d, &mint, bump.wrapping_add(1)), None);
        assert_eq!(parse_position(&d[..96], &mint, bump), None);
        let mut bad = d.clone();
        bad[0] ^= 1;
        assert_eq!(parse_position(&bad, &mint, bump), None);
        let (a, b) = (Pubkey::new_unique(), Pubkey::new_unique());
        assert!(parse_pool(&pool_bytes(&a, &b, 6, 9, 1 << 64)).is_some());
        assert!(parse_pool(&pool_bytes(&a, &a, 6, 9, 1 << 64)).is_none());
        assert!(parse_pool(&pool_bytes(&a, &b, 6, 9, 0)).is_none());
        assert!(parse_pool(&pool_bytes(&a, &b, 6, 9, 1 << 64)[..272]).is_none());
        // Foreign-owned or missing accounts are not positions.
        assert_eq!(account_data(&Value::Null), Ok(None));
        assert_eq!(account_data(&acct(&Pubkey::new_unique(), &d)), Ok(None));
        assert_eq!(account_data(&acct(&PROGRAM, &d)), Ok(Some(d)));
        assert!(account_data(&json!({"owner":PROGRAM.to_string(),"data":["!","base64"]})).is_err());
    }

    #[test]
    fn incomplete_invalid_or_stale_rpc_data_cannot_supply_a_balance() {
        let valid = json!({"context":{"slot":12},"value":[null]});
        assert_eq!(value_rows(&valid, 1, 12).unwrap().0, 12);
        assert!(value_rows(&valid, 1, 13).is_err());
        assert!(value_rows(&valid, 2, 12).is_err());
        assert!(value_rows(&json!({"value":[]}), 0, 0).is_err());
        assert!(account_data(&json!({})).is_err());
        assert!(account_data(&json!({"owner":"bad"})).is_err());
        let mut executable = acct(&PROGRAM, &[0; POSITION_LEN]);
        executable["executable"] = json!(true);
        assert!(account_data(&executable).is_err());
        let mint = Pubkey::new_unique();
        let pool = Pubkey::new_unique();
        let (_, bump) = position_pda(&mint);
        let raw = position_bytes(&mint, bump, &pool, -100, 100, u128::MAX);
        assert!(parse_position(&raw[..280], &mint, bump).is_none());
        assert!(parse_position(
            &position_bytes(&mint, bump, &Pubkey::default(), 0, 1, 1),
            &mint,
            bump
        )
        .is_none());
        let other = Pubkey::new_unique();
        let data = pool_bytes(&mint, &other, 6, 9, 1 << 64);
        assert!(parse_pool(&data[..1543]).is_none());
        for price in [MIN_SQRT_PRICE_X64 - 1, MAX_SQRT_PRICE_X64, u128::MAX] {
            assert!(parse_pool(&pool_bytes(&mint, &other, 6, 9, price)).is_none());
        }
        for price in [MIN_SQRT_PRICE_X64, MAX_SQRT_PRICE_X64 - 1] {
            assert!(parse_pool(&pool_bytes(&mint, &other, 6, 9, price)).is_some());
        }
        assert!(parse_pool(&pool_bytes(&mint, &Pubkey::default(), 6, 9, 1 << 64)).is_none());
        let position = parse_position(&raw, &mint, bump).unwrap();
        let (r, valid) = row(&position, &pool, &parse_pool(&data).unwrap());
        assert!(!valid && r["amountA"].is_null() && r["amountB"].is_null());
    }

    #[test]
    fn pda_matches_raydium_seeds() {
        let mint = Pubkey::new_unique();
        let (pda, bump) = position_pda(&mint);
        assert_eq!(
            Pubkey::create_program_address(&[b"position", mint.as_ref(), &[bump]], &PROGRAM),
            Ok(pda)
        );
    }

    #[tokio::test]
    async fn load_reads_positions_and_pools_in_two_calls() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex,
        };
        let held = Pubkey::new_unique(); // valid position, in range
        let broken = Pubkey::new_unique(); // program-owned, wrong discriminator
        let other = Pubkey::new_unique(); // unrelated NFT
        let orphan = Pubkey::new_unique(); // position whose pool is missing
        let pool = Pubkey::new_unique();
        let gone = Pubkey::new_unique();
        let (ma, mb) = (Pubkey::new_unique(), Pubkey::new_unique());
        let mut accounts = std::collections::HashMap::new();
        let (pda, bump) = position_pda(&held);
        accounts.insert(
            pda.to_string(),
            acct(
                &PROGRAM,
                &position_bytes(&held, bump, &pool, -100, 100, 1_000_000_000),
            ),
        );
        let (pda, bump) = position_pda(&broken);
        let mut bad = position_bytes(&broken, bump, &pool, -100, 100, 1);
        bad[0] ^= 1;
        accounts.insert(pda.to_string(), acct(&PROGRAM, &bad));
        let (pda, bump) = position_pda(&orphan);
        accounts.insert(
            pda.to_string(),
            acct(
                &PROGRAM,
                &position_bytes(&orphan, bump, &gone, -100, 100, 1),
            ),
        );
        accounts.insert(
            pool.to_string(),
            acct(&PROGRAM, &pool_bytes(&ma, &mb, 6, 9, 1 << 64)),
        );
        let accounts = Arc::new(accounts);
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(vec![]));
        let (a, c, sn) = (accounts.clone(), calls.clone(), seen.clone());
        let router = Router::new().route(
            "/rpc",
            post(move |Json(v): Json<Value>| {
                let (a, c, sn) = (a.clone(), c.clone(), sn.clone());
                async move {
                    let call=c.fetch_add(1, Ordering::SeqCst);
                    if call==1 {
                        assert_eq!(v["params"][1]["minContextSlot"],1);
                    }
                    assert_eq!(v["method"], "getMultipleAccounts");
                    assert_eq!(v["params"][1]["encoding"], "base64");
                    let keys = v["params"][0].as_array().unwrap().clone();
                    sn.lock().unwrap().push(keys.len());
                    let value: Vec<Value> = keys
                        .iter()
                        .map(|k| a.get(k.as_str().unwrap()).cloned().unwrap_or(Value::Null))
                        .collect();
                    Json(json!({"jsonrpc":"2.0","id":1,"result":{"context":{"slot":1},"value":value}}))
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

        let out = load(&s, &[held, broken, other, orphan, held])
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(*seen.lock().unwrap(), vec![4, 2]);
        assert_eq!(out["count"], 1);
        assert_eq!(out["partial"], true);
        let r = &out["rows"][0];
        assert_eq!(r["pool"], pool.to_string());
        assert_eq!(r["mintA"], ma.to_string());
        assert_eq!(r["mintB"], mb.to_string());
        assert_eq!(r["liquidity"], "1000000000");
        let (ra, rb) = amounts(
            1 << 64,
            sqrt_price_at_tick(-100).unwrap(),
            sqrt_price_at_tick(100).unwrap(),
            1_000_000_000,
        );
        assert_eq!(r["amountA"], ui(&ra, 6));
        assert_eq!(r["amountB"], ui(&rb, 9));
        // Float check: 1e9*(1-1.0001^-50)/1e6 = 4.98727207..., /1e9 = 0.00498727207...
        assert_eq!(
            (r["amountA"].as_str(), r["amountB"].as_str()),
            (Some("4.987272"), Some("0.004987272"))
        );

        // Empty input: no RPC. Over limit: rejected before RPC.
        assert_eq!(load(&s, &[]).await.unwrap()["count"], 0);
        let many: Vec<Pubkey> = (0..49).map(|_| Pubkey::new_unique()).collect();
        assert!(matches!(load(&s, &many).await, Err(Failure::Invalid)));
        // Only unrelated NFTs: one call, no rows, not partial.
        let out = load(&s, &[other]).await.unwrap();
        assert_eq!(out, json!({"count":0,"rows":[],"partial":false}));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
