//! Asset price movements only. Wallet balances, transfers and cost basis do not enter this calculation.
use crate::{
    prices::{decimal, identifier, price_units, PRICE_SCALE},
    upstream::read,
    Services,
};
use num_bigint::BigUint;
use serde::Deserialize;
use serde_json::{json, value::RawValue, Value};
use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const DAY: u64 = 86_400;
const HOUR: u64 = 3_600;
const MAX_IDS: usize = 30;

#[derive(Deserialize)]
struct Feed<'a> {
    #[serde(borrow)]
    coins: HashMap<String, &'a RawValue>,
}

#[derive(Deserialize)]
struct Historical<'a> {
    #[serde(borrow)]
    price: &'a RawValue,
    confidence: f64,
    timestamp: u64,
    decimals: Option<u8>,
}

struct Current<'a> {
    asset: &'a Value,
    at: u64,
    decimals: u8,
    price: BigUint,
}

impl<'a> Current<'a> {
    fn from_row(row: &'a Value, now: u64) -> Option<Self> {
        let at = row["priceAt"].as_u64()?;
        if at < now.saturating_sub(HOUR) || at > now.saturating_add(60) {
            return None;
        }
        let text = row["priceUsd"].as_str()?;
        // price_units expects a JSON numeral, including for the decimal strings in the portfolio.
        serde_json::from_str::<&RawValue>(text).ok()?;
        Some(Self {
            asset: row.get("asset")?,
            at,
            decimals: u8::try_from(row["decimals"].as_u64()?).ok()?,
            price: price_units(text)?,
        })
    }

    fn change(&self, raw: &RawValue, target: u64) -> Option<Value> {
        let past: Historical = serde_json::from_str(raw.get()).ok()?;
        if past.timestamp.abs_diff(target) > HOUR
            || past.timestamp.abs_diff(self.at.checked_sub(DAY)?) > HOUR
            || !(0.5..=1.0).contains(&past.confidence)
            || past.decimals.is_some_and(|n| n != self.decimals)
        {
            return None;
        }
        let then = price_units(past.price.get())?;
        // Round the absolute change to the nearest basis point before applying
        // its sign. Only the small final display percentage uses floating point.
        let (delta, sign) = if self.price < then {
            (&then - &self.price, -1)
        } else {
            (&self.price - &then, 1)
        };
        let bps = i32::try_from((delta * 10_000u32 + &then / 2u8) / &then).ok()?;
        let usd = decimal(&then, PRICE_SCALE);
        Some(json!({
            "asset":self.asset, "priceThenUsd":usd.trim_end_matches('0').trim_end_matches('.'),
            "thenAt":past.timestamp, "changePct":f64::from(sign * bps) / 100.0
        }))
    }
}

async fn items(s: &Services, evm: bool, rows: &[Value]) -> Option<Vec<Value>> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let target = now.checked_sub(DAY)?;
    let mut ids = Vec::new();
    let mut quotes = Vec::new();
    for row in rows {
        let Some(id) = identifier(row, evm) else {
            continue;
        };
        if ids.contains(&id) {
            continue;
        }
        if let Some(quote) = Current::from_row(row, now) {
            ids.push(id);
            quotes.push(quote);
            if ids.len() == MAX_IDS {
                break;
            }
        }
    }
    if ids.is_empty() {
        return None;
    }
    let url = format!("{}/{target}/{}", s.history_url, ids.join(","));
    let body = tokio::time::timeout(Duration::from_millis(2500), read(s.http.get(url), 65_536))
        .await
        .ok()?
        .ok()?;
    let feed: Feed = serde_json::from_str(&body).ok()?;
    Some(
        ids.iter()
            .zip(quotes)
            .filter_map(|(id, quote)| quote.change(feed.coins.get(id)?, target))
            .collect(),
    )
}

