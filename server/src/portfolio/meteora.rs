//! Wallet-owned LP principal, excluding rewards, unclaimed fees and transfer fees.
//! Layouts and integer math follow https://github.com/MeteoraAg/dlmm-sdk
//! (idls/dlmm.json 0.13.1, commons/src/extensions/dynamic_position.rs)
//! and https://github.com/MeteoraAg/damm-v2-sdk (src/idl/cp_amm.json 0.2.6,
//! src/math/liquidity/{concentratedLiquidity,compoundingLiquidity}.ts).
use crate::{
    chain::{SPL, TOKEN_2022},
    upstream::{pair_result, parse, read},
    Failure, Result, Services,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use num_bigint::BigUint;
use serde_json::{json, Value};
use solana_pubkey::{pubkey, Pubkey};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio::time::{timeout_at, Instant};

const DLMM: Pubkey = pubkey!("LBUZKhRxPF3XUpBCjp4YzTKgLccjZhTSDM9YuVaPwxo");
const DAMM: Pubkey = pubkey!("cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG");
const DL_POSITION: [u8; 8] = [117, 176, 212, 199, 245, 180, 133, 182];
const DL_POOL: [u8; 8] = [33, 11, 49, 98, 181, 101, 177, 13];
const BIN_ARRAY: [u8; 8] = [92, 142, 92, 220, 5, 148, 70, 181];
const DA_POSITION: [u8; 8] = [170, 188, 143, 228, 122, 64, 247, 208];
const DA_POOL: [u8; 8] = [241, 154, 109, 4, 17, 177, 109, 188];
const MAX_POSITIONS: usize = 32;
const MAX_ACCOUNTS: usize = 100;
const BASE_SIZE: usize = 8120;
const BIN_COUNT: i64 = 70;

type Accounts = BTreeMap<Pubkey, Value>;

fn bytes<const N: usize>(data: &[u8], offset: usize) -> Option<[u8; N]> {
    data.get(offset..offset.checked_add(N)?)?.try_into().ok()
}

fn key(data: &[u8], offset: usize) -> Option<Pubkey> {
    let k = Pubkey::new_from_array(bytes(data, offset)?);
    (k != Pubkey::default()).then_some(k)
}

fn wide(data: &[u8], offset: usize) -> Option<u128> {
    Some(u128::from_le_bytes(bytes(data, offset)?))
}

fn units(data: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes(data, offset)?))
}

fn decode(account: &Value, program: Pubkey, tag: &[u8], min_size: usize) -> Option<Vec<u8>> {
    if account["owner"] != program.to_string()
        || account["executable"] != false
        || account["data"][1] != "base64"
    {
        return None;
    }
    let data = STANDARD.decode(account["data"][0].as_str()?).ok()?;
    (data.len() >= min_size && data.starts_with(tag)).then_some(data)
}

fn decimals(account: &Value) -> Option<usize> {
    let program = account["owner"].as_str()?.parse().ok()?;
    if program != SPL && program != TOKEN_2022 {
        return None;
    }
    let data = decode(account, program, &[], 82)?;
    if data.len() != 82 && (program != TOKEN_2022 || data.get(165) != Some(&1)) {
        return None;
    }
    (data[45] == 1 && data[44] <= 18).then_some(usize::from(data[44]))
}

fn array_key(pool: &Pubkey, index: i64) -> Pubkey {
    Pubkey::find_program_address(&[b"bin_array", pool.as_ref(), &index.to_le_bytes()], &DLMM).0
}

fn nft_position(mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"position", mint.as_ref()], &DAMM).0
}

struct Bins {
    index: i64,
    shares: Vec<(usize, u128)>,
}

struct Position {
    id: Pubkey,
    pool: Pubkey,
    liquidity: BigUint,
    // None for DAMM. DLMM shares are local to each bin.
    bins: Option<BTreeMap<Pubkey, Bins>>,
    locked: bool,
}

