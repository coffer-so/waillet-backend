//! Fixed Avalanche C-Chain reads and unsigned proposals. No broadcast methods.
mod aave;
pub(crate) mod actions;
mod commands;
pub(crate) use commands::wallet_operation;
pub(crate) mod send;
mod swap;

mod context;
mod positions;

use crate::{
    upstream::{parse, read},
    Failure, Result, Services,
};
use serde_json::{json, Value};

// https://github.com/bgd-labs/aave-address-book/blob/main/src/AaveV3Avalanche.sol
const AAVE: &str = "0x794a61358D6845594F94dc1DB02A252b5b4814aD";
// https://developers.uniswap.org/docs/protocols/v3/deployments/v3-avalanche-deployments
const POSITIONS: &str = "0x655C406EBFa14EE2006250925e54ec43AD184f8B";
// https://developers.circle.com/stablecoins/usdc-contract-addresses
pub(crate) const USDC: &str = "0xB97EF9Ef8734C71904D8002F8b6Bc66Dd9c48a6E";
const BALANCE_OF: &str = "70a08231"; // balanceOf(address)
const ACCOUNT_DATA: &str = "bf92857c"; // getUserAccountData(address)

fn quantity(raw: &str) -> Result<u128> {
    let value = raw.strip_prefix("0x").ok_or(Failure::Provider)?;
    if value.len() > 32
        || (value.len() > 1 && value.starts_with('0'))
        || !value.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(Failure::Provider);
    }
    number(value)
}

fn number(word: &str) -> Result<u128> {
    // Refuse out-of-range values. Never truncate a uint256 or convert through f64.
    u128::from_str_radix(word, 16).map_err(|_| Failure::Provider)
}

fn words<const N: usize>(data: &str) -> Result<[&str; N]> {
    let hex = data.strip_prefix("0x").ok_or(Failure::Provider)?;
    if hex.len() != 64 * N || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(Failure::Provider);
    }
    Ok(std::array::from_fn(|i| &hex[64 * i..64 * (i + 1)]))
}

pub(crate) fn decimal(value: u128, decimals: usize) -> String {
    let mut digits = format!("{value:0width$}", width = decimals + 1);
    digits.insert(digits.len() - decimals, '.');
    digits.trim_end_matches('0').trim_end_matches('.').into()
}

fn lending(data: &str) -> Result<String> {
    // Aave v3 Avalanche uses USD base units (1e8), basis points and WAD (1e18).
    let [collateral, debt, available, threshold, ltv, health] = words(data)?;
    let (threshold, ltv) = (number(threshold)?, number(ltv)?);
    if threshold > 10_000 || ltv > 10_000 {
        return Err(Failure::Provider);
    }
    let debt = number(debt)?;
    let health = if debt == 0 && health.bytes().all(|c| matches!(c, b'f' | b'F')) {
        "n/a (no debt)".to_owned()
    } else {
        decimal(number(health)?, 18)
    };
    let collateral = decimal(number(collateral)?, 8);
    let debt = decimal(debt, 8);
    let available = decimal(number(available)?, 8);
    let ltv = decimal(ltv, 2);
    let threshold = decimal(threshold, 2);
    Ok(format!(
        "Aave V3 · Collateral ${collateral} · Debt ${debt} · Available to borrow ${available}\n\
         LTV limit {ltv}% · Liquidation threshold {threshold}% · Health factor {health}"
    ))
}

impl Services {
    async fn avax_read(&self, id: u8, method: &'static str, params: Value) -> Result<String> {
        if !matches!(
            method,
            "eth_chainId"
                | "eth_blockNumber"
                | "eth_getBalance"
                | "eth_call"
                | "eth_gasPrice"
                | "eth_estimateGas"
        ) {
            return Err(Failure::Invalid);
        }
        let request = self
            .http
            .post(&self.avax_url)
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let body = parse(&read(request, 2048).await?)?;
        if body["jsonrpc"] != "2.0" || body["id"] != id || body.get("error").is_some() {
            return Err(Failure::Provider);
        }
        body["result"]
            .as_str()
            .map(str::to_owned)
            .ok_or(Failure::Provider)
    }

