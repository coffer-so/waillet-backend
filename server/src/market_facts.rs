//! Public Solana pool metrics. No free text, holder addresses or remote labels enter requests.
use crate::{agent::USDC, upstream::read, Services};
use serde_json::{json, Value};
use solana_pubkey::Pubkey;
use std::time::{Duration, SystemTime};
use tokio::time::{timeout_at, Instant};

const SOL: &str = "So11111111111111111111111111111111111111112";
const USDT: &str = "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB";
const CBBTC: &str = "cbbtcf3aa214zXHbiAZQwf4122FBYbraNdFqgw4iMij";
// Canonical DLMM token X/Y order. The pair is the same when typed in reverse.
const MINTS: [(&str, &str); 4] = [
    ("cbBTC", CBBTC),
    ("SOL", SOL),
    ("USDT", USDT),
    ("USDC", USDC),
];
const LIMIT: usize = 10;
const MAX_USD: f64 = 1e15;

struct Request<'a> {
    pair: Option<[&'static str; 2]>,
    pool: Option<&'a str>,
    example: bool,
    coffer: bool,
    meteora: bool,
}

fn public_key(key: &str) -> bool {
    key.parse::<Pubkey>().is_ok_and(|k| k != Pubkey::default())
}

fn is_pool(word: &str) -> bool {
    matches!(
        word,
        "pool"
            | "pools"
            | "index"
            | "пул"
            | "пула"
            | "пулы"
            | "пуле"
            | "пулов"
            | "индекс"
            | "индекса"
    )
}

fn request(text: &str) -> Option<Request<'_>> {
    let lower = text.to_lowercase();
    if [
        "_",
        "wallet",
        "account",
        "holder",
        "owner",
        "portfolio",
        "my pool",
        "my address",
        "кошел",
        "владель",
        "аккаунт",
        "портфел",
        "мой пул",
        "мой адрес",
        "0x",
        "http:",
        "https:",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return None;
    }
    let coffer = lower.contains("coffer") || lower.contains("коффер") || lower.contains("кофер");
    let meteora = lower.contains("meteora") || lower.contains("метеор") || lower.contains("dlmm");
    let metric = [
        "apy",
        "apr",
        "tvl",
        "fee",
        "yield",
        "volume",
        "earns",
        "earnings",
        "returns",
        "how much liquidity",
        "deeper liquidity",
        "more liquidity",
        "stats",
        "metrics",
        "numbers",
        "цифр",
        "доход",
        "ставк",
        "комисс",
        "оборот",
        "объем",
        "объём",
        "заработ",
        "сколько ликвидност",
        "больше ликвидност",
        "статистик",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if !(coffer && meteora || metric) || lower.contains("damm") || lower.contains("usdc.e") {
        return None;
    }
    let mut mints = Vec::new();
    let mut pool = None;
    let mut context = false;
    let mut previous = String::new();
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let w = word.to_lowercase();
        context |= is_pool(&w);
        let mint = MINTS
            .iter()
            .find(|(symbol, key)| word.eq_ignore_ascii_case(symbol) || word == *key)
            .map(|p| p.1);
        if let Some(mint) = mint.or((w == "wsol").then_some(SOL)) {
            if !mints.contains(&mint) {
                mints.push(mint);
            }
        } else if word.len() >= 32 && word.is_ascii() {
            if !is_pool(&previous) || !public_key(word) || pool.replace(word).is_some() {
                return None;
            }
        } else if word.bytes().any(|b| b.is_ascii_alphabetic())
            && !NEUTRAL.split_ascii_whitespace().any(|term| term == w)
        {
            // An unrecognized ticker must not silently select SOL/USDC.
            return None;
        }
        previous = w;
    }
    if !(context || meteora || (coffer && !mints.is_empty())) {
        return None;
    }
    mints.sort_by_key(|mint| MINTS.iter().position(|(_, key)| key == mint));
    let example = mints.is_empty() && pool.is_none();
    // A product comparison is not a request for an arbitrary SOL/USDC
    // example. Leave qualitative questions to the documentation path.
    if example && !metric {
        return None;
    }
    let pair = match mints.as_slice() {
        [] if pool.is_some() => None,
        [] => Some([SOL, USDC]),
        [a, b] => Some([*a, *b]),
        _ => return None,
    };
    Some(Request {
        pair,
        pool,
        example,
        coffer: coffer || !meteora,
        meteora,
    })
}