fn dl_position(row: &Value, owner: &Pubkey) -> Option<Position> {
    let id = row["pubkey"]
        .as_str()?
        .parse::<Pubkey>()
        .ok()
        .filter(|k| *k != Pubkey::default())?;
    let data = decode(&row["account"], DLMM, &DL_POSITION, BASE_SIZE)?;
    let pool = key(&data, 8)?;
    if key(&data, 40)? != *owner {
        return None;
    }
    let lo = i32::from_le_bytes(bytes(&data, 7912)?);
    let hi = i32::from_le_bytes(bytes(&data, 7916)?);
    let width = i64::from(hi) - i64::from(lo) + 1;
    if !(1..=1400).contains(&width)
        || data.len() < BASE_SIZE + (width as usize).saturating_sub(70) * 112
    {
        return None;
    }
    let mut liquidity = BigUint::default();
    let mut groups = BTreeMap::<i64, Bins>::new();
    for (i, bin_id) in (lo..=hi).enumerate() {
        let offset = if i < 70 {
            72 + 16 * i
        } else {
            BASE_SIZE + (i - 70) * 112
        };
        let share = wide(&data, offset)?;
        if share == 0 {
            continue;
        }
        let index = i64::from(bin_id).div_euclid(BIN_COUNT);
        let slot = i64::from(bin_id).rem_euclid(BIN_COUNT) as usize;
        groups
            .entry(index)
            .or_insert_with(|| Bins {
                index,
                shares: vec![],
            })
            .shares
            .push((slot, share));
        liquidity += share;
    }
    let bins = groups
        .into_iter()
        .map(|(index, group)| (array_key(&pool, index), group))
        .collect();
    Some(Position {
        id,
        pool,
        liquidity,
        bins: Some(bins),
        locked: units(&data, 7992)? != 0,
    })
}

fn da_position(row: &Value, mint: &Pubkey) -> Option<Position> {
    let data = decode(row, DAMM, &DA_POSITION, 408)?;
    if key(&data, 40)? != *mint {
        return None;
    }
    let vested = wide(&data, 168)?;
    let permanent = wide(&data, 184)?;
    let liq = wide(&data, 152)?
        .checked_add(vested)?
        .checked_add(permanent)?;
    Some(Position {
        id: nft_position(mint),
        pool: key(&data, 8)?,
        liquidity: liq.into(),
        bins: None,
        locked: vested != 0 || permanent != 0,
    })
}

fn dl_amounts(
    pool: Pubkey,
    bins: &BTreeMap<Pubkey, Bins>,
    accounts: &Accounts,
) -> Option<[BigUint; 2]> {
    let mut amounts = [BigUint::default(), BigUint::default()];
    for (address, group) in bins {
        let data = decode(accounts.get(address)?, DLMM, &BIN_ARRAY, 56 + 144 * 70)?;
        if i64::from_le_bytes(bytes(&data, 8)?) != group.index || key(&data, 24)? != pool {
            return None;
        }
        for &(slot, share) in &group.shares {
            let at = 56 + slot * 144;
            let supply = wide(&data, at + 32)?;
            if share > supply || supply == 0 {
                return None;
            }
            for (i, amount) in amounts.iter_mut().enumerate() {
                *amount += BigUint::from(share) * units(&data, at + i * 8)? / supply;
            }
        }
    }
    Some(amounts)
}

fn da_amounts(pool: &[u8], liq: &BigUint) -> Option<[BigUint; 2]> {
    let total = wide(pool, 360)?;
    if total == 0 || *liq > BigUint::from(total) {
        return None;
    }
    match *pool.get(484)? {
        0 | 1 => {
            let (lo, hi, now) = (wide(pool, 424)?, wide(pool, 440)?, wide(pool, 456)?);
            if now == 0 || lo >= hi || !(lo..=hi).contains(&now) {
                return None;
            }
            Some([
                liq * (hi - now) / (BigUint::from(now) * hi),
                (liq * (now - lo)) >> 128usize,
            ])
        }
        2 if pool.get(696) == Some(&1) => Some([
            liq * units(pool, 680)? / total,
            liq * units(pool, 688)? / total,
        ]),
        _ => None,
    }
}

struct Holding {
    mints: [Pubkey; 2],
    amounts: Option<[BigUint; 2]>,
}

fn holding(p: &Position, accounts: &Accounts) -> Option<Holding> {
    let row = accounts.get(&p.pool)?;
    let (a, b, amounts) = if let Some(bins) = &p.bins {
        let data = decode(row, DLMM, &DL_POOL, 904)?;
        (
            key(&data, 88)?,
            key(&data, 120)?,
            dl_amounts(p.pool, bins, accounts),
        )
    } else {
        let data = decode(row, DAMM, &DA_POOL, 1112)?;
        (
            key(&data, 168)?,
            key(&data, 200)?,
            da_amounts(&data, &p.liquidity),
        )
    };
    (a != b).then_some(Holding {
        mints: [a, b],
        amounts: amounts.filter(|v| v.iter().all(|n| n.bits() <= 64)),
    })
}

