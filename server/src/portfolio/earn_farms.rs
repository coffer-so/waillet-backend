//! Kamino OpenAPI KvaultUserPositions. SDK 14.1.1 vault.ts
//! getUserSharesBalanceAllVaults returns human vault-share units, including
//! vaultFarm and firstLossCapitalFarm. Only stakedShares are additional here.
//! Neither wallet receipts nor queued underlying tokens belong in this amount.
use crate::{
    prices::decimal,
    upstream::{parse, read},
    Failure, Result, Services,
};
use num_bigint::BigUint;
use serde_json::{json, Value};
use solana_pubkey::Pubkey;
use std::collections::BTreeSet;

// Allow both a scaled 18-decimal farm stake and up to 18 mint decimals.
// Decimal.js can serialize small positions in scientific notation.
const SCALE: usize = 36;
fn shares(value: &Value) -> Result<BigUint> {
    let v = value
        .as_str()
        .filter(|v| v.len() <= 64)
        .ok_or(Failure::Provider)?;
    let (mantissa, exponent) = v.split_once(['e', 'E']).unwrap_or((v, "0"));
    let (whole, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty()
        || mantissa.ends_with('.')
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return Err(Failure::Provider);
    }
    let fraction = frac.trim_end_matches('0');
    let exponent = exponent.parse::<i16>().map_err(|_| Failure::Provider)?;
    let shift = SCALE as i32 + i32::from(exponent) - fraction.len() as i32;
    if !(0..=SCALE as i32 + 19).contains(&shift) {
        return Err(Failure::Provider);
    }
    let digits = format!("{whole}{fraction}")
        .parse::<BigUint>()
        .map_err(|_| Failure::Provider)?;
    let result = digits * BigUint::from(10u8).pow(shift as u32);
    if result > BigUint::from(u64::MAX) * BigUint::from(10u8).pow(SCALE as u32) {
        return Err(Failure::Provider);
    }
    Ok(result)
}

fn matches_owner(row: &Value, owner: &str) -> bool {
    [
        "owner",
        "ownerAddress",
        "user",
        "userPubkey",
        "userAddress",
        "wallet",
        "walletAddress",
        "walletPubkey",
    ]
    .iter()
    .all(|field| row.get(*field).is_none_or(|v| v == owner))
}

fn positions(data: &Value, owner: &Pubkey) -> Result<Value> {
    let list = data
        .as_array()
        .filter(|l| l.len() <= 256)
        .ok_or(Failure::Provider)?;
    let owner = owner.to_string();
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    let mut partial = false;
    for item in list {
        let vault = item["vaultAddress"]
            .as_str()
            .and_then(|v| v.parse::<Pubkey>().ok())
            .ok_or(Failure::Provider)?;
        if vault == Pubkey::default()
            || !seen.insert(vault)
            || !matches_owner(item, &owner)
            || !matches_owner(&item["queued"], &owner)
        {
            return Err(Failure::Provider);
        }
        let staked = shares(&item["stakedShares"])?;
        if &staked + shares(&item["unstakedShares"])? != shares(&item["totalShares"])? {
            return Err(Failure::Provider);
        }
        // Open withdrawal tickets are denominated in underlying tokens. Never
        // present them as shares. Errors can mean the ticket index is lagging.
        partial |= item.get("queued") != Some(&Value::Null)
            || item
                .get("errors")
                .is_some_and(|v| v.as_array().is_none_or(|errors| !errors.is_empty()));
        if staked.bits() == 0 {
            continue;
        }
        if rows.len() == 48 {
            partial = true;
            continue;
        }
        let number = decimal(&staked, SCALE);
        let amount = number.trim_end_matches('0').trim_end_matches('.');
        rows.push(json!({"vault":vault.to_string(),"amount":amount}));
    }
    Ok(json!({"count":rows.len(),"partial":partial,"rows":rows}))
}

pub(crate) async fn load(s: &Services, owner: &Pubkey) -> Result<Value> {
    let request = s
        .http
        .get(format!("{}/kvaults/users/{owner}/positions", s.kamino_url));
    positions(&parse(&read(request, 262_144).await?)?, owner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Json, Router};
    const OWNER: Pubkey = Pubkey::new_from_array([18; 32]);
    const VAULT: &str = "HDsayqAsDWy3QvANGqh2yNraqcD8Fnjgh73Mhb3WRS5E";

    fn entry() -> Value {
        json!({"vaultAddress":VAULT,"stakedShares":"1.250","unstakedShares":"4.5","totalShares":"5.75","queued":null})
    }

    #[tokio::test]
    async fn wallet_route_returns_only_staked_shares() {
        let path = format!("/kvaults/users/{OWNER}/positions");
        let routes = Router::new().route(&path, get(|| async { Json(json!([entry()])) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile =
            crate::model::Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap();
        let mut s = Services::production(profile);
        s.kamino_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        assert_eq!(
            load(&s, &OWNER).await.unwrap(),
            json!({"count":1,"partial":false,"rows":[{"vault":VAULT,"amount":"1.25"}]})
        );
    }

    #[test]
    fn exact_decimal_sum_or_reject() {
        let mut row = entry();
        row["stakedShares"] = json!("1e-9");
        row["unstakedShares"] = json!("9007199254.000000001");
        row["totalShares"] = json!("9007199254.000000002");
        assert_eq!(
            positions(&json!([row]), &OWNER).unwrap()["rows"][0]["amount"],
            "0.000000001"
        );
        row["totalShares"] = json!("9007199254.000000003");
        assert!(positions(&json!([row]), &OWNER).is_err());
        for v in [
            json!(-1),
            json!(""),
            json!("-1"),
            json!("1.2.3"),
            json!("1e-37"),
            json!("1e9999"),
            json!("18446744073709551616"),
            json!("NaN"),
        ] {
            assert!(shares(&v).is_err());
        }
    }

    #[test]
    fn no_double_count_or_foreign_data_and_queue_is_partial() {
        let mut row = entry();
        row["stakedShares"] = json!("0");
        row["totalShares"] = row["unstakedShares"].clone();
        assert_eq!(
            positions(&json!([row]), &OWNER).unwrap(),
            json!({"count":0,"partial":false,"rows":[]})
        );
        row["queued"] = json!({"tokenAmount":"12","usd":null,"apy":null});
        assert_eq!(
            positions(&json!([row]), &OWNER).unwrap(),
            json!({"count":0,"partial":true,"rows":[]})
        );
        row = entry();
        row["errors"] = json!([{"code":"do-not-echo"}]);
        let result = positions(&json!([row]), &OWNER).unwrap();
        assert_eq!(result["partial"], true);
        assert!(!result.to_string().contains("do-not-echo"));
        assert!(positions(&json!([row, row]), &OWNER).is_err());
        for key in ["user", "owner", "walletAddress", "vaultAddress"] {
            let mut bad = entry();
            bad[key] = json!("other");
            assert!(positions(&json!([bad]), &OWNER).is_err());
        }
    }
}