// Unspecified-pair examples are reserved for recognized public market questions.
// English text and ticker symbols share the same alphabet.
const NEUTRAL: &str = "
    coffer meteora dlmm pool pools index indexes solana vs versus compare comparison compared
    comparing for on the a an is are in of at what which how much more better best higher
    lower why does can you with to and or between than as from this that these those about it
    s i my should would do if be me please show give real actual current live right now latest
    today by last over per past daily hours days day 24h 7d 1d h d 24hr apy apr tvl volume fee
    fees trading swap swaps lp yield yields returns return rates rate liquidity liquid numbers
    figures example examples data stats metrics statistics performance difference risks risk
    rewards earn earns earnings profitable profit against pair pairs token tokens asset assets
    onchain dex amm defi usd exact breakdown provide using total locked value deposits deposit
    investing invest provider providers explain concrete both annual annualized pays pay
    profitably potential gives any there specific include including calculate calculation
    estimated estimates take make costs cost only earning tell get use them makes different
    differences differ their actuals advantage advantages compares work works walletless
    choice choose pick where amount benchmark comparable directly percentage percent world
    realistic based look like currently find check up out performing typical recent facts raw
    factual focus split each basis side quantifiable back claim claims across other historical
    mainnet protocol protocols market markets highest deepest top zero impermanent loss il
    concentrated organic income incentives exactly say
";

fn asset(mint: &str) -> Value {
    let symbol = MINTS.iter().find(|(_, key)| *key == mint).map(|t| t.0);
    json!({"mint":mint,"symbol":symbol})
}

fn amount(v: &Value, max: f64) -> Option<f64> {
    v.as_f64().filter(|x| (0.0..=max).contains(x))
}

fn copy_metric(out: &mut Value, key: &str, v: &Value, max: f64) {
    if amount(v, max).is_some() {
        out[key] = v.clone();
    }
}

fn liquid<'a>(row: &'a Value, key: &str) -> Option<(&'a str, f64)> {
    let address = row["address"].as_str().filter(|v| public_key(v))?;
    let tvl = amount(&row[key], MAX_USD).filter(|n| *n > 0.0)?;
    Some((address, tvl))
}

