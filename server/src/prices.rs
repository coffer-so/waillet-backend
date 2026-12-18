//! Optional portfolio valuation. Quotes never enter the transaction builders.
use crate::{upstream::read, Services};
use num_bigint::BigUint;
use serde::Deserialize;
use serde_json::{value::RawValue, Value};
use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const SOL: &str = "solana:So11111111111111111111111111111111111111112";
const AVAX: &str = "coingecko:avalanche-2";
const BATCH: usize = 45;
pub(crate) const PRICE_SCALE: usize = 36;
// Use a common scale for all products, including tokens with u8::MAX decimals.
const VALUE_SCALE: usize = PRICE_SCALE + u8::MAX as usize;

#[derive(Deserialize)]
struct Feed<'a> {
    #[serde(borrow)]
    coins: HashMap<String, &'a RawValue>,
}

#[derive(Deserialize)]
struct Quote<'a> {
    #[serde(borrow)]
    price: &'a RawValue,
    confidence: f64,
    timestamp: u64,
    decimals: Option<u8>,
    symbol: Option<String>,
}

pub(crate) fn identifier(row: &Value, evm: bool) -> Option<String> {
    if row["flagged"] != false {
        return None;
    }
    let asset = row.get("asset")?;
    match (evm, row["program"].as_str()?) {
        (_, "native") if asset.is_null() => Some(if evm { AVAX } else { SOL }.to_owned()),
        (true, "erc20") => {
            let hex = asset.as_str()?.strip_prefix("0x")?;
            (hex.len() == 40
                && hex.bytes().all(|c| c.is_ascii_hexdigit())
                && hex.bytes().any(|c| c != b'0'))
            .then(|| format!("avax:0x{}", hex.to_ascii_lowercase()))
        }
        (false, "spl" | "token2022") => {
            let mint = asset.as_str()?.parse::<solana_pubkey::Pubkey>().ok()?;
            Some(format!("solana:{mint}"))
        }
        _ => None,
    }
}

fn pow10(places: usize) -> BigUint {
    BigUint::from(10u8).pow(places as u32)
}