fn multiple(keys: impl IntoIterator<Item = Pubkey>, slot: u64) -> Value {
    let ids = keys.into_iter().map(|k| k.to_string()).collect::<Vec<_>>();
    json!([ids,{"encoding":"base64","commitment":"confirmed","minContextSlot":slot}])
}

fn at_slot<'a>(reply: &'a Value, slot: &mut u64) -> Option<&'a Vec<Value>> {
    let rows = reply["value"].as_array()?;
    *slot = (*slot).max(reply["context"]["slot"].as_u64()?);
    Some(rows)
}

async fn positions(
    s: &Services,
    owner: &Pubkey,
    mints: &[Pubkey],
) -> Result<(Vec<Position>, bool, u64)> {
    let mut slot = 0;
    let query = json!([DLMM.to_string(),{"encoding":"base64","commitment":"confirmed","withContext":true,
        "filters":[{"memcmp":{"offset":0,"bytes":"LgkNAEYaVX3"}},{"memcmp":{"offset":40,"bytes":owner.to_string()}}]}]);
    let mut partial = mints.len() > 48;
    let mints = &mints[..mints.len().min(48)];
    // The program scan and NFT PDAs share a single HTTP slot. A disabled
    // getProgramAccounts must not suppress valid DAMM positions.
    let response;
    let (dl, da) = if mints.is_empty() {
        response = s.rpc("getProgramAccounts", query).await?;
        (at_slot(&response, &mut slot), None)
    } else {
        let request = json!([
            {"jsonrpc":"2.0","id":1,"method":"getProgramAccounts","params":query},
            {"jsonrpc":"2.0","id":2,"method":"getMultipleAccounts","params":multiple(mints.iter().map(nft_position),0)}
        ]);
        response = parse(&read(s.http.post(&s.rpc_url).json(&request), 2_097_152).await?)?;
        let dl = pair_result(&response, 1)
            .ok()
            .and_then(|v| at_slot(v, &mut slot));
        let da = pair_result(&response, 2)
            .ok()
            .and_then(|v| at_slot(v, &mut slot))
            .filter(|v| v.len() == mints.len());
        partial |= da.is_none();
        (dl, da)
    };
    if dl.is_none() && da.is_none() {
        return Err(Failure::Provider);
    }
    partial |= dl.is_none();
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    let positions = dl
        .into_iter()
        .flatten()
        .map(|row| dl_position(row, owner))
        .chain(
            da.into_iter()
                .flatten()
                .zip(mints)
                .filter(|(row, _)| !row.is_null())
                .map(|(row, mint)| da_position(row, mint)),
        );
    for position in positions {
        let Some(p) = position else {
            partial = true;
            continue;
        };
        if !seen.insert(p.id) {
            return Err(Failure::Provider);
        }
        if out.len() == MAX_POSITIONS {
            partial = true;
            break;
        }
        out.push(p);
    }
    if partial && out.is_empty() {
        return Err(Failure::Provider);
    }
    Ok((out, partial, slot))
}

async fn fetch(s: &Services, keys: BTreeSet<Pubkey>, slot: &mut u64) -> Result<Accounts> {
    if keys.is_empty() {
        return Ok(Accounts::new());
    }
    let resp = s
        .rpc("getMultipleAccounts", multiple(keys.iter().copied(), *slot))
        .await?;
    *slot = resp["context"]["slot"]
        .as_u64()
        .filter(|n| *n >= *slot)
        .ok_or(Failure::Provider)?;
    let values = resp["value"]
        .as_array()
        .filter(|v| v.len() == keys.len())
        .ok_or(Failure::Provider)?;
    Ok(keys.into_iter().zip(values.iter().cloned()).collect())
}

