//! Only typed wallet evidence can produce a suggested amount. Suggestions have no
//! execution capability and never re-enter the command parser on their own.
use crate::{agent::USDC, avalanche::decimal, portfolio::defi::Scan, upstream, Services};
use serde_json::{json, Value};
use solana_pubkey::Pubkey;
use std::time::Duration;

const SOL_BUFFER: u128 = 10_000_000;
const AVAX_BUFFER: u128 = 20_000_000_000_000_000;

fn raw(v: &Value) -> Option<u128> {
    v.as_str()?.parse().ok()
}

// Round down to at most four fractional digits. Divide before any multiplication.
fn portion(total: u128, divisor: u128, digits: usize) -> Option<String> {
    let step = 10u128.pow((digits - 4) as u32);
    let value = total / divisor / step * step;
    (value > 0).then(|| {
        let mut text = decimal(value, digits);
        // Keep generated values unambiguous in locales with digit grouping.
        if text
            .split_once('.')
            .is_some_and(|(whole, frac)| whole != "0" && frac.len() == 3)
        {
            text.push('0');
        }
        text
    })
}

fn choice(command: String, demo: bool) -> Value {
    json!({"command":command,"demo":demo})
}

fn solana(data: &mut Value) -> Vec<Value> {
    let Some(rows) = data["assets"].as_array() else {
        return vec![];
    };
    let Some(sol) = rows.first().and_then(|a| raw(&a["amount"])) else {
        return vec![];
    };
    // context_assets pins canonical USDC to the front *before* truncation.
    let total_usdc = rows
        .iter()
        .find(|r| r["program"] == "spl" && r["mint"] == USDC && r["decimals"] == 6)
        .and_then(|r| raw(&r["amount"]))
        .unwrap_or_default();
    let spendable = raw(&data["usdcAtaRaw"]).filter(|n| *n <= total_usdc);
    let usdc = spendable.unwrap_or_default();
    let empty = data["assetCount"] == rows.len()
        && rows.iter().all(|r| raw(&r["amount"]) == Some(0))
        && data["cofferPositions"]["count"] == 0
        && data["cofferPositions"]["usd"].as_f64() == Some(0.0)
        && data["kamino"]["count"] == 0
        && data["defi"].as_object().is_none_or(|sources| {
            sources
                .values()
                .all(|v| v["count"] == 0 && v["partial"] != true)
        });
    data["balances"] = json!({"SOL":decimal(sol,9),"USDC":decimal(total_usdc,6),
        "initializedUsdcAta":spendable.map(|n|decimal(n,6)), "gasBufferSOL":decimal(SOL_BUFFER,9)});
    if empty {
        return vec![
            choice("Swap 0.1 SOL to USDC".into(), true),
            choice("Kamino supply 1 USDC".into(), true),
        ];
    }
    let Some(free) = sol.checked_sub(SOL_BUFFER) else {
        return vec![];
    };
    let mut out = vec![];
    if let Some(q) = portion(free, 10, 9) {
        out.push(choice(format!("Swap {q} SOL to USDC"), false));
    }
    if let Some(q) = portion(usdc, 4, 6) {
        out.push(choice(format!("Kamino supply {q} USDC"), false));
    }
    if let Some(q) = portion(usdc, 10, 6) {
        out.push(choice(format!("Swap {q} USDC to SOL"), false));
    } else if let Some(q) = portion(free, 4, 9) {
        out.push(choice(format!("Kamino supply {q} SOL"), false));
    }
    out
}

fn avalanche(data: &mut Value) -> Vec<Value> {
    let a = &data["avalanche"];
    let Some(avax) = raw(&a["avax"]) else {
        return vec![];
    };
    let usdc = raw(&a["usdc"]);
    let wrapped = raw(&a["wavax"]);
    let clear = a["uniswapNfts"] == "0"
        && a["aave"]["debtUsd8"] == "0"
        && a["aave"]["collateralUsd8"] == "0"
        && ["USDC", "WAVAX"].iter().all(|asset| {
            let reserve = &a["aaveReserves"][*asset];
            reserve["supplied"] == "0" && reserve["borrowed"] == "0"
        });
    data["balances"] = json!({"AVAX":decimal(avax,18),"USDC":usdc.map(|n|decimal(n,6)),
        "WAVAX":wrapped.map(|n|decimal(n,18)),"gasBufferAVAX":decimal(AVAX_BUFFER,18)});
    if clear && avax == 0 && usdc == Some(0) && wrapped == Some(0) {
        return vec![
            choice("Swap 0.5 AVAX to native USDC with 1% slippage".into(), true),
            choice("Aave supply 1 USDC".into(), true),
        ];
    }
    let Some(free) = avax.checked_sub(AVAX_BUFFER) else {
        return vec![];
    };
    let swap = |q, symbol| {
        choice(
            format!("Swap {q} {symbol} to native USDC with 1% slippage"),
            false,
        )
    };
    let mut out = vec![];
    if let Some(q) = portion(free, 10, 18) {
        out.push(swap(q, "AVAX"));
    }
    if let Some(q) = usdc.and_then(|n| portion(n, 4, 6)) {
        out.push(choice(format!("Aave supply {q} USDC"), false));
    }
    if let Some(q) = wrapped.and_then(|n| portion(n, 10, 18)) {
        out.push(swap(q, "WAVAX"));
        if out.len() < 3 {
            if let Some(q) = wrapped.and_then(|n| portion(n, 4, 18)) {
                out.push(choice(format!("Aave supply {q} WAVAX"), false));
            }
        }
    } else if out.len() < 2 {
        if let Some(q) = portion(free, 4, 18) {
            out.push(swap(q, "AVAX"));
        } else if let Some(q) = usdc.and_then(|n| portion(n, 10, 6)) {
            out.push(choice(format!("Aave supply {q} USDC"), false));
        }
    }
    out
}

