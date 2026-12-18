//! Public observations for display only. Never pass a wallet or its balances
//! to the provider, and never cache the wallet-specific "held" field.
use crate::{agent, avalanche, upstream::read, Failure, Services};
use serde::{
    de::{SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::{json, value::RawValue, Value};
use std::{
    collections::HashSet,
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::Mutex,
    time::{timeout_at, Instant},
};
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(600);
const DEADLINE: Duration = Duration::from_secs(5);
const MAX_BODY: usize = 30 * 1024 * 1024;
const MAX_ROWS: usize = 50_000;
const WSOL: &str = "So11111111111111111111111111111111111111112";
const SOL_USDT: &str = "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB";
const AVAX_USDT: &str = "0x9702230A8Ea53601f5cD2dc00fDBc13d4dF4A8c7";

#[derive(Clone, Copy, PartialEq, Eq)]
struct Token {
    symbol: &'static str,
    address: &'static str,
    decimals: u8,
}

fn same_address(evm: bool, a: &str, b: &str) -> bool {
    if evm {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn token(evm: bool, ticker: &str, id: &str) -> Option<Token> {
    let (symbol, address, decimals) = match (evm, ticker) {
        (false, "SOL" | "WSOL") => ("WSOL", WSOL, 9),
        (false, "USDC") => ("USDC", agent::USDC, 6),
        (false, "USDT") => ("USDT", SOL_USDT, 6),
        (false, "JITOSOL") => ("JitoSOL", "J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn", 9),
        (false, "MSOL") => ("mSOL", "mSoLzYCxHdYgdzU16g5QSh3i5K3z3KZK7ytfqcJm7So", 9),
        (true, "BTC.B") => ("BTC.b", "0x152b9d0FdC40C096757F570A51E494bd4b943E50", 8),
        (true, "WETH.E") => ("WETH.e", "0x49D5c2BdFfac6CE2BFdB6640F4F80f226bc10bAB", 18),
        (true, "SAVAX") => ("sAVAX", "0x2b2C81e08f1Af8835a78Bb2A90AE924ACE0eA4bE", 18),
        (true, "WAVAX") => ("WAVAX", avalanche::send::WAVAX, 18),
        (true, "USDC") => ("USDC", avalanche::USDC, 6),
        (true, "USDT") => ("USDT", AVAX_USDT, 6),
        _ => return None,
    };
    same_address(evm, address, id).then_some(Token {
        symbol,
        address,
        decimals,
    })
}

impl Token {
    fn held(&self, evm: bool, rows: &[Value]) -> bool {
        rows.iter().any(|r| {
            r["flagged"] == false
                && r["program"] == if evm { "erc20" } else { "spl" }
                && r["decimals"] == self.decimals
                && r["asset"]
                    .as_str()
                    .is_some_and(|id| same_address(evm, self.address, id))
                && r["amount"].as_str().is_some_and(|n| {
                    n.len() <= 78
                        && n.bytes().all(|c| c.is_ascii_digit())
                        && n.parse::<num_bigint::BigUint>().is_ok_and(|amount| {
                            (1..=if evm { 256 } else { 64 }).contains(&amount.bits())
                        })
                })
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row<'a> {
    chain: &'a str,
    project: &'a str,
    pool: &'a str,
    symbol: &'a str,
    underlying_tokens: &'a RawValue,
    tvl_usd: f64,
    apy: f64,
    outlier: bool,
    #[serde(default)]
    frozen: bool,
}

#[derive(Clone)]
struct Pool {
    evm: bool,
    protocol: &'static str,
    category: &'static str,
    tokens: Vec<Token>,
    id: Uuid,
    apy: f64,
    tvl: f64,
}

fn candidate(raw: &RawValue) -> Option<Pool> {
    let r: Row = serde_json::from_str(raw.get()).ok()?;
    if r.outlier
        || r.frozen
        || r.apy <= 0.
        || r.apy > 100.
        || !(250_000.0..=1e12).contains(&r.tvl_usd)
    {
        return None;
    }
    let (protocol, category) = match (r.chain, r.project) {
        ("Solana", "kamino-lend") => ("Kamino Lend", "lending"),
        ("Solana", "jupiter-lend") => ("Jupiter Lend", "lending"),
        ("Solana", "raydium-amm") => ("Raydium", "dex"),
        ("Solana", "orca-dex") => ("Orca", "dex"),
        ("Solana", "meteora-dlmm") => ("Meteora DLMM", "dex"),
        ("Solana", "meteora-damm-v2") => ("Meteora DAMM v2", "dex"),
        ("Avalanche", "aave-v3") => ("Aave V3", "lending"),
        ("Avalanche", "benqi-lending") => ("BENQI", "lending"),
        ("Avalanche", "pharaoh-v3") => ("Pharaoh V3", "dex"),
        ("Avalanche", "pangolin-v2") => ("Pangolin V2", "dex"),
        ("Avalanche", "uniswap-v3") => ("Uniswap V3", "dex"),
        _ => return None,
    };
    let id = Uuid::parse_str(r.pool).ok()?;
    if id.is_nil() || id.to_string() != r.pool || r.underlying_tokens.get().len() > 160 {
        return None;
    }
    let evm = r.chain == "Avalanche";
    let ids: Vec<&str> = serde_json::from_str(r.underlying_tokens.get()).ok()?;
    if ids.len() != if category == "lending" { 1 } else { 2 } {
        return None;
    }
    let mut tickers = r.symbol.split('-');
    let tokens = ids
        .iter()
        .map(|id| token(evm, tickers.next()?, id))
        .collect::<Option<Vec<_>>>()?;
    if tickers.next().is_some() || tokens.get(1) == tokens.first() {
        return None;
    }
    Some(Pool {
        evm,
        protocol,
        category,
        tokens,
        id,
        apy: r.apy,
        tvl: r.tvl_usd,
    })
}

// Deserialize one borrowed row at a time. Avoid a JSON tree for the entire
// global feed, including the many chains, predictions and fields we discard.
struct Candidates;
impl<'de> Visitor<'de> for Candidates {
    type Value = Vec<Pool>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("pool array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<Pool>, A::Error> {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        let mut count = 0;
        while let Some(raw) = seq.next_element::<&RawValue>()? {
            count += 1;
            if count > MAX_ROWS {
                return Err(serde::de::Error::custom("oversized feed"));
            }
            if let Some(p) = candidate(raw) {
                if !seen.insert(p.id) {
                    return Err(serde::de::Error::custom("duplicate pool"));
                }
                rows.push(p);
            }
        }
        Ok(rows)
    }
}

fn candidates<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Pool>, D::Error> {
    d.deserialize_seq(Candidates)
}

#[derive(Deserialize)]
struct Feed<'a> {
    status: &'a str,
    #[serde(deserialize_with = "candidates")]
    data: Vec<Pool>,
}

#[cfg(test)]
fn select(body: &str) -> Option<Vec<Pool>> {
    rank(body).map(|(picks, _)| picks)
}

/// Top picks per chain and category, plus the best validated lending market
/// per (protocol, token). Protocol filters apply to the second list before
/// any ranking cut, so a protocol question never borrows another's top row.
fn rank(body: &str) -> Option<(Vec<Pool>, Vec<Pool>)> {
    let mut feed: Feed = serde_json::from_str(body).ok()?;
    if feed.status != "success" || feed.data.is_empty() {
        return None;
    }
    feed.data.sort_unstable_by(|a, b| {
        b.apy
            .total_cmp(&a.apy)
            .then_with(|| b.tvl.total_cmp(&a.tvl))
            .then(a.id.cmp(&b.id))
    });
    let mut picks = Vec::<Pool>::with_capacity(8);
    let mut lending = Vec::<Pool>::new();
    for p in feed.data {
        if p.category == "lending"
            && !lending
                .iter()
                .any(|q| q.protocol == p.protocol && q.tokens == p.tokens)
        {
            lending.push(p.clone());
        }
        let mut group = picks
            .iter()
            .filter(|q| q.evm == p.evm && q.category == p.category);
        if group.clone().count() < 2
            && !group
                .any(|q| q.protocol == p.protocol && p.tokens.iter().all(|t| q.tokens.contains(t)))
        {
            picks.push(p);
        }
    }
    Some((picks, lending))
}

struct Snapshot {
    fetched: Instant,
    as_of: Option<u64>,
    picks: Vec<Pool>,
    lending: Vec<Pool>,
}

impl Snapshot {
    fn render(&self, evm: bool, rows: &[Value]) -> Value {
        let items: Vec<_> = self
            .picks
            .iter()
            .filter(|p| p.evm == evm)
            .map(|p| {
                let symbol = p
                    .tokens
                    .iter()
                    .map(|t| t.symbol)
                    .collect::<Vec<_>>()
                    .join("-");
                let held = p.tokens.iter().all(|t| t.held(evm, rows));
                json!({"protocol":p.protocol,"category":p.category,"symbol":symbol,
              "apyPct":p.apy,"tvlUsd":p.tvl,"pool":p.id,"held":held})
            })
            .collect();
        json!({"type":"opportunities","source":"defillama","asOf":self.as_of,"items":items})
    }

    fn unavailable() -> Self {
        Self {
            fetched: Instant::now(),
            as_of: None,
            picks: Vec::new(),
            lending: Vec::new(),
        }
    }
}

type Cache = Mutex<Option<Snapshot>>;

#[cfg(test)]
async fn cached(cache: &Cache, s: &Services, evm: bool, rows: &[Value]) -> Value {
    with_snapshot(cache, s, |snap| snap.render(evm, rows)).await
}

async fn with_snapshot<R>(cache: &Cache, s: &Services, view: impl Fn(&Snapshot) -> R) -> R {
    let deadline = Instant::now() + DEADLINE;
    let Ok(mut guard) = timeout_at(deadline, cache.lock()).await else {
        return view(&Snapshot::unavailable());
    };
    if let Some(snapshot) = guard.as_ref().filter(|snap| snap.fetched.elapsed() < TTL) {
        return view(snapshot);
    }
    // Hold one async lock through refresh. Concurrent opens share this read.
    let load = async {
        let body = read(s.http.get(&s.yields_url), MAX_BODY).await?;
        let (picks, lending) = tokio::task::spawn_blocking(move || rank(&body))
            .await
            .ok()
            .flatten()
            .ok_or(Failure::Provider)?;
        let as_of = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Failure::Provider)?
            .as_secs();
        Ok(Snapshot {
            fetched: Instant::now(),
            as_of: Some(as_of),
            picks,
            lending,
        })
    };
    let snapshot = match timeout_at(deadline, load).await {
        Ok(Ok(snapshot)) => snapshot,
        // A caller's exhausted budget is not a provider failure.
        Ok(Err(Failure::Busy)) => return view(&Snapshot::unavailable()),
        _ => Snapshot::unavailable(),
    };
    let rendered = view(&snapshot);
    *guard = Some(snapshot);
    rendered
}

#[cfg(not(test))]
static PUBLIC: Cache = Mutex::const_new(None);

async fn public<R>(s: &Services, view: impl Fn(&Snapshot) -> R) -> R {
    #[cfg(not(test))]
    let cache = &PUBLIC;
    #[cfg(test)]
    let cache = &Mutex::new(None);
    if cfg!(test) && s.yields_url == "https://yields.llama.fi/pools" {
        return view(&Snapshot::unavailable());
    }
    with_snapshot(cache, s, view).await
}

pub(crate) async fn shortlist(s: &Services, evm: bool, rows: &[Value]) -> Value {
    public(s, |snap| snap.render(evm, rows)).await
}

impl Snapshot {
    fn lending_view(&self, protocols: &[&str], symbol: Option<&str>) -> Value {
        let items: Vec<_> = self
            .lending
            .iter()
            .filter(|p| protocols.contains(&p.protocol))
            .filter(|p| symbol.is_none_or(|t| p.tokens[0].symbol.eq_ignore_ascii_case(t)))
            .take(3)
            .map(|p| {
                json!({"protocol":p.protocol,"symbol":p.tokens[0].symbol,"apyPct":p.apy,
                       "tvlUsd":p.tvl,"pool":p.id})
            })
            .collect();
        json!({"type":"lending","source":"defillama","asOf":self.as_of,"items":items})
    }
}

/// Up to three validated lending markets from the shared cached feed, already
/// restricted to `protocols` (display names, e.g. "Kamino Lend") and an
/// optional token symbol before ranking.
pub(crate) async fn lending(s: &Services, protocols: &[&str], symbol: Option<&str>) -> Value {
    public(s, |snap| snap.lending_view(protocols, symbol)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;
    use axum::{
        http::{HeaderMap, Uri},
        routing::get,
        Json, Router,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    fn row(id: u128, apy: f64, project: &str, symbol: &str, tokens: &[&str]) -> Value {
        let chain = if tokens[0].starts_with("0x") {
            "Avalanche"
        } else {
            "Solana"
        };
        json!({"pool":Uuid::from_u128(id),"chain":chain,"project":project,"apy":apy,
            "symbol":symbol,"underlyingTokens":tokens,"tvlUsd":250_000,"outlier":false,
            "poolMeta":"Not for display","url":"https://untrusted.invalid"})
    }

    fn wallet(asset: &str, decimals: u8) -> Value {
        json!({"asset":asset,"program":if asset.starts_with("0x"){"erc20"}else{"spl"},
            "amount":"100","decimals":decimals,"flagged":false})
    }

    fn fixture() -> Value {
        json!({"status":"success","data":[
            row(1,1.0,"kamino-lend","USDC",&[agent::USDC]),
            row(2,5.0,"kamino-lend","USDC",&[agent::USDC]),
            row(3,3.0,"jupiter-lend","USDT",&[SOL_USDT]),
            row(4,3.0,"kamino-lend","SOL",&[WSOL]),
            row(5,5.0,"raydium-amm","SOL-USDC",&[WSOL,agent::USDC]),
            row(6,7.0,"orca-dex","USDT-USDC",&[SOL_USDT,agent::USDC]),
            row(7,4.0,"meteora-dlmm","SOL-USDT",&[WSOL,SOL_USDT]),
            row(8,3.0,"aave-v3","USDC",&[avalanche::USDC]),
            row(9,8.0,"uniswap-v3","WAVAX-USDC",&[avalanche::send::WAVAX,avalanche::USDC])
        ]})
    }

    #[test]
    fn lending_filters_protocol_and_token_before_ranking() {
        let (_, lending) = rank(&fixture().to_string()).unwrap();
        let snap = Snapshot {
            fetched: Instant::now(),
            as_of: Some(7),
            picks: Vec::new(),
            lending,
        };
        let ids = |v: Value| {
            v["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["pool"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        let id = |n: u128| Uuid::from_u128(n).to_string();
        assert_eq!(
            ids(snap.lending_view(&["Kamino Lend"], None)),
            [id(2), id(4)]
        );
        assert_eq!(ids(snap.lending_view(&["Jupiter Lend"], None)), [id(3)]);
        assert_eq!(
            ids(snap.lending_view(&["Kamino Lend"], Some("usdt"))),
            Vec::<String>::new()
        );
        assert_eq!(ids(snap.lending_view(&["Aave V3"], Some("USDC"))), [id(8)]);
        assert_eq!(snap.lending_view(&["Raydium"], None)["items"], json!([]));
        assert!(Snapshot::unavailable().lending_view(&["Aave V3"], None)["asOf"].is_null());
    }

    #[test]
    fn ranking_is_stable_and_limited_per_chain_and_category() {
        let mut data = fixture();
        let ids = |v: &Value| {
            select(&v.to_string())
                .unwrap()
                .iter()
                .map(|p| p.id.as_u128())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&data), [9, 6, 2, 5, 3, 8]);
        data["data"][3]["tvlUsd"] = json!(300_000);
        data["data"].as_array_mut().unwrap().reverse();
        assert_eq!(ids(&data), [9, 6, 2, 5, 4, 8]);
        assert!(select("{}").is_none());
        assert!(select(&json!({"status":"success","data":[]}).to_string()).is_none());
        let pool = &data["data"][0];
        assert!(select(&json!({"status":"error","data":[pool]}).to_string()).is_none());
        assert!(select(&json!({"status":"success","data":[pool,pool]}).to_string()).is_none());
        let large = json!({"status":"success","data":vec![0;MAX_ROWS+1]});
        assert!(select(&large.to_string()).is_none());
    }

    #[test]
    fn pool_validation_rejects_spoofs_outliers_and_ambiguous_pairs() {
        let valid = row(10, 100., "kamino-lend", "USDC", &[agent::USDC]);
        let ok = |p: &Value| select(&json!({"status":"success","data":[p]}).to_string()).is_some();
        assert!(ok(&valid));
        for (field, bad) in [
            ("project", json!("aave-v3")),
            ("chain", json!("solana")),
            ("project", json!("kamino-lend-extra")),
            ("symbol", json!("USDC.e")),
            ("symbol", json!("USDC-USDC")),
            ("pool", json!("fake")),
            ("pool", json!(Uuid::nil())),
            ("outlier", json!(true)),
            ("frozen", json!(true)),
            ("apy", json!(100.01)),
            ("apy", json!(0)),
            ("apy", json!(-1)),
            ("apy", json!("12")),
            ("tvlUsd", json!(249999)),
            ("tvlUsd", json!(1.1e12)),
            ("underlyingTokens", json!([avalanche::USDC])),
            ("underlyingTokens", json!([agent::USDC.to_lowercase()])),
            ("underlyingTokens", Value::Null),
            ("underlyingTokens", json!([])),
        ] {
            let mut r = valid.clone();
            r[field] = bad;
            assert!(!ok(&r), "{field}");
        }
        assert!(!ok(&row(
            2,
            8.,
            "orca-dex",
            "USDC-USDC",
            &[agent::USDC, agent::USDC]
        )));
        assert!(!ok(&row(
            2,
            8.,
            "orca-dex",
            "USDC-SOL",
            &[WSOL, agent::USDC]
        )));
        assert!(!ok(&row(2, 8., "orca-dex", "USDC", &[agent::USDC])));
        assert!(ok(&row(
            2,
            8.,
            "benqi-lending",
            "USDC",
            &[&avalanche::USDC.to_lowercase()]
        )));
    }

    #[test]
    fn held_means_all_exact_positive_balances_no_native_aliases() {
        let snapshot = Snapshot {
            as_of: Some(50),
            fetched: Instant::now(),
            picks: select(&fixture().to_string()).unwrap(),
            lending: Vec::new(),
        };
        let mut balances = vec![wallet(agent::USDC, 6), wallet(WSOL, 9)];
        let view = snapshot.render(false, &balances);
        assert_eq!(view["items"].as_array().unwrap().len(), 4);
        assert_eq!(view["items"][0]["held"], false);
        assert_eq!(view["items"][1]["held"], true);
        assert_eq!(view["items"][2]["symbol"], "WSOL-USDC");
        assert_eq!(view["items"][2]["held"], true);
        assert!(!view.to_string().contains("untrusted"));
        assert!(!view.to_string().contains("Not for display"));
        balances[1] =
            json!({"program":"native","asset":null,"amount":"500","decimals":9,"flagged":false});
        assert_eq!(snapshot.render(false, &balances)["items"][2]["held"], false);
        for (field, bad) in [
            ("asset", json!(agent::USDC.to_lowercase())),
            ("amount", json!("0")),
            ("amount", json!("+100")),
            ("amount", json!("18446744073709551616")),
            ("program", json!("token2022")),
            ("flagged", json!(true)),
            ("decimals", json!(8)),
        ] {
            let mut r = wallet(agent::USDC, 6);
            r[field] = bad;
            assert_eq!(snapshot.render(false, &[r])["items"][1]["held"], false);
        }
        let evm = snapshot.render(true, &[wallet(&avalanche::USDC.to_lowercase(), 6)]);
        assert_eq!(evm["items"][0]["held"], false);
        assert_eq!(evm["items"][1]["held"], true);
    }

    #[tokio::test]
    async fn concurrent_opens_share_only_public_rows_and_cache_failures() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let router = Router::new().route(
            "/pools",
            get(move |uri: Uri, h: HeaderMap| {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert_eq!(uri.to_string(), "/pools");
                    assert!(!h.contains_key("authorization") && !h.contains_key("cookie"));
                    Json(if n == 1 {
                        json!({"status":"error"})
                    } else {
                        fixture()
                    })
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = Services::production(Profile::load(include_str!("../agent.toml")).unwrap());
        assert!(shortlist(&s, false, &[]).await["asOf"].is_null());
        s.yields_url = format!("http://{}/pools", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let cache = Mutex::new(None);
        let balances = [wallet(agent::USDC, 6)];
        let (first, second, other) = tokio::join!(
            cached(&cache, &s, false, &balances),
            cached(&cache, &s, false, &[]),
            cached(&cache, &s, true, &[]),
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(first["items"][1]["held"], true);
        assert_eq!(second["items"][1]["held"], false);
        assert_eq!(other["items"][1]["protocol"], "Aave V3");
        assert_eq!(first["asOf"], other["asOf"]);
        cache.lock().await.as_mut().unwrap().fetched -= TTL;
        for _ in 0..2 {
            assert_eq!(
                cached(&cache, &s, true, &[]).await,
                json!({"type":"opportunities","source":"defillama","items":[],"asOf":null})
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        cache.lock().await.as_mut().unwrap().fetched -= TTL;
        assert!(cached(&cache, &s, true, &[]).await["asOf"].is_u64());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(shortlist(&s, false, &[]).await["asOf"].is_u64());
        server.abort();
    }
}
