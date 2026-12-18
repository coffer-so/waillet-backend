//! Bounded Uniswap V3 position and Aave V3 per-reserve reads pinned to the caller's block.
//! Fixed destinations only. Any malformed reply makes that source unknown (None), never zero.
use super::{decimal, number, words, Failure, Result, Services, BALANCE_OF, POSITIONS, USDC};
use crate::upstream::{parse, read};
use serde_json::{json, Value};
use sha3::{Digest, Keccak256};

// NonfungiblePositionManager.factory() on C-Chain returns this address. Same pool init code
// hash as every canonical Uniswap V3 deployment; checked against Factory.getPool in tests.
const FACTORY: &str = "740b1c1de25031c31ff4fc9a62f554a55cdc1bad";
const POOL_INIT_CODE_HASH: &str =
    "e34f199b19b2b4f47f68442619d555527d244f78a3297ea89325f843f87b8b54";
const WAVAX: &str = "0xB31f66AA3C1e785363F0875A1B74E27b85FD66c7";
// https://github.com/bgd-labs/aave-address-book/blob/main/src/AaveV3Avalanche.sol
const RESERVES: [(&str, &str, &str, usize); 2] = [
    (
        "USDC",
        "0x625E7708f30cA75bfd92586e17077590C60eb4cD",
        "0xFCCf3cAbbe80101232d343252614b6A3eE81C989",
        6,
    ),
    (
        "WAVAX",
        "0x6d80113e533a2C0fe82EaBD35f1875DcEA89Ea97",
        "0x4a1c3aD6Ed28a636ee1751C69071f6be75DEb8B8",
        18,
    ),
];
const TOKEN_BY_INDEX: &str = "2f745c59"; // tokenOfOwnerByIndex(address,uint256)
const POSITION: &str = "99fbab88"; // positions(uint256)
const SLOT0: &str = "3850c7bd"; // slot0()
/// At most this many NFTs are read per turn. Larger wallets report `shown` < `held`.
pub(super) const MAX_POSITIONS: u8 = 8;
const MAX_TICK: i32 = 887_272;
// Each position or slot0 reply is under 1 KiB of JSON. Bounds include headroom, not more.
const LIMIT_INDEX: usize = 4096;
const LIMIT_POSITIONS: usize = 8 * 1024;
const LIMIT_SLOT0: usize = 8 * 1024;
// Leaves the core snapshot inside the 6 s wallet-context budget.
const DEADLINE: std::time::Duration = std::time::Duration::from_millis(2500);

#[derive(Debug, PartialEq)]
pub(super) struct Position {
    token_id: u128,
    token0: String,
    token1: String,
    fee: u32,
    tick_lower: i32,
    tick_upper: i32,
    liquidity: u128,
    owed0: u128,
    owed1: u128,
    tick: Option<i32>,
}

impl Position {
    fn status(&self) -> &'static str {
        match self.tick {
            _ if self.liquidity == 0 => "closed",
            None => "unknown",
            Some(t) if self.tick_lower <= t && t < self.tick_upper => "in-range",
            Some(_) => "out-of-range",
        }
    }

    pub(super) fn json(&self) -> Value {
        json!({
            "tokenId":self.token_id.to_string(),
            "token0":self.token0,"symbol0":symbol(&self.token0),
            "token1":self.token1,"symbol1":symbol(&self.token1),
            "feePips":self.fee,
            "tickLower":self.tick_lower,"tickUpper":self.tick_upper,"currentTick":self.tick,
            "liquidity":self.liquidity.to_string(),
            "tokensOwed0":self.owed0.to_string(),"tokensOwed1":self.owed1.to_string(),
            "status":self.status(),
        })
    }

    pub(super) fn line(&self) -> String {
        let name = |t: &str| symbol(t).map_or_else(|| short(t), str::to_owned);
        let label = self.status().replace('-', " ");
        let range = match self.tick {
            Some(t) if self.liquidity > 0 => format!("{label} (tick {t})"),
            _ => label,
        };
        format!(
            "#{} {}/{} {}% · ticks {} to {} · {} · liquidity {}",
            self.token_id,
            name(&self.token0),
            name(&self.token1),
            decimal(self.fee.into(), 4),
            self.tick_lower,
            self.tick_upper,
            range,
            self.liquidity
        )
    }
}