    pub(super) async fn snapshot(&self, evm: &str, balances: bool) -> Result<String> {
        let owner = evm
            .strip_prefix("0x")
            .filter(|s| {
                s.len() == 40
                    && s.bytes().all(|c| c.is_ascii_hexdigit())
                    && s.bytes().any(|c| c != b'0')
            })
            .ok_or(Failure::Invalid)?;
        if quantity(&self.avax_read(1, "eth_chainId", json!([])).await?)? != 43114 {
            return Err(Failure::Provider);
        }
        // Pin both reads to one block and stay within the shared chat request budget.
        let block = self.avax_read(2, "eth_blockNumber", json!([])).await?;
        let height = u64::try_from(quantity(&block)?).map_err(|_| Failure::Provider)?;
        let call = |id, to: &'static str, selector: &'static str| {
            let data = format!("0x{selector}{owner:0>64}");
            self.avax_read(id, "eth_call", json!([{"to":to,"data":data},block]))
        };
        let details = if balances {
            let (native, token) = tokio::try_join!(
                self.avax_read(3, "eth_getBalance", json!([evm, block])),
                call(4, USDC, BALANCE_OF)
            )?;
            let [raw] = words(&token)?;
            format!(
                "{} AVAX\n{} USDC (native)",
                decimal(quantity(&native)?, 18),
                decimal(number(raw)?, 6)
            )
        } else {
            // One batch keeps chain, block, summary and three detail reads within six requests.
            let data = |selector| format!("{selector}{owner:0>64}");
            let rows = self
                .avax_batch(
                    &block,
                    &[
                        (5, AAVE, data(ACCOUNT_DATA)),
                        (6, POSITIONS, data(BALANCE_OF)),
                    ],
                    4096,
                )
                .await?;
            let [account, nfts] =
                [&rows[0], &rows[1]].map(|r| r.as_deref().ok_or(Failure::Provider));
            let [count] = words(nfts?)?;
            let held = number(count)?;
            let mut report = lending(account?)?;
            let details = self.avax_details(owner, &block, Some(held)).await;
            if let Some(line) = details.reserves.as_ref().and_then(positions::reserve_lines) {
                report += &format!("\n{line}");
            }
            match details.positions {
                Some(items) => {
                    report += &format!("\nUniswap V3 · Position NFTs held: {held}");
                    if (items.len() as u128) < held {
                        report += &format!(" · showing first {}", items.len());
                    }
                    for p in &items {
                        report += &format!("\n{}", p.line());
                    }
                }
                None => {
                    report += &format!(
                        "\nUniswap V3 · Position NFTs held: {held}. Active liquidity unknown."
                    )
                }
            }
            report
        };
        Ok(format!("Avalanche C-Chain · block {height}\n{details}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Profile, upstream::bounded};
    use axum::{routing::post, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    const OWNER: &str = "0x1111111111111111111111111111111111111111";

    async fn fixture(reply: impl Fn(Value) -> Value + Clone + Send + Sync + 'static) -> Services {
        let app = Router::new().route(
            "/",
            post(move |Json(req): Json<Value>| async move { Json(reply(req)) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile = Profile::configured("provider='ollama'\nmodel='fixture'", |_| None).unwrap();
        let mut service = Services::production(profile);
        service.avax_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        service
    }

    fn result(id: u64, data: impl Into<Value>) -> Value {
        json!({"jsonrpc":"2.0", "id":id, "result":data.into()})
    }

    fn fixed_reads(req: Value) -> Value {
        if let Some(rows) = req.as_array() {
            if rows[0]["id"].as_u64().unwrap() >= 10 {
                return positions::tests::detail_reply(&req, OWNER, "0x2a");
            }
            return Value::Array(rows.iter().rev().cloned().map(fixed_reads).collect());
        }
        let id = req["id"].as_u64().unwrap();
        let call = |to: &str, selector: &str| {
            let data = format!("0x{selector}000000000000000000000000{}", &OWNER[2..]);
            json!([{"to":to,"data":data},"0x2a"])
        };
        let (method, params, raw) = match id {
            1 => ("eth_chainId", json!([]), "0xa86a".to_string()),
            2 => ("eth_blockNumber", json!([]), "0x2a".to_string()),
            3 => (
                "eth_getBalance",
                json!([OWNER, "0x2a"]),
                "0xde0b6b3a7640001".to_string(),
            ),
            4 => (
                "eth_call",
                call(USDC, "70a08231"),
                format!("0x{:064x}", 1_230_000),
            ),
            5 => (
                "eth_call",
                call(AAVE, "bf92857c"),
                format!(
                    "0x{:064x}{:064x}{:064x}{:064x}{:064x}{:064x}",
                    1_000_000_000,
                    400_000_000,
                    350_000_000,
                    8000,
                    7500,
                    2_000_000_000_000_000_000u128
                ),
            ),
            6 => (
                "eth_call",
                call(POSITIONS, "70a08231"),
                format!("0x{:064x}", 3),
            ),
            _ => panic!("unexpected RPC call"),
        };
        assert_eq!(
            req,
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        );
        result(id, raw)
    }

    #[tokio::test]
    async fn pinned_block_fixed_destinations_and_precise_display() {
        let s = fixture(fixed_reads).await;
        assert_eq!(
            bounded(s.snapshot(OWNER, true)).await.unwrap(),
            "Avalanche C-Chain · block 42\n1.000000000000000001 AVAX\n1.23 USDC (native)"
        );
        assert_eq!(
            bounded(s.snapshot(OWNER, false)).await.unwrap(),
            "Avalanche C-Chain · block 42\n\
             Aave V3 · Collateral $10 · Debt $4 · Available to borrow $3.5\n\
             LTV limit 75% · Liquidation threshold 80% · Health factor 2\n\
             Aave V3 reserves · USDC supplied 1.5 borrowed 0 · WAVAX supplied 0 borrowed 0.1\n\
             Uniswap V3 · Position NFTs held: 3\n\
             #100 WAVAX/USDC 0.05% · ticks -10 to 10 · in range (tick 0) · liquidity 99\n\
             #101 WAVAX/USDC 0.05% · ticks 20 to 30 · out of range (tick 0) · liquidity 5\n\
             #102 WAVAX/USDC 0.3% · ticks -60 to 60 · closed · liquidity 0"
        );
    }

    #[tokio::test]
    async fn position_reads_are_capped_at_eight() {
        let seen = Arc::new(AtomicUsize::new(0));
        let width = seen.clone();
        let s = fixture(move |req| match req.as_array() {
            Some(rows) if rows[0]["id"] == 10 => {
                width.store(rows.len(), Ordering::Relaxed);
                assert_eq!(rows.last().unwrap()["id"], 27);
                json!([])
            }
            Some(rows) if rows[0]["id"] == 5 => json!([
                result(6, format!("0x{:064x}", 20)),
                fixed_reads(rows[0].clone())
            ]),
            _ => fixed_reads(req),
        })
        .await;
        let text = bounded(s.snapshot(OWNER, false)).await.unwrap();
        assert_eq!(seen.load(Ordering::Relaxed), 4 + 8);
        assert!(text.ends_with("Position NFTs held: 20. Active liquidity unknown."));
    }

    #[tokio::test]
    async fn detail_failures_fall_back_to_the_summary_without_fabricated_values() {
        // Reverted index reads: reserves stay readable, positions become unknown.
        let s = fixture(|req| {
            let rows = req.as_array();
            match rows.map(|r| r[0]["id"].as_u64().unwrap()) {
                Some(10) => Value::Array(
                    rows.unwrap()
                        .iter()
                        .map(|r| match r["id"].as_u64().unwrap() {
                            id @ 20.. => json!({"jsonrpc":"2.0","id":id,"error":{"message":"x"}}),
                            id => result(id, format!("0x{:064x}", 0)),
                        })
                        .collect(),
                ),
                _ => fixed_reads(req),
            }
        })
        .await;
        let text = bounded(s.snapshot(OWNER, false)).await.unwrap();
        assert!(text.ends_with(
            "USDC supplied 0 borrowed 0 · WAVAX supplied 0 borrowed 0\n\
             Uniswap V3 · Position NFTs held: 3. Active liquidity unknown."
        ));
        // Malformed detail batch: both detail sources unknown, summary unchanged.
        let s = fixture(|req| match req.as_array() {
            Some(rows) if rows[0]["id"] == 10 => json!([]),
            _ => fixed_reads(req),
        })
        .await;
        let text = bounded(s.snapshot(OWNER, false)).await.unwrap();
        assert!(!text.contains("reserves"));
        assert!(text.ends_with("Position NFTs held: 3. Active liquidity unknown."));
    }

    #[tokio::test]
    async fn explicit_portfolio_commands_do_not_request_approval() {
        let s = fixture(fixed_reads).await;
        let wallet = solana_pubkey::Pubkey::new_unique();
        for (command, marker) in [
            ("Balance", "AVAX"),
            ("Show my balances?", "USDC"),
            ("Positions", "Health factor"),
            ("Aave positions", "Aave V3"),
            ("Uniswap positions", "Position NFTs"),
        ] {
            let (answer, plan, action) =
                bounded(s.respond(&wallet, command, &Default::default(), Some(OWNER)))
                    .await
                    .unwrap();
            assert!(answer.contains(marker));
            assert!(plan.is_none() && action.is_none());
        }
    }

    #[tokio::test]
    async fn invalid_addresses_and_wrong_chain_stop_before_wallet_queries() {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let s = fixture(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            result(1, "0xa869")
        })
        .await;
        for owner in [
            "0x",
            "0x0000000000000000000000000000000000000000",
            "0X1111111111111111111111111111111111111111",
            "0x111111111111111111111111111111111111111Z",
            "0x11111111111111111111111111111111111111é",
        ] {
            assert!(matches!(
                s.snapshot(owner, true).await,
                Err(Failure::Invalid)
            ));
        }
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert!(matches!(
            s.snapshot(OWNER, false).await,
            Err(Failure::Provider)
        ));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn no_fabricated_zero_on_rpc_or_contract_failure() {
        for bad in [
            result(2, "0xa86a"),
            result(1, 43114),
            json!({"id":1,"result":"0xa86a"}),
            json!({"jsonrpc":"2.0","id":1,"error":{},"result":"0xa86a"}),
            result(1, "0".repeat(2048)),
        ] {
            let s = fixture(move |_| bad.clone()).await;
            assert!(matches!(
                s.snapshot(OWNER, true).await,
                Err(Failure::Provider)
            ));
        }
        let s = fixture(|req| {
            if req["id"] == 4 {
                result(4, "0x")
            } else {
                fixed_reads(req)
            }
        })
        .await;
        assert!(matches!(
            s.snapshot(OWNER, true).await,
            Err(Failure::Provider)
        ));
    }

    #[test]
    fn exact_width_hex_range_and_no_debt_sentinel() {
        assert_eq!(quantity("0x0").unwrap(), 0);
        assert_eq!(decimal(1, 6), "0.000001");
        for bad in [
            "0x",
            "1",
            "0x01",
            "0x-1",
            "0x+1",
            "0xgg",
            "0x100000000000000000000000000000000",
        ] {
            assert!(quantity(bad).is_err());
        }
        assert!(number(&"f".repeat(64)).is_err());
        assert!(words::<1>(&format!("0x{}é", "a".repeat(62))).is_err());
        assert!(words::<1>(&format!("0x{}", "0".repeat(128))).is_err());
        assert!(lending("0x00").is_err());
        let no_debt = format!("0x{}{}", "0".repeat(320), "f".repeat(64));
        assert!(lending(&no_debt).unwrap().ends_with("n/a (no debt)"));
        let invalid = format!("0x{}{:064x}{}", "0".repeat(192), 10001, "0".repeat(128));
        assert!(lending(&invalid).is_err());
    }
}
