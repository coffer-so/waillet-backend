//! Server-owned display data. Prices and indexer metadata never enter a builder.
use crate::{avalanche, discovery, prices::price_rows, stakes, Services};
use serde_json::{json, Value};

fn sol_assets(details: &Value) -> Vec<Value> {
    details["assets"].as_array().into_iter().flatten().map(|r|{
        let symbol=match r["symbol"].as_str() {Some(s @ ("SOL"|"USDC"))=>Some(s), _=>None};
        json!({"symbol":symbol, "asset":r["mint"], "amount":r["amount"], "decimals":r["decimals"],
            "program":r["program"],"flagged":false})
    }).collect()
}

async fn evm_assets(s: &Services, account: &str, data: &Value) -> (Vec<Value>, &'static str) {
    if data["avax"].as_str().is_none() {
        return (vec![], "unavailable");
    }
    let mut rows = Vec::new();
    let mut missing = false;
    for (symbol, token, decimals, key) in [
        ("AVAX", None, 18, "avax"),
        ("USDC", Some(avalanche::USDC), 6, "usdc"),
        ("WAVAX", Some(avalanche::send::WAVAX), 18, "wavax"),
    ] {
        if let Some(amount) = data[key].as_str() {
            rows.push(
                json!({"symbol":symbol,"asset":token,"amount":amount,"decimals":decimals,
                "program":if token.is_some(){"erc20"}else{"native"},"flagged":false}),
            );
        } else {
            missing = true;
        }
    }
    let (others, status) = discovery::extra_tokens(s, account).await;
    rows.extend(others);
    let coverage = if status == "complete" && !missing {
        "complete"
    } else {
        "partial"
    };
    (rows, coverage)
}

async fn portfolio(s: &Services, mut tokens: Vec<Value>, evm: bool, coverage: &str) -> Value {
    // Empty sources mean unavailable. A verified zero still has a native row.
    let known = if tokens.is_empty() {
        None
    } else {
        price_rows(s, &mut tokens, evm).await
    };
    let missing = tokens
        .iter()
        .filter(|r| r["amount"] != "0" && r["valueUsd"].is_null())
        .count();
    let total = if coverage == "complete" && missing == 0 {
        known.as_ref()
    } else {
        None
    };
    json!({"type":"portfolio","coverage":coverage,"tokens":tokens,"knownUsd":known,"unpriced":missing,"totalUsd":total})
}

pub(super) async fn blocks(s: &Services, fresh: &Value, details: &Value) -> [Value; 2] {
    let account = fresh["address"].as_str().expect("active account");
    let (wallet, sources) = if fresh["network"] == "avalanche" {
        let a = &fresh["avalanche"];
        let (tokens, status) = evm_assets(s, account, a).await;
        let mut sources = json!({"aave":a["aave"],"uniswapNfts":a["uniswapNfts"]});
        if fresh["avalancheActions"] == 1 && a["aaveReserves"].is_object() {
            sources["aaveReserves"] = a["aaveReserves"].clone();
        }
        (portfolio(s, tokens, true, status).await, sources)
    } else {
        let tokens = sol_assets(details);
        let status = if tokens.is_empty() {
            "unavailable"
        } else if fresh["assetCount"] == tokens.len() {
            "complete"
        } else {
            "partial"
        };
        let (wallet, (staking, indexed)) =
            tokio::join!(portfolio(s, tokens, false, status), async {
                if status == "unavailable" {
                    (Value::Null, Value::Null)
                } else {
                    stakes::positions(s, account).await
                }
            });
        let mut coffer = fresh["cofferPositions"].clone();
        if coffer.is_object() {
            coffer["items"] = details["pools"].clone();
        }
        (
            wallet,
            json!({"coffer":coffer,"kamino":fresh["kamino"],"staking":staking,
                "indexed":crate::portfolio::defi::indexed(fresh, indexed)}),
        )
    };
    [wallet, json!({"type":"positions","sources":sources})]
}