fn symbol(token: &str) -> Option<&'static str> {
    [(WAVAX, "WAVAX"), (USDC, "USDC")]
        .into_iter()
        .find(|(a, _)| a.eq_ignore_ascii_case(token))
        .map(|(_, s)| s)
}

fn short(token: &str) -> String {
    format!("{}…{}", &token[..6], &token[38..])
}

fn address(word: &str) -> Result<String> {
    let (high, low) = word.split_at(24);
    if !high.bytes().all(|b| b == b'0') || low.bytes().all(|b| b == b'0') {
        return Err(Failure::Provider);
    }
    Ok(format!("0x{}", low.to_ascii_lowercase()))
}

fn int24(word: &str) -> Result<i32> {
    // ABI encodes int24 sign-extended to 256 bits. Anything else is not an int24.
    let (high, low) = word.split_at(58);
    let low = i32::from_str_radix(low, 16).map_err(|_| Failure::Provider)?;
    let value = if high.bytes().all(|b| b == b'0') && low < 1 << 23 {
        low
    } else if high.bytes().all(|b| matches!(b, b'f' | b'F')) && low >= 1 << 23 {
        low - (1 << 24)
    } else {
        return Err(Failure::Provider);
    };
    if !(-MAX_TICK..=MAX_TICK).contains(&value) {
        return Err(Failure::Provider);
    }
    Ok(value)
}

fn scalar(data: &str) -> Result<u128> {
    let [word] = words(data)?;
    number(word)
}

pub(super) fn position(token_id: u128, data: &str) -> Result<Position> {
    let [_, operator, token0, token1, fee, lower, upper, liquidity, _, _, owed0, owed1] =
        words(data)?;
    if operator[..24].bytes().any(|b| b != b'0') {
        return Err(Failure::Provider);
    }
    let (token0, token1) = (address(token0)?, address(token1)?);
    let fee = u32::try_from(number(fee)?).map_err(|_| Failure::Provider)?;
    let (tick_lower, tick_upper) = (int24(lower)?, int24(upper)?);
    // Factory pairs are sorted and fees are below 100%.
    if token0 >= token1 || fee == 0 || fee >= 1_000_000 || tick_lower >= tick_upper {
        return Err(Failure::Provider);
    }
    Ok(Position {
        token_id,
        token0,
        token1,
        fee,
        tick_lower,
        tick_upper,
        liquidity: number(liquidity)?,
        owed0: number(owed0)?,
        owed1: number(owed1)?,
        tick: None,
    })
}

fn slot0(data: &str) -> Result<i32> {
    let [sqrt_price, tick, _, _, _, _, _] = words(data)?;
    // uint160, nonzero once initialized.
    if sqrt_price[..24].bytes().any(|b| b != b'0') || sqrt_price.bytes().all(|b| b == b'0') {
        return Err(Failure::Provider);
    }
    int24(tick)
}

fn hex<const N: usize>(digits: &str) -> [u8; N] {
    std::array::from_fn(|i| u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).unwrap_or(0))
}

/// CREATE2 address of a pool. Inputs are already validated 0x-prefixed lowercase addresses.
pub(super) fn pool_address(factory: &str, token0: &str, token1: &str, fee: u32) -> String {
    let mut key = [0u8; 96];
    key[12..32].copy_from_slice(&hex::<20>(&token0[2..]));
    key[44..64].copy_from_slice(&hex::<20>(&token1[2..]));
    key[92..96].copy_from_slice(&fee.to_be_bytes());
    let mut preimage = vec![0xff];
    preimage.extend_from_slice(&hex::<20>(factory));
    preimage.extend_from_slice(&Keccak256::digest(key));
    preimage.extend_from_slice(&hex::<32>(POOL_INIT_CODE_HASH));
    let hash = Keccak256::digest(&preimage);
    hash[12..]
        .iter()
        .fold("0x".to_owned(), |s, b| s + &format!("{b:02x}"))
}