impl Services {
    #[cfg(test)]
    pub(crate) async fn fresh(&self, owner: &Pubkey, evm: Option<&str>) -> Value {
        self.snapshot_for_turn(owner, evm, false, Scan::Standard)
            .await
    }

    pub(crate) async fn snapshot_for_turn(
        &self,
        owner: &Pubkey,
        evm: Option<&str>,
        rich: bool,
        scan: Scan,
    ) -> Value {
        upstream::refresh(async {
            let (mut data, suggestions) = if let Some(address) = evm {
                let snapshot = if address.trim_start_matches("0x").bytes().all(|c| c == b'0') {
                    None
                } else {
                    match tokio::time::timeout(Duration::from_secs(6), self.avax_context(address))
                        .await
                    {
                        Ok(Ok(snapshot)) => Some(snapshot),
                        _ => {
                            self.monitor.fault("rpc");
                            None
                        }
                    }
                };
                let mut data =
                    json!({"network":"avalanche","address":address,"avalanche":snapshot});
                let suggestions = avalanche(&mut data);
                (data, suggestions)
            } else {
                let mut data = self.sol_snapshot(owner, rich, scan).await;
                data["network"] = json!("solana");
                data["address"] = json!(owner.to_string());
                let suggestions = solana(&mut data);
                (data, suggestions)
            };
            data["suggestions"] = json!(suggestions);
            data
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn avalanche_uses_raw_units_and_reserves_gas() {
        let mut data = json!({"avalanche":{"avax":"1020000000000000000","usdc":"12500000","wavax":"500000000000000000"}});
        assert_eq!(
            avalanche(&mut data),
            vec![
                choice(
                    "Swap 0.1 AVAX to native USDC with 1% slippage".into(),
                    false
                ),
                choice("Aave supply 3.1250 USDC".into(), false),
                choice(
                    "Swap 0.05 WAVAX to native USDC with 1% slippage".into(),
                    false
                )
            ]
        );
        assert_eq!(data["balances"]["AVAX"], "1.02");
        data["avalanche"]["avax"] = json!("1");
        assert!(avalanche(&mut data).is_empty());
        data["avalanche"]["avax"] = json!("20000000000000000");
        data["avalanche"]["usdc"] = Value::Null;
        let offers = avalanche(&mut data);
        assert_eq!(offers[1]["command"], "Aave supply 0.125 WAVAX");
        assert!(data["balances"]["USDC"].is_null());
        assert_eq!(
            portion(u128::MAX, 4, 18).unwrap(),
            "85070591730234615865.8436"
        );
    }

    #[test]
    fn no_spend_suggestions_for_unknown_dust_or_zero_gas() {
        assert!(avalanche(&mut json!({})).is_empty());
        assert!(solana(&mut json!({"assets":null})).is_empty());
        let mut a = json!({"avalanche":{"avax":"0","usdc":"0","wavax":null}});
        assert!(avalanche(&mut a).is_empty());
        a["avalanche"]["wavax"] = json!("0");
        assert!(avalanche(&mut a).is_empty());
        a["avalanche"]["uniswapNfts"] = json!("0");
        a["avalanche"]["aave"] = json!({"debtUsd8":"1","collateralUsd8":"0"});
        assert!(avalanche(&mut a).is_empty());
        a["avalanche"]["aave"]["debtUsd8"] = json!("0");
        assert!(avalanche(&mut a).is_empty());
        a["avalanche"]["aaveReserves"] = json!({"USDC":{"supplied":"14999","borrowed":"0"},"WAVAX":{"supplied":"0","borrowed":"0"}});
        assert!(avalanche(&mut a).is_empty());
        a["avalanche"]["aaveReserves"]["USDC"]["supplied"] = json!("0");
        let demos = avalanche(&mut a);
        assert_eq!(demos.len(), 2);
        assert!(demos.iter().all(|v| v["demo"] == true));
        let mut s = json!({"assetCount":1,"assets":[{"amount":"0"}]});
        assert!(solana(&mut s).is_empty());
        s["cofferPositions"] = json!({"count":0,"usd":0.0});
        s["kamino"] = json!({"count":1});
        assert!(solana(&mut s).is_empty());
        s["kamino"]["count"] = json!(0);
        assert_eq!(solana(&mut s)[0]["demo"], true);
        s["assetCount"] = json!(30);
        assert!(solana(&mut s).is_empty());
        s["assets"][0]["amount"] = json!("10000001");
        assert!(solana(&mut s).is_empty());
        s["assets"][0]["amount"] = json!("1010000000");
        assert_eq!(solana(&mut s)[1]["command"], "Kamino supply 0.25 SOL");
    }
}