pub(crate) async fn load(
    s: &Services,
    owner: &Pubkey,
    mints: &[Pubkey],
    budget: Duration,
) -> Result<Value> {
    // Both pricing reads share what remains after discovery. Preserve verified
    // position identities even if the pool or the mint RPC stalls.
    let deadline = Instant::now() + budget.saturating_sub(Duration::from_millis(150));
    let (positions, mut partial, mut slot) = positions(s, owner, mints).await?;
    let mut keys = positions.iter().map(|p| p.pool).collect::<BTreeSet<_>>();
    for p in &positions {
        if let Some(bins) = &p.bins {
            for id in bins.keys() {
                if keys.len() >= MAX_ACCOUNTS {
                    break;
                }
                keys.insert(*id);
            }
        }
    }
    let pools = timeout_at(deadline, fetch(s, keys, &mut slot))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let holdings = positions
        .iter()
        .map(|p| holding(p, &pools))
        .collect::<Vec<_>>();
    let mint_keys = holdings.iter().flatten().flat_map(|h| h.mints).collect();
    let tokens = timeout_at(deadline, fetch(s, mint_keys, &mut slot))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let mut rows = Vec::new();
    for (p, h) in positions.into_iter().zip(holdings) {
        let mint = |i: usize| h.as_ref().map(|v| v.mints[i].to_string());
        let amount = |i: usize| {
            let item = h.as_ref()?;
            let places = decimals(tokens.get(&item.mints[i])?)?;
            let raw = &item.amounts.as_ref()?[i];
            Some(
                crate::prices::decimal(raw, places)
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_string(),
            )
        };
        let (a, b) = (amount(0), amount(1));
        partial |= a.is_none() || b.is_none();
        rows.push(
            json!({"pool":p.pool.to_string(),"position":p.id.to_string(),
            "product":if p.bins.is_some() {"DLMM"} else {"DAMM v2"},
            "mintA":mint(0),"mintB":mint(1),"amountA":a,"amountB":b,
            "liquidity":p.liquidity.to_string(),"hasLockRecord":p.locked}),
        );
    }
    Ok(json!({"count":rows.len(),"rows":rows,"partial":partial}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;
    use axum::{routing::post, Json, Router};

    const OWNER: Pubkey = Pubkey::new_from_array([1; 32]);
    const POOL: Pubkey = Pubkey::new_from_array([2; 32]);
    const MINT: Pubkey = Pubkey::new_from_array([3; 32]);
    const MINT_B: Pubkey = Pubkey::new_from_array([4; 32]);
    const NFT: Pubkey = Pubkey::new_from_array([5; 32]);

    fn account(program: Pubkey, data: &[u8]) -> Value {
        json!({"executable":false,"owner":program.to_string(),"data":[STANDARD.encode(data),"base64"]})
    }

    fn extended() -> Vec<u8> {
        let mut data = vec![0; BASE_SIZE + 112];
        data[..8].copy_from_slice(&DL_POSITION);
        data[8..40].copy_from_slice(POOL.as_ref());
        data[40..72].copy_from_slice(OWNER.as_ref());
        data[7912..7916].copy_from_slice(&(-1i32).to_le_bytes());
        data[7916..7920].copy_from_slice(&69i32.to_le_bytes());
        data[72..88].copy_from_slice(&(1u128 << 120).to_le_bytes());
        data[BASE_SIZE..BASE_SIZE + 16].copy_from_slice(&1u128.to_le_bytes());
        data
    }

    fn dl_row(data: &[u8]) -> Value {
        json!({"pubkey":NFT.to_string(),"account":account(DLMM,data)})
    }

    fn bins(index: i64, pool: Pubkey) -> Value {
        let mut data = vec![0; 10136];
        data[..8].copy_from_slice(&BIN_ARRAY);
        data[8..16].copy_from_slice(&index.to_le_bytes());
        data[24..56].copy_from_slice(pool.as_ref());
        let at = 56 + 69 * 144;
        let supply = if index == -1 { 1u128 << 121 } else { 2 };
        data[at..at + 8].copy_from_slice(&13u64.to_le_bytes());
        data[at + 8..at + 16].copy_from_slice(&1001u64.to_le_bytes());
        data[at + 32..at + 48].copy_from_slice(&supply.to_le_bytes());
        account(DLMM, &data)
    }

    #[test]
    fn extended_bins_check_owner_signed_indexes_and_floor_each_share() {
        let mut data = extended();
        let valid = dl_row(&data);
        assert!(dl_position(&valid, &NFT).is_none());
        let pos = dl_position(&valid, &OWNER).unwrap();
        let groups = pos.bins.unwrap();
        let a = array_key(&POOL, -1);
        let b = array_key(&POOL, 0);
        let mut accounts = Accounts::from([(a, bins(-1, POOL)), (b, bins(0, POOL))]);
        assert_eq!(
            dl_amounts(POOL, &groups, &accounts),
            Some([12u64.into(), 1000u64.into()])
        );
        accounts.insert(a, bins(0, POOL));
        assert!(dl_amounts(POOL, &groups, &accounts).is_none());
        accounts.insert(a, bins(-1, NFT));
        assert!(dl_amounts(POOL, &groups, &accounts).is_none());
        accounts.remove(&a);
        assert!(dl_amounts(POOL, &groups, &accounts).is_none());
        assert!(dl_position(&dl_row(&data[..BASE_SIZE]), &OWNER).is_none());
        data[7916..7920].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(dl_position(&dl_row(&data), &OWNER).is_none());
        data[7916..7920].copy_from_slice(&0i32.to_le_bytes());
        data[0] ^= 1;
        assert!(dl_position(&dl_row(&data), &OWNER).is_none());
    }

    fn da_row() -> Value {
        let mut data = vec![0; 408];
        data[..8].copy_from_slice(&DA_POSITION);
        data[8..40].copy_from_slice(POOL.as_ref());
        data[40..72].copy_from_slice(NFT.as_ref());
        data[152] = 2;
        data[168] = 1;
        data[184] = 1;
        account(DAMM, &data)
    }

    fn da_pool() -> Vec<u8> {
        let mut data = vec![0; 1112];
        data[..8].copy_from_slice(&DA_POOL);
        data[168..200].copy_from_slice(MINT.as_ref());
        data[200..232].copy_from_slice(MINT_B.as_ref());
        data[360] = 8;
        data[484] = 2;
        data[696] = 1;
        data[680..688].copy_from_slice(&20001u64.to_le_bytes());
        data[688..696].copy_from_slice(&334u64.to_le_bytes());
        data
    }

    #[test]
    fn sdk_fixture_negative_bin_and_pool_mints() {
        // Numeric sample from MeteoraAg/dlmm-sdk commons/tests/fixtures/
        // 9t3EyC9FweyL7PBWvKz3mrXg8B9fwFc9SK3QxM4ENqhd, bin_array_1.bin and lb_pair.bin.
        let pool = pubkey!("9t3EyC9FweyL7PBWvKz3mrXg8B9fwFc9SK3QxM4ENqhd");
        let a = pubkey!("BBZU4HYvY4qMGE5MbWsVxGweGBZJqGRsgH8tAEAKusNk");
        let b = pubkey!("31iVdsS8fkURXg737XQwYhXVAuGv2vNYHjyDiURStkaU");
        let mut pair = vec![0; 904];
        pair[..8].copy_from_slice(&DL_POOL);
        pair[88..120].copy_from_slice(a.as_ref());
        pair[120..152].copy_from_slice(b.as_ref());
        let mut bin = vec![0; 10136];
        bin[..8].copy_from_slice(&BIN_ARRAY);
        bin[8..16].copy_from_slice(&(-1i64).to_le_bytes());
        bin[24..56].copy_from_slice(pool.as_ref());
        // Bin -30, index -1, slot 40. The position itself is synthetic.
        let supply = 119011252065836582206420549632u128;
        bin[5824..5832].copy_from_slice(&6451612902u64.to_le_bytes());
        bin[5848..5864].copy_from_slice(&supply.to_le_bytes());
        let mut data = vec![0; BASE_SIZE];
        data[..8].copy_from_slice(&DL_POSITION);
        data[8..40].copy_from_slice(pool.as_ref());
        data[40..72].copy_from_slice(OWNER.as_ref());
        data[72..88].copy_from_slice(&(supply / 2).to_le_bytes());
        data[7912..7916].copy_from_slice(&(-30i32).to_le_bytes());
        data[7916..7920].copy_from_slice(&39i32.to_le_bytes());
        let p = dl_position(&dl_row(&data), &OWNER).unwrap();
        let mut accounts = Accounts::from([
            (pool, account(DLMM, &pair)),
            (array_key(&pool, -1), account(DLMM, &bin)),
        ]);
        let h = holding(&p, &accounts).unwrap();
        assert_eq!(h.mints, [a, b]);
        assert_eq!(h.amounts, Some([0u64.into(), 3225806451u64.into()]));
        accounts.remove(&array_key(&pool, -1));
        assert!(holding(&p, &accounts).unwrap().amounts.is_none());
    }

    #[test]
    fn damm_uses_verified_nft_and_exact_compounding_or_concentrated_math() {
        let mut row = da_row();
        assert!(da_position(&row, &OWNER).is_none());
        let p = da_position(&row, &NFT).unwrap();
        assert!(p.locked);
        assert_eq!(p.liquidity, 4u64.into());
        row["owner"] = json!(SPL.to_string());
        assert!(da_position(&row, &NFT).is_none());
        let mut data = da_pool();
        assert_eq!(
            da_amounts(&data, &p.liquidity),
            Some([10000u64.into(), 167u64.into()])
        );
        data[696] = 0;
        assert!(da_amounts(&data, &p.liquidity).is_none());
        data[484] = 1;
        let q = 1u128 << 64;
        data[360..376].copy_from_slice(&(16 * q).to_le_bytes());
        data[424..440].copy_from_slice(&q.to_le_bytes());
        data[440..456].copy_from_slice(&(4 * q).to_le_bytes());
        data[456..472].copy_from_slice(&(2 * q).to_le_bytes());
        assert_eq!(
            da_amounts(&data, &(8 * q).into()),
            Some([2u64.into(), 8u64.into()])
        );
        assert!(da_amounts(&data, &(17 * q).into()).is_none());
        data[456..472].fill(0);
        assert!(da_amounts(&data, &p.liquidity).is_none());
    }

    fn token(places: u8) -> Value {
        let mut data = vec![0; 82];
        data[44] = places;
        data[45] = 1;
        account(SPL, &data)
    }

    #[tokio::test]
    async fn batch_rpc_preserves_valid_positions_on_partial_data() {
        let rpc = |Json(req): Json<Value>| async move {
            if req.is_array() {
                assert_eq!(
                    req[0]["params"][1]["filters"][1]["memcmp"]["bytes"],
                    OWNER.to_string()
                );
                assert_eq!(req[1]["params"][0], json!([nft_position(&NFT).to_string()]));
                return Json(json!([
                    {"jsonrpc":"2.0","id":2,"result":{"context":{"slot":9},"value":[da_row()]}},
                    {"jsonrpc":"2.0","id":1,"error":{"code":-32010}}]));
            }
            if req["method"] == "getProgramAccounts" {
                assert_eq!(req["params"][1]["withContext"], true);
                return Json(json!({"id":1,"result":{"context":{"slot":8},"value":[]}}));
            }
            let values = if req["params"][1]["minContextSlot"] == 9 {
                assert_eq!(req["params"][0], json!([POOL.to_string()]));
                vec![account(DAMM, &da_pool())]
            } else {
                assert_eq!(req["params"][1]["minContextSlot"], 10);
                assert_eq!(
                    req["params"][0],
                    json!([MINT.to_string(), MINT_B.to_string()])
                );
                vec![token(3), token(2)]
            };
            Json(json!({"id":1,"result":{"context":{"slot":10},"value":values}}))
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = Services::production(
            Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        );
        s.rpc_url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new().route("/", post(rpc));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let empty = load(&s, &OWNER, &[], Duration::from_secs(5)).await.unwrap();
        assert_eq!(empty, json!({"count":0,"rows":[],"partial":false}));
        let v = load(&s, &OWNER, &[NFT], Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(v["count"], 1);
        assert_eq!(v["partial"], true);
        assert_eq!(v["rows"][0]["amountA"], "10");
        assert_eq!(v["rows"][0]["amountB"], "1.67");
        assert_eq!(v["rows"][0]["product"], "DAMM v2");
        task.abort();
    }

    #[tokio::test]
    async fn stalled_pool_rpc_keeps_verified_positions_without_inventing_amounts() {
        let rpc = |Json(req): Json<Value>| async move {
            if !req.is_array() {
                std::future::pending::<()>().await;
            }
            Json(json!([
                {"jsonrpc":"2.0","id":1,"result":{"context":{"slot":9},"value":[]}},
                {"jsonrpc":"2.0","id":2,"result":{"context":{"slot":9},"value":[da_row()]}}
            ]))
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = Services::production(
            Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        );
        s.rpc_url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new().route("/", post(rpc));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            load(&s, &OWNER, &[NFT], Duration::from_millis(200)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result["count"], 1);
        assert_eq!(result["partial"], true);
        assert_eq!(
            result["rows"][0]["position"],
            nft_position(&NFT).to_string()
        );
        assert!(result["rows"][0]["amountA"].is_null());
        assert!(result["rows"][0]["amountB"].is_null());
        task.abort();
    }
}