fn coffer_pool(list: &Value) -> Option<&str> {
    let rows = list["pools"].as_array().filter(|a| a.len() <= LIMIT)?;
    rows.iter()
        .filter(|r| r["status"] == "active")
        .filter_map(|row| {
            let (address, tvl) = liquid(row, "tvlUsd")?;
            let n = row["tokens"].as_array()?.len();
            (2..=10).contains(&n).then_some((n == 2, tvl, address))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then(b.2.cmp(a.2)))
        .map(|p| p.2)
}

fn coffer_detail(row: &Value, id: &str, pair: Option<[&str; 2]>) -> Option<Value> {
    let (address, tvl) = liquid(row, "tvlUsd")?;
    if address != id
        || row["status"] != "active"
        || !matches!(
            (row["protocolVersion"].as_u64()?, row["programId"].as_str()?),
            (5, "8iQtGj9mcUfFUGaiCpPy89swC3s8YTC8FhVZWfgeZhwu")
                | (6, "6DhW1Ek5WLJSnFSpBBGYeVRbRiWtCXHbqyGJ6LcVZgH9")
        )
    {
        return None;
    }
    let tokens = row["tokens"]
        .as_array()
        .filter(|a| (2..=10).contains(&a.len()))?;
    let mut mints = Vec::new();
    for token in tokens {
        let mint = token["mint"].as_str()?;
        if !public_key(mint) || mints.contains(&mint) || token["active"] != true {
            return None;
        }
        mints.push(mint);
    }
    if pair.is_some_and(|p| p.iter().any(|mint| !mints.contains(mint))) {
        return None;
    }
    let mut out = json!({
        "address":address,"tvlUsd":tvl,
        "scope":if mints.len()>2 {"multi-asset basket, whole-pool metrics only"} else {"two-asset pool"},
        "assets":mints.iter().map(|m|asset(m)).collect::<Vec<_>>(),
        "apyReliable":row["apyReliable"]==true
    });
    copy_metric(&mut out, "volume24hUsd", &row["volume24hUsd"], MAX_USD);
    copy_metric(&mut out, "swapFeePct", &row["swapFeePct"], 100.0);
    if row["apyReliable"] == true {
        for field in ["apy24hPct", "apy7dPct"] {
            copy_metric(&mut out, field, &row[field], 1e6);
        }
    }
    Some(out)
}

async fn coffer(s: &Services, q: &Request<'_>) -> Option<Value> {
    if !q.coffer {
        return None;
    }
    let list;
    let id = if let Some(pool) = q.pool {
        pool
    } else {
        list = s
            .tool(
                "coffer_list_pools",
                json!({"tokens":q.pair?,"sortBy":"tvl","limit":LIMIT}),
            )
            .await
            .ok()?;
        coffer_pool(&list)?
    };
    let row = s.tool("coffer_get_pool", json!({"pool":id})).await.ok()?;
    coffer_detail(&row, id, q.pair)
}

fn dlmm(row: &Value, q: &Request<'_>) -> Option<Value> {
    let (address, tvl) = liquid(row, "tvl")?;
    if row["is_blacklisted"] != false || q.pool.is_some_and(|id| id != address) {
        return None;
    }
    let x = row["token_x"]["address"].as_str()?;
    let y = row["token_y"]["address"].as_str()?;
    if !public_key(x)
        || !public_key(y)
        || x == y
        || q.pair.is_some_and(|p| p != [x, y] && p != [y, x])
    {
        return None;
    }
    let mut out = json!({"address":address,"tvlUsd":tvl,"assets":[asset(x),asset(y)]});
    copy_metric(&mut out, "volume24hUsd", &row["volume"]["24h"], MAX_USD);
    copy_metric(&mut out, "fees24hUsd", &row["fees"]["24h"], MAX_USD);
    copy_metric(
        &mut out,
        "baseFeePct",
        &row["pool_config"]["base_fee_pct"],
        100.0,
    );
    copy_metric(&mut out, "dynamicFeePct", &row["dynamic_fee_pct"], 100.0);
    // Verify the 24h APY against daily fees. The API's 'apr' is a daily percentage.
    if let (Some(fees), Some(apy)) = (
        amount(&out["fees24hUsd"], MAX_USD),
        amount(&row["apy"], 1e6),
    ) {
        let implied = ((1.0 + fees / tvl).powi(365) - 1.0) * 100.0;
        if (implied - apy).abs() <= 0.01 {
            out["apy24hPct"] = json!(apy);
        }
    }
    Some(out)
}

async fn meteora(s: &Services, q: &Request<'_>) -> Option<Value> {
    if !q.meteora {
        return None;
    }
    let filter = if let Some(id) = q.pool {
        format!("pool_address={id}")
    } else {
        let [x, y] = q.pair?;
        format!("token_x={x} && token_y={y}")
    };
    let request = s.http.get(&s.meteora_url).query(&[
        ("page_size", "10"),
        ("sort_by", "tvl:desc"),
        ("filter_by", &format!("is_blacklisted=false && {filter}")),
    ]);
    let body = read(request, 65_536).await.ok()?;
    let page: Value = serde_json::from_str(&body).ok()?;
    let rows = page["data"].as_array().filter(|a| a.len() <= LIMIT)?;
    rows.iter().filter_map(|r| dlmm(r, q)).max_by(|a, b| {
        let tvl = |v: &Value| v["tvlUsd"].as_f64().unwrap_or_default();
        tvl(a)
            .total_cmp(&tvl(b))
            .then(b["address"].as_str().cmp(&a["address"].as_str()))
    })
}

pub(crate) async fn metrics(s: &Services, text: &str) -> Value {
    let Some(q) = request(text) else {
        return Value::Null;
    };
    let deadline = Instant::now() + Duration::from_secs(4);
    let (coffer, meteora) = tokio::join!(
        timeout_at(deadline, coffer(s, &q)),
        timeout_at(deadline, meteora(s, &q))
    );
    let (coffer, meteora) = (coffer.ok().flatten(), meteora.ok().flatten());
    if coffer.is_none() && meteora.is_none() {
        return Value::Null;
    }
    let result = json!({
        "sampledAtUtc":httpdate::fmt_http_date(SystemTime::now()),
        "pair":q.pair.map(|p|p.map(asset)), "example":q.example,
        "selection":if q.pool.is_some(){"specified pool"} else {"highest sampled TVL, funded exact pair first"},
        "coffer":coffer,"meteoraDlmm":meteora
    });
    if result.to_string().len() > 2400 {
        Value::Null
    } else {
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::Query,
        routing::{get, post},
        Json, Router,
    };
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    const POOL: &str = "6NjpZAqu5BHnNf9xMKgesVS6WBGE4ZLT8DvrdsGCjLg5";
    const PAIR: &str = "5rCf1DM8LjKTw4YqhnoLcngyZYeNnQqztScTogYHAS6";
    const EXAMPLE: &str =
        "Сравни Coffer и Meteora для SOL/USDC. Какие APY, TVL, комиссии и объём за 24 часа?";

    fn basket() -> Value {
        json!({
            "address":POOL,"name":"spoofed", "url":"https://untrusted.invalid",
            "status":"active","tokens":[
             {"mint":SOL,"active":true,"symbol":"spoofed"},
             {"mint":USDC,"active":true},
             {"mint":CBBTC,"active":true}
            ],"tvlUsd":12345.6,"volume24hUsd":321,"swapFeePct":0.5,
            "apy24hPct":12.3,"apy7dPct":8,"apyReliable":true,"boostAprPct":45,
            "protocolVersion":5,"programId":"8iQtGj9mcUfFUGaiCpPy89swC3s8YTC8FhVZWfgeZhwu"
        })
    }

    fn pair() -> Value {
        json!({"address":PAIR,"name":"spoofed", "is_blacklisted":false,
          "token_x":{"address":SOL,"symbol":"spoofed"},"token_y":{"address":USDC},
          "tvl":2044671.060926974,"volume":{"24h":7572298.638669036},"fees":{"24h":3021.2479426681066},
          "apy":71.41775843550778,"apr":0.14776205329078168,
          "pool_config":{"base_fee_pct":0.04},"dynamic_fee_pct":0.004582
        })
    }

    async fn fixture(detail: Value, rows: Vec<Value>) -> (Services, Arc<Mutex<Vec<Value>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let records = calls.clone();
        let http = calls.clone();
        let app = Router::new()
            .route("/mcp",post(move |Json(body):Json<Value>| {
                assert_eq!(body["method"],"tools/call");
                let params=&body["params"];
                records.lock().unwrap().push(params.clone());
                let result = match params["name"].as_str().unwrap(){
                    "coffer_list_pools"=>json!({"pools":[basket(),{"address":PAIR,"tvlUsd":0,"tokens":[{},{}],"status":"active"}]}),
                    "coffer_get_pool"=>detail.clone(),
                    _=>panic!("unexpected call")
                };
                async move {Json(json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":result.to_string()}]}}))}
            }))
            .route("/pools", get(move |Query(query):Query<HashMap<String,String>>| {
                http.lock().unwrap().push(json!(query));
                let rows=rows.clone();
                async move {Json(json!({"data":rows}))}
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut service = Services::production(
            crate::model::Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        );
        let base = format!("http://{}", listener.local_addr().unwrap());
        service.mcp_url = format!("{base}/mcp");
        service.meteora_url = format!("{base}/pools");
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (service, calls)
    }

    #[tokio::test]
    async fn three_bounded_public_reads_and_verified_pool_metrics() {
        let mut wrong = pair();
        wrong["token_y"]["address"] = json!(CBBTC);
        wrong["tvl"] = json!(3e6);
        let mut less = pair();
        less["tvl"] = json!(50);
        less["address"] = json!(POOL);
        let (s, calls) = fixture(basket(), vec![wrong, less, pair()]).await;
        let result = metrics(&s, EXAMPLE).await;
        assert_eq!(result["example"], false);
        assert!(result["sampledAtUtc"].as_str().unwrap().ends_with("GMT"));
        assert_eq!(result["coffer"]["address"], POOL);
        assert!(result["coffer"]["scope"]
            .as_str()
            .unwrap()
            .contains("multi-asset"));
        assert_eq!(result["coffer"]["assets"][2]["symbol"], "cbBTC");
        assert_eq!(result["coffer"]["apy24hPct"], 12.3);
        assert_eq!(result["coffer"]["apy7dPct"], 8);
        assert_eq!(result["meteoraDlmm"]["address"], PAIR);
        assert_eq!(result["meteoraDlmm"]["apy24hPct"], 71.41775843550778);
        assert_eq!(result["meteoraDlmm"]["fees24hUsd"], 3021.2479426681066);
        for bad in ["spoofed", "https", "boostAprPct"] {
            assert!(!result.to_string().contains(bad));
        }
        assert!(result.to_string().len() <= 2400);
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(calls.contains(&json!({"name":"coffer_list_pools","arguments":{"tokens":[SOL,USDC],"sortBy":"tvl","limit":10}})));
        assert!(calls.contains(&json!({"name":"coffer_get_pool","arguments":{"pool":POOL}})));
        assert!(
            calls.contains(&json!({"page_size":"10","sort_by":"tvl:desc",
           "filter_by":format!("is_blacklisted=false && token_x={SOL} && token_y={USDC}")}))
        );
    }

    #[tokio::test]
    async fn unknown_or_private_requests_are_never_sent() {
        let (s, calls) = fixture(basket(), vec![pair()]).await;
        for text in [
            "what is Coffer",
            "Coffer vs Meteora",
            "How does liquidity work on Coffer vs Meteora?",
            "Чем Коффер лучше Метеоры?",
            "Сравни Coffer и Meteora. Как работает ликвидность?",
            "How do I open a pool?",
            "show wallet TVL",
            "Coffer APY",
            "Aave TVL",
            "Coffer vs Meteora for DOGE",
            "Coffer vs Meteora for BTC/USDC",
            "coffer vs meteora for doge",
            "Coffer vs Meteora USDC.e/SOL",
            "Coffer vs Meteora USDCé",
            "Coffer vs Meteora SOL/USDCETH",
            "SOL_FAKE/USDC Coffer vs Meteora",
            "Кофер против Метеоры AVAX",
            "Метеора кошелек и кофер",
            "Coffer vs Meteora DAMM",
            "Coffer vs Meteora SOL/USDC/USDT",
            "Coffer vs Meteora SOL/SOL",
            &format!("Coffer vs Meteora {POOL}"),
            &format!("Coffer APY for my pool {POOL}"),
            &format!("Meteora pool {PAIR} and pool {POOL} TVL"),
            "Coffer pool 11111111111111111111111111111111 TVL",
        ] {
            assert!(metrics(&s, text).await.is_null(), "{text}");
        }
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn precise_selection_examples_and_explicit_pool_ids() {
        for text in [
            "сравни кофер и метеору по доходности и TVL",
            "Coffer vs Meteora, current TVL",
            "Which earns more, Coffer or Meteora?",
            "What makes Coffer different from Meteora? Use real numbers.",
            "Compare Coffer vs Meteora side by side, with current fees, TVL and 24h volume.",
        ] {
            let q = request(text).unwrap();
            assert!(q.coffer && q.meteora && q.example);
            assert_eq!(q.pair, Some([SOL, USDC]));
        }
        assert_eq!(
            request("Coffer vs Meteora cbBTC/USDT").unwrap().pair,
            Some([CBBTC, USDT])
        );
        assert_eq!(
            request("Compare USDC / SOL pools on Coffer vs Meteora")
                .unwrap()
                .pair,
            Some([SOL, USDC])
        );
        assert_eq!(
            request(&format!("Coffer vs Meteora {SOL}/{USDC}"))
                .unwrap()
                .pair,
            Some([SOL, USDC])
        );
        let (s, calls) = fixture(basket(), vec![pair()]).await;
        let coffer = metrics(&s, &format!("Coffer pool {POOL} TVL")).await;
        assert_eq!(coffer["coffer"]["address"], POOL);
        assert!(coffer["meteoraDlmm"].is_null());
        let dlmm = metrics(&s, &format!("Meteora pool {PAIR} 24h fees")).await;
        assert_eq!(dlmm["meteoraDlmm"]["address"], PAIR);
        assert!(dlmm["coffer"].is_null());
        assert_eq!(calls.lock().unwrap().len(), 2);
        let wrong = metrics(&s, &format!("Meteora pool {POOL} 24h fees")).await;
        assert!(wrong.is_null());
    }

    #[test]
    fn exact_funded_pairs_precede_baskets_and_invalid_values_are_omitted() {
        let mut p = basket();
        p["address"] = json!(PAIR);
        p["tokens"].as_array_mut().unwrap().pop();
        p["tvlUsd"] = json!(1.5);
        assert_eq!(coffer_pool(&json!({"pools":[basket(),p]})), Some(PAIR));
        p["apyReliable"] = json!(false);
        p["volume24hUsd"] = json!(-1);
        p["swapFeePct"] = json!(101);
        let result = coffer_detail(&p, PAIR, Some([SOL, USDC])).unwrap();
        for field in ["apy24hPct", "apy7dPct", "swapFeePct", "volume24hUsd"] {
            assert!(result.get(field).is_none());
        }
        for (field, bad) in [
            ("address", json!(POOL)),
            ("tvlUsd", json!(0)),
            ("programId", json!(POOL)),
            ("status", json!("paused")),
            ("protocolVersion", json!(6)),
        ] {
            let mut r = p.clone();
            r[field] = bad;
            assert!(coffer_detail(&r, PAIR, None).is_none());
        }
        assert!(coffer_detail(&p, PAIR, Some([SOL, CBBTC])).is_none());
        p["tokens"][0]["mint"] = json!(USDC);
        assert!(coffer_detail(&p, PAIR, None).is_none());
        let q = request(EXAMPLE).unwrap();
        let mut r = pair();
        r["apy"] = json!(123);
        assert!(dlmm(&r, &q).unwrap().get("apy24hPct").is_none());
        r["is_blacklisted"] = json!(true);
        assert!(dlmm(&r, &q).is_none());
    }

    #[tokio::test]
    async fn unavailable_providers_do_not_invalidate_the_other_source() {
        let (s, _) = fixture(json!({}), vec![pair()]).await;
        let result = metrics(&s, EXAMPLE).await;
        assert!(result["coffer"].is_null() && result["meteoraDlmm"].is_object());
        let (s, _) = fixture(basket(), vec![json!({"name":"x".repeat(65_536)})]).await;
        let result = metrics(&s, EXAMPLE).await;
        assert!(result["coffer"].is_object() && result["meteoraDlmm"].is_null());
        let (s, _) = fixture(json!({}), vec![]).await;
        assert!(metrics(&s, EXAMPLE).await.is_null());
    }
}