fn reserves(results: &[Option<String>]) -> Result<Value> {
    let mut out = serde_json::Map::new();
    for (i, (symbol, _, _, decimals)) in RESERVES.iter().enumerate() {
        let read = |j: usize| scalar(results[j].as_deref().ok_or(Failure::Provider)?);
        out.insert(
            (*symbol).into(),
            json!({"decimals":decimals,"supplied":read(2*i)?.to_string(),"borrowed":read(2*i+1)?.to_string()}),
        );
    }
    Ok(Value::Object(out))
}

pub(super) fn reserve_lines(reserves: &Value) -> Option<String> {
    let parts: Option<Vec<String>> = RESERVES
        .iter()
        .map(|(symbol, _, _, decimals)| {
            let r = &reserves[*symbol];
            let amount = |k: &str| r[k].as_str()?.parse::<u128>().ok();
            Some(format!(
                "{symbol} supplied {} borrowed {}",
                decimal(amount("supplied")?, *decimals),
                decimal(amount("borrowed")?, *decimals)
            ))
        })
        .collect();
    Some(format!("Aave V3 reserves · {}", parts?.join(" · ")))
}

pub(super) struct Details {
    pub positions: Option<Vec<Position>>,
    pub reserves: Option<Value>,
}

impl Services {
    /// One batch of pinned eth_calls. Replies may arrive in any order; identity is the id only.
    /// A per-call JSON-RPC error (revert, missing code) is None; a malformed batch is an error.
    pub(super) async fn avax_batch(
        &self,
        block: &str,
        calls: &[(u8, &str, String)],
        limit: usize,
    ) -> Result<Vec<Option<String>>> {
        let body: Vec<Value> = calls
            .iter()
            .map(|(id, to, data)| {
                json!({"jsonrpc":"2.0","id":id,"method":"eth_call",
                       "params":[{"to":to,"data":format!("0x{data}")},block]})
            })
            .collect();
        let reply = parse(&read(self.http.post(&self.avax_url).json(&body), limit).await?)?;
        let rows = reply
            .as_array()
            .filter(|rows| rows.len() == calls.len())
            .ok_or(Failure::Provider)?;
        let mut out: Vec<Option<Option<String>>> = vec![None; calls.len()];
        for row in rows {
            let i = row["id"]
                .as_u64()
                .and_then(|id| calls.iter().position(|c| u64::from(c.0) == id))
                .ok_or(Failure::Provider)?;
            if row["jsonrpc"] != "2.0" || out[i].is_some() {
                return Err(Failure::Provider);
            }
            out[i] = Some(if row.get("error").is_some() {
                None
            } else {
                Some(row["result"].as_str().ok_or(Failure::Provider)?.to_owned())
            });
        }
        out.into_iter()
            .map(|r| r.ok_or(Failure::Provider))
            .collect()
    }

    /// Up to three extra requests: owned ids plus Aave reserves, positions, then pool ticks.
    /// `owner` is 40 validated hex digits; `held` is the NFT balance read at `block`.
    /// Stops at DEADLINE and keeps whatever was fully read by then.
    pub(super) async fn avax_details(
        &self,
        owner: &str,
        block: &str,
        held: Option<u128>,
    ) -> Details {
        let mut details = Details {
            positions: None,
            reserves: None,
        };
        let _ = tokio::time::timeout(DEADLINE, self.fill(owner, block, held, &mut details)).await;
        details
    }

