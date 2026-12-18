//! Anonymous market prices for a fixed asset list. No wallet, holdings or
//! client input enters the request or the cache; every client gets the same body.
use crate::{changes::changes, prices::price_rows, Failure, Services};
use serde_json::{json, Map, Value};
use std::{
    future::Future,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const FRESH: Duration = Duration::from_secs(60);
const NEGATIVE: Duration = Duration::from_secs(15);
// Upstream calls already time out at 2.5 s each; prices then changes run in sequence.
const FETCH: Duration = Duration::from_millis(6_000);
// Callers queued behind an in-flight refresh wait at most this long.
const WAIT: Duration = Duration::from_millis(6_500);

struct Entry {
    at: Instant,
    body: Option<Value>,
}

struct Cache {
    entry: Mutex<Option<Entry>>,
    refresh: tokio::sync::Mutex<()>,
    fetch: Duration,
    wait: Duration,
}

impl Cache {
    fn new() -> Self {
        Self::with_timeouts(FETCH, WAIT)
    }

    fn with_timeouts(fetch: Duration, wait: Duration) -> Self {
        Self {
            entry: Mutex::new(None),
            refresh: tokio::sync::Mutex::new(()),
            fetch,
            wait,
        }
    }

    /// Some(Some) fresh success, Some(None) negative entry still active, None expired/missing.
    fn current(&self) -> Option<Option<Value>> {
        let guard = self.entry.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.as_ref()?;
        let ttl = if entry.body.is_some() {
            FRESH
        } else {
            NEGATIVE
        };
        (entry.at.elapsed() < ttl).then(|| entry.body.clone())
    }

    async fn get<F, Fut>(&self, fetch: F) -> Result<Value, Failure>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<Value>>,
    {
        if let Some(hit) = self.current() {
            return hit.ok_or(Failure::Unavailable);
        }
        // Single flight: one refresh at a time, others wait a bounded time.
        let Ok(_slot) = tokio::time::timeout(self.wait, self.refresh.lock()).await else {
            return Err(Failure::Timeout);
        };
        if let Some(hit) = self.current() {
            return hit.ok_or(Failure::Unavailable);
        }
        let body = tokio::time::timeout(self.fetch, fetch())
            .await
            .ok()
            .flatten();
        *self.entry.lock().unwrap_or_else(|e| e.into_inner()) = Some(Entry {
            at: Instant::now(),
            body: body.clone(),
        });
        body.ok_or(Failure::Unavailable)
    }
}

static CACHE: LazyLock<Cache> = LazyLock::new(Cache::new);

fn row(program: &str, asset: Value, decimals: u8) -> Value {
    json!({"program":program,"asset":asset,"decimals":decimals,"flagged":false,"amount":"0"})
}

fn usd(row: &Value) -> Option<f64> {
    let price = row["priceUsd"].as_str()?.parse::<f64>().ok()?;
    (price.is_finite() && price > 0.0).then_some(price)
}

fn change(feed: &Value, asset: &Value) -> Value {
    feed["items"]
        .as_array()
        .and_then(|items| items.iter().find(|i| &i["asset"] == asset))
        .and_then(|i| i["changePct"].as_f64())
        .filter(|c| c.is_finite())
        .map_or(Value::Null, Value::from)
}

/// Builds the anonymous body; None when no asset could be priced.
async fn build(s: &Services) -> Option<Value> {
    let mut solana = vec![
        row("native", Value::Null, 9),
        row("spl", USDC_MINT.into(), 6),
    ];
    let mut avalanche = vec![row("native", Value::Null, 18)];
    tokio::join!(
        price_rows(s, &mut solana, false),
        price_rows(s, &mut avalanche, true),
    );
    let (sol_changes, avax_changes) =
        tokio::join!(changes(s, false, &solana), changes(s, true, &avalanche));
    let mut out = Map::new();
    for (symbol, row, feed) in [
        ("SOL", &solana[0], &sol_changes),
        ("USDC", &solana[1], &sol_changes),
        ("AVAX", &avalanche[0], &avax_changes),
    ] {
        if let Some(price) = usd(row) {
            out.insert(
                symbol.into(),
                json!({"usd":price,"change24h":change(feed, &row["asset"])}),
            );
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

pub(super) async fn public(
    axum::extract::State(s): axum::extract::State<crate::App>,
) -> crate::Reply {
    CACHE.get(|| build(&s.services)).await.map(axum::Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Path, routing::get, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::time::{SystemTime, UNIX_EPOCH};

    const SOL: &str = "solana:So11111111111111111111111111111111111111112";
    const AVAX: &str = "coingecko:avalanche-2";
    const USDC: &str = "solana:EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    async fn fixture(current: Value, history: Value, urls: Arc<Mutex<Vec<String>>>) -> Services {
        let (c, h, u1, u2) = (current, history, urls.clone(), urls);
        let router = Router::new()
            .route(
                "/current/{ids}",
                get(move |Path(ids): Path<String>| {
                    u1.lock().unwrap().push(format!("current/{ids}"));
                    let body = c.to_string();
                    async move { body }
                }),
            )
            .route(
                "/history/{target}/{ids}",
                get(move |Path((_t, ids)): Path<(u64, String)>| {
                    u2.lock().unwrap().push(format!("history/{ids}"));
                    let body = h.to_string();
                    async move { body }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut s = Services::production(
            crate::model::Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        );
        s.prices_url = format!("http://{addr}/current");
        s.history_url = format!("http://{addr}/history");
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        s
    }

    #[tokio::test]
    async fn builds_fixed_anonymous_body_and_omits_missing() {
        let t = now();
        let mut cur = json!({"coins":{}});
        cur["coins"][SOL] = json!({"price":110,"confidence":0.99,"timestamp":t,"decimals":9});
        cur["coins"][USDC] = json!({"price":1.0001,"confidence":0.99,"timestamp":t,"decimals":6});
        let mut hist = json!({"coins":{}});
        hist["coins"][SOL] = json!({"price":100,"confidence":0.99,"timestamp":t - 86_400});
        let urls = Arc::new(Mutex::new(Vec::new()));
        let s = fixture(cur, hist, urls.clone()).await;
        let body = build(&s).await.unwrap();
        assert_eq!(body["SOL"], json!({"usd":110.0,"change24h":10.0}));
        assert_eq!(body["USDC"], json!({"usd":1.0001,"change24h":null}));
        assert!(body.get("AVAX").is_none());
        assert_eq!(body.as_object().unwrap().len(), 2);
        // Only the fixed public asset ids leave the server.
        for url in urls.lock().unwrap().iter() {
            let ids = url.split_once('/').unwrap().1;
            for id in ids.split(',') {
                assert!([SOL, USDC, AVAX].contains(&id), "{url}");
            }
        }
    }

    #[tokio::test]
    async fn avax_priced_and_empty_feed_is_unavailable() {
        let t = now();
        let mut cur = json!({"coins":{}});
        cur["coins"][AVAX] = json!({"price":25,"confidence":0.9,"timestamp":t});
        let urls = Arc::new(Mutex::new(Vec::new()));
        let s = fixture(cur, json!({"coins":{}}), urls).await;
        let body = build(&s).await.unwrap();
        assert_eq!(body, json!({"AVAX":{"usd":25.0,"change24h":null}}));

        let s = fixture(
            json!({"coins":{}}),
            json!({}),
            Arc::new(Mutex::new(Vec::new())),
        )
        .await;
        assert!(build(&s).await.is_none());
    }

    #[tokio::test]
    async fn caches_success_and_negative_results() {
        let cache = Cache::new();
        let calls = AtomicUsize::new(0);
        let ok = || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Some(json!({"SOL":{"usd":1.0,"change24h":null}}))
        };
        assert!(cache.get(ok).await.is_ok());
        assert!(cache.get(ok).await.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let cache = Cache::new();
        let fail = || async {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        };
        assert!(matches!(cache.get(fail).await, Err(Failure::Unavailable)));
        assert!(matches!(cache.get(fail).await, Err(Failure::Unavailable)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Expired negative entry refetches.
        cache.entry.lock().unwrap().as_mut().unwrap().at -= NEGATIVE;
        assert!(cache.get(ok).await.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        // Expired success refetches.
        cache.entry.lock().unwrap().as_mut().unwrap().at -= FRESH;
        assert!(cache.get(ok).await.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_fetch() {
        let cache = Arc::new(Cache::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let tasks: Vec<_> = (0..20)
            .map(|_| {
                let (cache, calls) = (cache.clone(), calls.clone());
                tokio::spawn(async move {
                    cache
                        .get(|| async {
                            calls.fetch_add(1, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            Some(json!({"SOL":{"usd":1.0,"change24h":null}}))
                        })
                        .await
                        .is_ok()
                })
            })
            .collect();
        for t in tasks {
            assert!(t.await.unwrap());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn hung_fetch_times_out_and_waiters_are_bounded() {
        let cache = Arc::new(Cache::with_timeouts(
            Duration::from_millis(100),
            Duration::from_millis(500),
        ));
        let leader = {
            let cache = cache.clone();
            tokio::spawn(async move { cache.get(std::future::pending::<Option<Value>>).await })
        };
        tokio::task::yield_now().await;
        let waiter = {
            let cache = cache.clone();
            tokio::spawn(async move { cache.get(|| async { None }).await })
        };
        assert!(matches!(leader.await.unwrap(), Err(Failure::Unavailable)));
        // Waiter sees the negative entry, never calls upstream itself.
        assert!(matches!(waiter.await.unwrap(), Err(Failure::Unavailable)));
        assert!(cache.current().is_some_and(|b| b.is_none()));

        // A waiter whose bound expires first gets Timeout, not a second upstream call.
        let cache = Arc::new(Cache::with_timeouts(
            Duration::from_millis(400),
            Duration::from_millis(50),
        ));
        let leader = {
            let cache = cache.clone();
            tokio::spawn(async move { cache.get(std::future::pending).await })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        let called = AtomicUsize::new(0);
        let r = cache
            .get(|| async {
                called.fetch_add(1, Ordering::SeqCst);
                None
            })
            .await;
        assert!(matches!(r, Err(Failure::Timeout)));
        assert_eq!(called.load(Ordering::SeqCst), 0);
        assert!(matches!(leader.await.unwrap(), Err(Failure::Unavailable)));
    }
}