// RawValue preserves the provider's JSON numeral, including scientific notation.
pub(crate) fn price_units(raw: &str) -> Option<BigUint> {
    if raw.len() > 80 || !raw.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let (mantissa, exponent) = raw.split_once(['e', 'E']).unwrap_or((raw, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let fraction = fraction.trim_end_matches('0');
    let shift =
        PRICE_SCALE as i32 + i32::from(exponent.parse::<i16>().ok()?) - fraction.len() as i32;
    if !(0..=PRICE_SCALE as i32 + 9).contains(&shift) {
        return None;
    }
    let units = format!("{whole}{fraction}").parse::<BigUint>().ok()? * pow10(shift as usize);
    (units.bits() > 0 && units <= pow10(PRICE_SCALE + 9)).then_some(units)
}

pub(crate) fn decimal(units: &BigUint, places: usize) -> String {
    let mut digits = format!("{units:0width$}", width = places + 1);
    digits.insert(digits.len() - places, '.');
    digits
}

fn dollars(value: &BigUint) -> String {
    let scale = pow10(VALUE_SCALE - 2);
    decimal(&((value + &scale / 2u8) / scale), 2)
}

async fn fetch(s: &Services, ids: &[String]) -> HashMap<String, Box<RawValue>> {
    let mut prices = HashMap::new();
    if ids.is_empty() {
        return prices;
    }
    let request = s.http.get(format!("{}/{}", s.prices_url, ids.join(",")));
    let Ok(Ok(body)) =
        tokio::time::timeout(Duration::from_millis(2500), read(request, 65_536)).await
    else {
        return prices;
    };
    if let Ok(mut feed) = serde_json::from_str::<Feed>(&body) {
        for id in ids {
            if let Some(raw) = feed.coins.remove(id) {
                prices.insert(id.clone(), raw.to_owned());
            }
        }
    }
    prices
}

fn apply_quote(row: &mut Value, raw: &RawValue, now: u64) -> Option<BigUint> {
    let q: Quote = serde_json::from_str(raw.get()).ok()?;
    let decimals = u8::try_from(row["decimals"].as_u64()?).ok()?;
    if q.timestamp < now.saturating_sub(3600)
        || q.timestamp > now.saturating_add(60)
        || !(0.5..=1.0).contains(&q.confidence)
        || q.decimals.is_some_and(|d| d != decimals)
    {
        return None;
    }
    let text = row["amount"].as_str()?;
    if text.len() > 78 || !text.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let amount = text.parse::<BigUint>().ok()?;
    if amount.bits() > 256 {
        return None;
    }
    let price = price_units(q.price.get())?;
    let value = &price * amount * pow10(usize::from(u8::MAX - decimals));
    let usd = decimal(&price, PRICE_SCALE);
    row["priceUsd"] = usd.trim_end_matches('0').trim_end_matches('.').into();
    row["priceAt"] = q.timestamp.into();
    row["valueUsd"] = dollars(&value).into();
    if row["symbol"].is_null() {
        if let Some(symbol) = q
            .symbol
            .filter(|s| (1..=12).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            row["symbol"] = symbol.into();
        }
    }
    Some(value)
}

pub(crate) async fn price_rows(s: &Services, rows: &mut [Value], evm: bool) -> Option<String> {
    let mut ids = Vec::new();
    for row in rows.iter_mut().filter(|r| r.is_object()) {
        row["priceUsd"] = Value::Null;
        row["priceAt"] = Value::Null;
        row["valueUsd"] = Value::Null;
        if ids.len() < 3 * BATCH {
            if let Some(id) = identifier(row, evm) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    let mut batches = ids.chunks(BATCH);
    let (mut prices, second, third) = tokio::join!(
        fetch(s, batches.next().unwrap_or_default()),
        fetch(s, batches.next().unwrap_or_default()),
        fetch(s, batches.next().unwrap_or_default()),
    );
    prices.extend(second);
    prices.extend(third);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let mut total = BigUint::default();
    let mut all_zero = true;
    for row in rows {
        all_zero &= row["amount"] == "0";
        let Some(id) = identifier(row, evm) else {
            continue;
        };
        if let Some(value) = prices.get(&id).and_then(|q| apply_quote(row, q, now)) {
            total += value;
        }
    }
    (all_zero || total.bits() > 0).then(|| dollars(&total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Path, routing::get, Router};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    type Calls = Arc<Mutex<Vec<String>>>;

    async fn fixture() -> (Services, Calls) {
        let calls = Calls::default();
        let log = calls.clone();
        let router = Router::new().route(
            "/prices/{ids}",
            get(move |Path(ids): Path<String>| async move {
                log.lock().unwrap().push(ids.clone());
                let time = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                let mut coins = json!({});
                for id in ids.split(',') {
                    let mut quote =
                        json!({"price":1.005,"symbol":"Coin","timestamp":time,"confidence":0.95});
                    if id == SOL {
                        quote["decimals"] = 9.into();
                    }
                    if id == AVAX {
                        quote["timestamp"] = (time - 4000).into();
                    }
                    coins[id] = quote;
                }
                axum::Json(json!({"coins":coins}))
            }),
        );
        let router = router.route("/malformed/{ids}", get(|| async { "not a price feed" }));
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = Services::production(
            crate::model::Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        );
        s.prices_url = format!("http://{}/prices", tcp.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(tcp, router).await.unwrap() });
        (s, calls)
    }

    fn token(n: u32) -> Value {
        json!({"symbol":null, "asset":format!("0x{n:040X}"),"amount":"1000000",
               "program":"erc20","decimals":6,"flagged":false})
    }

    #[tokio::test]
    async fn stale_flagged_and_malformed_assets_stay_unknown() {
        let (s, calls) = fixture().await;
        let mut rows = [
            json!({"symbol":"AVAX", "asset":null,"amount":"1","program":"native","decimals":18,"flagged":false}),
            token(10),
            token(11),
            token(12),
        ];
        rows[2]["flagged"] = true.into();
        rows[3]["asset"] = "0x00000000000000000000000000000000000000/?".into();
        assert_eq!(
            price_rows(&s, &mut rows, true).await.as_deref(),
            Some("1.01")
        );
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            [format!("{AVAX},avax:0x{:040x}", 10)]
        );
        assert_eq!(rows[1]["priceUsd"], "1.005");
        assert_eq!(rows[1]["valueUsd"], "1.01");
        assert!(rows[1]["priceAt"].is_u64());
        assert_eq!(rows[1]["symbol"], "Coin");
        for i in [0, 2, 3] {
            for field in ["priceUsd", "valueUsd", "priceAt"] {
                assert_eq!(rows[i].get(field), Some(&Value::Null));
            }
        }
        rows[1]["amount"] = "0".into();
        assert_eq!(price_rows(&s, &mut rows, true).await, None);
        for row in &mut rows {
            row["amount"] = "0".into();
        }
        assert_eq!(
            price_rows(&s, &mut rows, true).await.as_deref(),
            Some("0.00")
        );
    }

    #[tokio::test]
    async fn sol_and_wrapped_sol_share_one_price_and_round_once() {
        let (s, calls) = fixture().await;
        let mut rows = [
            json!({"symbol":"SOL","asset":null,"amount":"1000000000","program":"native","decimals":9,"flagged":false}),
            json!({"symbol":"WSOL","asset":&SOL[7..],"amount":"1000000000","program":"spl","decimals":9,"flagged":false}),
        ];
        assert_eq!(
            price_rows(&s, &mut rows, false).await.as_deref(),
            Some("2.01")
        );
        assert_eq!(calls.lock().unwrap().as_slice(), [SOL]);
        assert_eq!(rows[0]["symbol"], "SOL");
        assert_eq!(rows[1]["symbol"], "WSOL");
        let mut broken = s;
        broken.prices_url.push_str("/bad");
        assert_eq!(price_rows(&broken, &mut rows, false).await, None);
        assert!(rows[0]["valueUsd"].is_null());
        broken.prices_url = broken.prices_url.replace("/prices/bad", "/malformed");
        assert_eq!(price_rows(&broken, &mut rows, false).await, None);
    }

    #[tokio::test]
    async fn requests_have_fixed_batch_and_total_limits() {
        let (s, calls) = fixture().await;
        let mut rows = (1..=136).map(token).collect::<Vec<_>>();
        assert_eq!(
            price_rows(&s, &mut rows, true).await.as_deref(),
            Some("135.68")
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(calls.iter().all(|ids| ids.split(',').count() == 45));
        assert!(rows[135]["priceAt"].is_null());
    }

    #[tokio::test]
    async fn malformed_and_cross_chain_ids_are_never_sent() {
        let (s, calls) = fixture().await;
        let mut rows = [
            token(1),
            json!({"asset":"../../?token", "program":"token2022","flagged":false}),
            json!({"asset":"?", "program":"native","flagged":false}),
            Value::Null,
        ];
        assert_eq!(price_rows(&s, &mut rows, false).await, None);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn invalid_quantities_and_out_of_range_decimals_are_never_priced() {
        let raw =
            RawValue::from_string(r#"{"price":1,"confidence":1,"timestamp":9001}"#.into()).unwrap();
        let mut row = token(1);
        for amount in [
            "".into(),
            "1.5".into(),
            "-1".into(),
            "9".repeat(78),
            "1".repeat(79),
        ] {
            row["amount"] = amount.into();
            assert!(apply_quote(&mut row, &raw, 9001).is_none());
        }
        row["amount"] = "1".into();
        row["decimals"] = 256.into();
        assert!(apply_quote(&mut row, &raw, 9001).is_none());
        row["decimals"] = 255.into();
        assert_eq!(apply_quote(&mut row, &raw, 9001), Some(pow10(PRICE_SCALE)));
        assert_eq!(row["valueUsd"], "0.00");
    }

    #[test]
    fn exact_numerals_and_untrusted_metadata() {
        let mut row = token(1);
        row["amount"] = "100000000000000000000000000".into();
        let raw = RawValue::from_string(r#"{"price":1.234567890123456789e-2,"confidence":1,"timestamp":9001,"symbol":"<script>"}"#.into()).unwrap();
        apply_quote(&mut row, &raw, 9001).unwrap();
        assert_eq!(row["priceUsd"], "0.01234567890123456789");
        assert_eq!(row["valueUsd"], "1234567890123456789.00");
        assert!(row["symbol"].is_null());
        for (key, value) in [
            ("price", json!(-1)),
            ("price", json!(0)),
            ("price", json!(1.1e9)),
            ("price", json!("1")),
            ("price", json!(1e-37)),
            ("decimals", json!(8)),
            ("confidence", json!(0.1)),
            ("confidence", json!(1.01)),
            ("timestamp", json!(9062)),
        ] {
            let mut bad = json!({"price":1,"timestamp":9001,"confidence":1});
            bad[key] = value;
            let raw = RawValue::from_string(bad.to_string()).unwrap();
            assert!(apply_quote(&mut token(1), &raw, 9001).is_none());
        }
    }
}
