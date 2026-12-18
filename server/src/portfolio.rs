mod coffer_lp;
mod context;
pub(crate) mod defi;
mod earn_farms;
mod klend;
mod kvault;
mod meteora;
mod orca;
mod raydium;

use crate::{
    upstream::{parse, read},
    Failure, Result, Services,
};
use serde_json::{json, Value};
use solana_pubkey::Pubkey;

const PRIMARY: &str = "7u3HeHxYDLhnCoErrtycNokbQYbWGzLs6JSDqGAv5PfF";
fn usd(v: &Value) -> String {
    v.as_f64()
        .filter(|n| n.is_finite())
        .map(|n| format!("${n:.2}"))
        .unwrap_or_else(|| "unknown".into())
}
fn label(v: &Value) -> String {
    v.as_str()
        .unwrap_or("unknown")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || " .-_".contains(*c))
        .take(48)
        .collect()
}
fn summarize(name: &str, items: Vec<String>) -> String {
    if items.is_empty() {
        format!("{name} · No positions reported")
    } else {
        format!(
            "{name} · {} reported\n{}",
            items.len(),
            items.into_iter().take(6).collect::<Vec<_>>().join("\n")
        )
    }
}

impl Services {
    pub async fn search_pools(&self, term: &str) -> Result<String> {
        if term.len() > 44 || !term.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Ok("Use an exact ticker or mint.".into());
        }
        let result = self
            .tool("coffer_search_tokens", json!({"query":term}))
            .await?;
        let rows = result["tokens"].as_array().ok_or(Failure::Provider)?;
        let exact: Vec<_> = rows
            .iter()
            .filter(|t| {
                t["mint"] == term
                    || t["symbol"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(term))
            })
            .collect();
        if exact.is_empty() {
            return Ok("No exact Coffer token match. No pools shown.".into());
        }
        if exact.len() != 1
            || result["totalMatches"]
                .as_u64()
                .is_some_and(|n| n > rows.len() as u64)
        {
            return Ok("Ambiguous token. Provide the full mint.".into());
        }
        let mint = exact[0]["mint"]
            .as_str()
            .filter(|v| v.parse::<Pubkey>().is_ok())
            .ok_or(Failure::Provider)?;
        let pools = self
            .tool("coffer_list_pools", json!({"tokens":[mint],"limit":3}))
            .await?;
        let mut lines = vec![];
        for p in pools["pools"]
            .as_array()
            .ok_or(Failure::Provider)?
            .iter()
            .take(3)
        {
            let address = p["address"]
                .as_str()
                .filter(|v| v.parse::<Pubkey>().is_ok())
                .ok_or(Failure::Provider)?;
            let info = self
                .tool("coffer_get_pool", json!({"pool":address}))
                .await?;
            if info["address"] == address
                && info["tokens"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|t| t["mint"] == mint))
            {
                lines.push(format!(
                    "{} · TVL {}\n{address}",
                    label(&info["name"]),
                    usd(&info["tvlUsd"])
                ));
            }
        }
        if lines.is_empty() {
            return Ok("No verified pools for this mint.".into());
        }
        Ok(format!("Coffer · {mint}\n{}", lines.join("\n")))
    }

    async fn coffer_positions(&self, owner: &str) -> Result<String> {
        let v = self
            .tool("coffer_get_wallet_positions", json!({"wallet":owner}))
            .await?;
        if v["wallet"] != owner {
            return Err(Failure::Provider);
        }
        let items = v["positions"]
            .as_array()
            .ok_or(Failure::Provider)?
            .iter()
            .map(|p| {
                let name = p
                    .get("poolName")
                    .or_else(|| p.get("name"))
                    .unwrap_or(&p["pool"]);
                format!("{} · {}", label(name), usd(&p["valueUsd"]))
            })
            .collect();
        Ok(summarize(
            &format!("Coffer · {}", usd(&v["totalValueUsd"])),
            items,
        ))
    }

    pub async fn kamino(&self, owner: &str, market: Option<&str>) -> Result<String> {
        let market = market.unwrap_or(PRIMARY);
        market.parse::<Pubkey>().map_err(|_| Failure::Invalid)?;
        let req = self.http.get(format!(
            "{}/kamino-market/{market}/users/{owner}/obligations",
            self.kamino_url
        ));
        let v = parse(&read(req, 524288).await?)?;
        let mut items = vec![];
        for row in v.as_array().ok_or(Failure::Provider)? {
            let state = row.get("state").unwrap_or(row);
            if state["owner"] != owner || state["lendingMarket"] != market {
                return Err(Failure::Provider);
            }
            let scaled = |field: &str| {
                state[field]
                    .as_str()
                    .and_then(|n| n.parse::<u128>().ok())
                    .map(|sf| format!("${:.2}", sf as f64 / ((1u128 << 60) as f64)))
                    .unwrap_or_else(|| "unknown".into())
            };
            items.push(format!(
                "Deposits {} · Debt {}",
                scaled("depositedValueSf"),
                scaled("borrowedAssetsMarketValueSf")
            ));
        }
        Ok(summarize(&format!("Kamino · market {market}"), items))
    }

    async fn dex_positions(&self, owner: &str) -> Result<String> {
        let key = self.vybe_key.as_deref().ok_or(Failure::Unavailable)?;
        let req = self
            .http
            .get(format!("{}/{owner}/defi-positions", self.vybe_url))
            .header("X-API-Key", key);
        let v = parse(&read(req, 1_048_576).await?)?;
        let items = v["data"]["portfolio"]
            .as_array()
            .ok_or(Failure::Provider)?
            .iter()
            .map(|p| {
                format!(
                    "{} · {} · {}",
                    label(&p["platformId"]),
                    label(&p["type"]),
                    usd(&p["value"])
                )
            })
            .collect();
        Ok(summarize("Vybe · indexed protocols", items))
    }

    pub async fn positions(&self, owner: &str) -> String {
        let (a, b, c) = tokio::join!(
            self.coffer_positions(owner),
            self.kamino(owner, None),
            self.dex_positions(owner)
        );
        [
            a.inspect_err(|_| self.monitor.fault("mcp"))
                .unwrap_or_else(|_| "Coffer unavailable".into()),
            b.inspect_err(|_| self.monitor.fault("kamino"))
                .unwrap_or_else(|_| "Kamino primary market unavailable".into()),
            c.inspect_err(|_| {
                if self.vybe_key.is_some() {
                    self.monitor.fault("vybe")
                }
            })
            .unwrap_or_else(|_| "Other indexed positions unavailable".into()),
        ]
        .join("\n\n")
    }
}