pub(crate) async fn changes(s: &Services, evm: bool, rows: &[Value]) -> Value {
    let items = items(s, evm, rows).await.unwrap_or_default();
    json!({"type":"priceChanges","periodHours":24,"items":items})
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::Path,
        http::{HeaderMap, Uri},
        routing::get,
        Router,
    };
    use std::sync::{Arc, Mutex};

    const SOL: &str = "solana:So11111111111111111111111111111111111111112";
    const AVAX: &str = "coingecko:avalanche-2";
    const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    fn row(asset: Value, program: &str, decimals: u8, price: &str) -> Value {
        json!({
            "program":program,"asset":asset,"decimals":decimals,"flagged":false,
            "priceUsd":price,"priceAt":now(),"amount":"123456789987654321",
            "owner":"wallet-must-not-leak","symbol":"display-only"
        })
    }

    fn contract(n: u32) -> Value {
        row(json!(format!("0x{n:040X}")), "erc20", 6, "1.25")
    }

    async fn fixture(
        reply: impl Fn(u64, &str) -> String + Clone + Send + Sync + 'static,
    ) -> (Services, Arc<Mutex<Vec<Uri>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let records = calls.clone();
        let router = Router::new().route(
            "/history/{target}/{ids}",
            get(
                move |Path((target, ids)): Path<(u64, String)>, uri: Uri, headers: HeaderMap| {
                    assert!(headers.get("authorization").is_none());
                    assert!(headers.get("x-api-key").is_none());
                    records.lock().unwrap().push(uri);
                    let body = reply(target, &ids);
                    async move { body }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut service = Services::production(
            crate::model::Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        );
        service.history_url = format!("http://{}/history", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (service, calls)
    }

    #[tokio::test]
    async fn only_asset_ids_leave_the_server_and_changes_are_signed() {
        let (s,calls) = fixture(|target, _| {
            let mut coins=json!({});
            coins[SOL]=json!({"price":80,"confidence":0.97,"timestamp":target-4,"decimals":9,"symbol":"untrusted"});
            coins[&format!("solana:{USDC}")]=json!({"price":1,"confidence":1,"timestamp":target,"decimals":6});
            coins[AVAX]=json!({"price":5,"confidence":1,"timestamp":target});
            json!({"coins":coins}).to_string()
        }).await;
        let rows = [
            row(Value::Null, "native", 9, "72"),
            row(json!(&SOL[7..]), "spl", 9, "72"),
            row(json!(USDC), "spl", 6, "1.00005"),
        ];
        let before = now() - DAY;
        let data = changes(&s, false, &rows).await;
        let after = now() - DAY;
        let avax = changes(&s, true, &[row(Value::Null, "native", 18, "5")]).await;
        let requests = calls.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let target = data["items"][1]["thenAt"].as_u64().unwrap();
        assert!((before..=after).contains(&target));
        assert_eq!(
            requests[0].to_string(),
            format!("/history/{target}/{SOL},solana:{USDC}")
        );
        assert_eq!(
            data,
            json!({"type":"priceChanges","periodHours":24,"items":[
                {"asset":null,"priceThenUsd":"80","thenAt":target-4,"changePct":-10.0},
                {"asset":USDC,"priceThenUsd":"1","thenAt":target,"changePct":0.01}
            ]})
        );
        assert_eq!(avax["items"][0]["changePct"], 0.0);
        assert!(requests[1].path().ends_with(AVAX));
    }

    #[tokio::test]
    async fn skips_invalid_quotes_and_caps_one_request_at_thirty_unique_ids() {
        let (s, calls) = fixture(|target, ids| {
            let mut coins = json!({});
            for id in ids.split(',') {
                coins[id] = json!({"price":1,"timestamp":target,"confidence":0.5});
            }
            json!({"coins":coins}).to_string()
        })
        .await;
        let mut rows = vec![Value::Null];
        for (field, invalid) in [
            ("flagged", json!(true)),
            ("asset", json!("../../?wallet=yes")),
            ("program", json!("token2022")),
            ("priceAt", json!(now() - 3601)),
            ("priceAt", json!(now() + 120)),
            ("priceAt", Value::Null),
            ("priceUsd", json!("0")),
            ("priceUsd", json!("-1")),
            ("priceUsd", json!("1.")),
            ("priceUsd", Value::Null),
            ("decimals", json!(256)),
        ] {
            let mut bad = contract(99);
            bad[field] = invalid;
            rows.push(bad);
        }
        let empty = json!({"type":"priceChanges","periodHours":24,"items":[]});
        assert_eq!(changes(&s, true, &rows).await, empty);
        assert!(calls.lock().unwrap().is_empty());
        rows.push(contract(1));
        rows.extend((1..=35).map(contract));
        let data = changes(&s, true, &rows).await;
        let items = data["items"].as_array().unwrap();
        assert_eq!(items.len(), 30);
        assert_eq!(items[29]["asset"], contract(30)["asset"]);
        assert_eq!(items[0]["changePct"], 25.0);
        let requests = calls.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let ids = (1..=30)
            .map(|id| format!("avax:0x{id:040x}"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(requests[0].path().ends_with(&ids));
        assert!(requests[0].query().is_none());
    }

    #[tokio::test]
    async fn missing_invalid_and_oversized_feeds_produce_empty_items() {
        for body in [
            "bad".to_owned(),
            "x".repeat(65_537),
            r#"{"coins":{}}"#.into(),
            r#"{"coins":{"coingecko:avalanche-2":false}}"#.into(),
        ] {
            let (s, calls) = fixture(move |_, _| body.clone()).await;
            let data = changes(&s, true, &[row(Value::Null, "native", 18, "5")]).await;
            assert_eq!(
                data,
                json!({"type":"priceChanges","periodHours":24,"items":[]})
            );
            assert_eq!(calls.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn exact_prices_signed_rounding_and_timestamp_sanity() {
        let target = 100_000;
        let mut r = contract(11);
        r["priceAt"] = json!(target + DAY);
        r["priceUsd"] = json!("0.99995");
        let current = Current::from_row(&r, target + DAY).unwrap();
        let base = json!({"price":1,"timestamp":target,"confidence":0.99,"decimals":6});
        let change =
            |data: Value| current.change(&RawValue::from_string(data.to_string()).unwrap(), target);
        assert_eq!(change(base.clone()).unwrap()["changePct"], -0.01);
        let exact=RawValue::from_string(r#"{"price":9.99950000000000000000000000000000001e-1,"timestamp":100000,"confidence":1}"#.into()).unwrap();
        let past = current.change(&exact, target).unwrap();
        assert_eq!(
            past["priceThenUsd"],
            "0.999950000000000000000000000000000001"
        );
        assert_eq!(past["changePct"], 0.0);
        for (key, bad) in [
            ("price", json!("1")),
            ("price", json!(0)),
            ("price", json!(-1)),
            ("price", json!(1.1e9)),
            ("price", json!(1e-37)),
            ("price", json!(1e-30)),
            ("confidence", json!(1.01)),
            ("confidence", json!(0.499)),
            ("timestamp", json!(target - HOUR - 1)),
            ("timestamp", json!(target + HOUR + 1)),
            ("timestamp", json!(u64::MAX)),
            ("decimals", json!(9)),
        ] {
            let mut data = base.clone();
            data[key] = bad;
            assert!(change(data).is_none());
        }
        let mut earlier = r.clone();
        earlier["priceAt"] = json!(target + DAY - HOUR);
        let earlier = Current::from_row(&earlier, target + DAY).unwrap();
        let late = RawValue::from_string(r#"{"price":1,"timestamp":100001,"confidence":1}"#.into())
            .unwrap();
        assert!(earlier.change(&late, target).is_none());
    }
}