    async fn fill(&self, owner: &str, block: &str, held: Option<u128>, details: &mut Details) {
        let shown = held.map(|n| n.min(MAX_POSITIONS.into()) as u8);
        let mut calls: Vec<(u8, &str, String)> = RESERVES
            .iter()
            .flat_map(|(_, a, v, _)| [*a, *v])
            .enumerate()
            .map(|(i, to)| (10 + i as u8, to, format!("{BALANCE_OF}{owner:0>64}")))
            .collect();
        for i in 0..shown.unwrap_or(0) {
            calls.push((
                20 + i,
                POSITIONS,
                format!("{TOKEN_BY_INDEX}{owner:0>64}{i:064x}"),
            ));
        }
        let Ok(first) = self.avax_batch(block, &calls, LIMIT_INDEX).await else {
            return;
        };
        details.reserves = reserves(&first[..4]).ok();
        let Some(shown) = shown else { return };
        let ids: Option<Vec<u128>> = first[4..]
            .iter()
            .map(|r| r.as_deref().and_then(|d| scalar(d).ok()))
            .collect();
        let Some(ids) = ids else { return };
        if shown == 0 {
            details.positions = Some(vec![]);
            return;
        }
        let calls: Vec<_> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| (30 + i as u8, POSITIONS, format!("{POSITION}{id:064x}")))
            .collect();
        let Ok(rows) = self.avax_batch(block, &calls, LIMIT_POSITIONS).await else {
            return;
        };
        let positions: Option<Vec<Position>> = ids
            .iter()
            .zip(&rows)
            .map(|(id, r)| position(*id, r.as_deref()?).ok())
            .collect();
        let Some(mut positions) = positions else {
            return;
        };
        let mut pools: Vec<String> = positions
            .iter()
            .filter(|p| p.liquidity > 0)
            .map(|p| pool_address(FACTORY, &p.token0, &p.token1, p.fee))
            .collect();
        pools.sort();
        pools.dedup();
        if !pools.is_empty() {
            let calls: Vec<_> = pools
                .iter()
                .enumerate()
                .map(|(i, pool)| (40 + i as u8, pool.as_str(), SLOT0.to_owned()))
                .collect();
            // Unknown range is reported as such; the positions themselves stay valid.
            if let Ok(rows) = self.avax_batch(block, &calls, LIMIT_SLOT0).await {
                for p in positions.iter_mut().filter(|p| p.liquidity > 0) {
                    let pool = pool_address(FACTORY, &p.token0, &p.token1, p.fee);
                    let i = pools.iter().position(|x| *x == pool).expect("deduped pool");
                    p.tick = rows[i].as_deref().and_then(|d| slot0(d).ok());
                }
            }
        }
        details.positions = Some(positions);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) fn int(v: i32) -> String {
        if v < 0 {
            format!("{}{:06x}", "f".repeat(58), v + (1 << 24))
        } else {
            format!("{v:064x}")
        }
    }

    /// ABI-encoded positions() reply.
    pub(crate) fn encoded(t0: &str, t1: &str, fee: u32, lo: i32, hi: i32, liq: u128) -> String {
        format!(
            "0x{:064x}{:064x}{:0>64}{:0>64}{fee:064x}{}{}{liq:064x}{:064x}{:064x}{:064x}{:064x}",
            0,
            0,
            &t0[2..],
            &t1[2..],
            int(lo),
            int(hi),
            0,
            0,
            5,
            7
        )
    }

    pub(crate) fn encoded_slot0(tick: i32) -> String {
        format!("0x{:064x}{}{}", 1u128 << 96, int(tick), "0".repeat(64 * 5))
    }

    /// Fixture for the three detail batches of `owner` at `block`. Replies come back reversed.
    /// NFTs: #100 in range, #101 out of range (same pool), #102 closed.
    pub(crate) fn detail_reply(req: &Value, owner: &str, block: &str) -> Value {
        let (w, u) = (WAVAX.to_ascii_lowercase(), USDC.to_ascii_lowercase());
        let pool = pool_address(FACTORY, &w, &u, 500);
        let one = |row: &Value| {
            let id = row["id"].as_u64().unwrap() as u8;
            let (to, data) = (
                row["params"][0]["to"].as_str().unwrap(),
                row["params"][0]["data"].as_str().unwrap(),
            );
            assert_eq!(
                (row["method"].as_str(), &row["params"][1]),
                (Some("eth_call"), &json!(block))
            );
            let who = format!("{:0>64}", &owner[2..]);
            let raw = match id {
                10..=13 => {
                    let (_, a, v, _) = RESERVES[(id as usize - 10) / 2];
                    assert_eq!(
                        (to, data),
                        (
                            if id.is_multiple_of(2) { a } else { v },
                            &*format!("0x{BALANCE_OF}{who}")
                        )
                    );
                    format!(
                        "0x{:064x}",
                        [1_500_000u128, 0, 0, 100_000_000_000_000_000][id as usize - 10]
                    )
                }
                20..=27 => {
                    assert_eq!(
                        (to, data),
                        (
                            POSITIONS,
                            &*format!("0x{TOKEN_BY_INDEX}{who}{:064x}", id - 20)
                        )
                    );
                    format!("0x{:064x}", 80 + id)
                }
                30..=37 => {
                    assert_eq!(
                        (to, data),
                        (POSITIONS, &*format!("0x{POSITION}{:064x}", 70 + id))
                    );
                    match id {
                        30 => encoded(&w, &u, 500, -10, 10, 99),
                        31 => encoded(&w, &u, 500, 20, 30, 5),
                        _ => encoded(&w, &u, 3000, -60, 60, 0),
                    }
                }
                40 => {
                    assert_eq!((to, data), (pool.as_str(), "0x3850c7bd"));
                    encoded_slot0(0)
                }
                _ => panic!("unexpected detail call {id}"),
            };
            json!({"jsonrpc":"2.0","id":id,"result":raw})
        };
        Value::Array(req.as_array().unwrap().iter().rev().map(one).collect())
    }

    #[test]
    fn create2_pool_matches_factory_get_pool() {
        // Factory.getPool(WAVAX, USDC, 500) on C-Chain = 0xfae3…c45e (public read, 2026-12-18).
        assert_eq!(
            pool_address(
                FACTORY,
                &WAVAX.to_ascii_lowercase(),
                &USDC.to_ascii_lowercase(),
                500
            ),
            "0xfae3f424a0a47706811521e3ee268f00cfb5c45e"
        );
        // Ethereum mainnet USDC/WETH 0.05% vector checks the derivation itself.
        assert_eq!(
            pool_address(
                "1f98431c8ad98523631ae4a59f267346ea31f984",
                "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
                "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
                500
            ),
            "0x88e6a0c2ddd26feeb64f039a2c41296fcb3f5640"
        );
    }

    #[test]
    fn int24_ticks_are_sign_extended_and_bounded() {
        for v in [0, 1, -1, 887_272, -887_272, -123_456] {
            assert_eq!(int24(&int(v)).unwrap(), v);
        }
        assert!(int24(&format!("{:064x}", 887_273)).is_err());
        assert!(int24(&format!("{:064x}", 0x80_0000)).is_err()); // positive word, negative int24
        assert!(int24(&format!("{}{:06x}", "f".repeat(58), 1)).is_err()); // not sign-extended
        assert!(int24(&format!("1{:063x}", 1)).is_err());
    }

    #[test]
    fn positions_reject_malformed_abi_and_report_range() {
        let (w, u) = (WAVAX.to_ascii_lowercase(), USDC.to_ascii_lowercase());
        let mut p = position(7, &encoded(&w, &u, 500, -10, 10, 99)).unwrap();
        assert_eq!((p.owed0, p.owed1, p.status()), (5, 7, "unknown"));
        p.tick = Some(10);
        assert_eq!(p.status(), "out-of-range");
        p.tick = Some(-10);
        assert_eq!(p.status(), "in-range");
        assert_eq!(
            p.line(),
            "#7 WAVAX/USDC 0.05% · ticks -10 to 10 · in range (tick -10) · liquidity 99"
        );
        p.liquidity = 0;
        assert_eq!(p.json()["status"], "closed");
        for bad in [
            encoded(&u, &w, 500, -10, 10, 1),       // unsorted
            encoded(&w, &u, 0, -10, 10, 1),         // zero fee
            encoded(&w, &u, 1_000_000, -10, 10, 1), // fee >= 100%
            encoded(&w, &u, 500, 10, 10, 1),        // empty range
            encoded(&w, &u, 500, -10, 10, 1)[..700].to_owned(),
        ] {
            assert!(position(1, &bad).is_err());
        }
        let dirty = encoded(&w, &u, 500, -10, 10, 1);
        let dirty = format!("{}1{}", &dirty[..131], &dirty[132..]);
        assert!(position(1, &dirty).is_err()); // token0 not an address word
        assert!(slot0(&encoded_slot0(5)).is_ok());
        assert!(slot0(&format!("0x{}", "0".repeat(64 * 7))).is_err());
    }
}
