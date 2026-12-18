use crate::{Failure, Result};
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};
use std::sync::Arc;
use std::{cell::Cell, future::Future, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const MAX_REQUESTS: u8 = 6;
const MAX_TURN: Duration = Duration::from_secs(25);
tokio::task_local! {
    static REMAINING: Cell<u8>;
    static SCAN_SLOTS: Arc<Semaphore>;
}

// One deadline covers both phases. Each admitted turn can refresh the active
// wallet once, then run one bounded command or a single inference request.
// join! shares the active phase's counter. Never detach workers from this task.
pub(super) async fn refresh<T>(turn: impl Future<Output = T>) -> T {
    REMAINING.scope(Cell::new(5), turn).await
}

// One fixed read graph per authenticated Solana refresh, within the original
// turn deadline. It cannot consume the transfer/quote or model allowance.
pub(super) async fn protocols<T>(reads: impl Future<Output = T>) -> T {
    SCAN_SLOTS
        .scope(
            Arc::new(Semaphore::new(3)),
            REMAINING.scope(Cell::new(20), reads),
        )
        .await
}

async fn scan_permit() -> Result<Option<OwnedSemaphorePermit>> {
    let Ok(slots) = SCAN_SLOTS.try_with(Arc::clone) else {
        return Ok(None);
    };
    slots
        .acquire_owned()
        .await
        .map(Some)
        .map_err(|_| Failure::Busy)
}

pub(super) async fn bounded<T>(turn: impl Future<Output = Result<T>>) -> Result<T> {
    within(MAX_TURN, turn).await
}

// A read-only opening may request two indexes, three spot batches,
// one historical batch and one shared opportunities refresh. No model.
pub(super) async fn bounded_open<T>(turn: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(MAX_TURN, REMAINING.scope(Cell::new(7), turn))
        .await
        .map_err(|_| Failure::Timeout)?
}

async fn within<T>(duration: Duration, turn: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(duration, REMAINING.scope(Cell::new(MAX_REQUESTS), turn))
        .await
        .map_err(|_| Failure::Timeout)?
}

fn charge() -> Result<()> {
    // Non-chat reads and internal monitoring use separate endpoint limits.
    REMAINING
        .try_with(|remaining| {
            let next = remaining.get().checked_sub(1).ok_or(Failure::Busy)?;
            remaining.set(next);
            Ok(())
        })
        .unwrap_or(Ok(()))
}

#[derive(Clone)]
pub(super) struct Services {
    pub monitor: std::sync::Arc<crate::monitor::Monitor>,
    pub meter: Option<crate::usage::Meter>,
    pub http: Client,
    pub rpc_url: String,
    pub mcp_url: String,
    pub jupiter_url: String,
    pub prices_url: String,
    pub meteora_url: String,
    pub yields_url: String,
    pub history_url: String,
    pub index_url: String,
    pub avax_url: String,
    pub profile: crate::model::Profile,
    pub kamino_url: String,
    pub vybe_url: String,
    pub vybe_key: Option<String>,
}

impl Services {
    pub fn production(profile: crate::model::Profile) -> Self {
        Self {
            monitor: Default::default(),
            meter: None,
            http: Client::builder()
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(8))
                .retry(reqwest::retry::never())
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .expect("HTTP client"),
            rpc_url: crate::rpc_config::SOLANA.into(),
            mcp_url: "https://mcp.coffer.so/mcp".into(),
            avax_url: crate::rpc_config::AVALANCHE.into(),
            yields_url: "https://yields.llama.fi/pools".into(),
            history_url: "https://coins.llama.fi/prices/historical".into(),
            meteora_url: "https://dlmm.datapi.meteora.ag/pools".into(),
            prices_url: "https://coins.llama.fi/prices/current".into(),
            index_url: "https://data-api.avax.network/v1/chains/43114/addresses".into(),
            jupiter_url: "https://api.jup.ag/swap/v2/build".into(),
            profile,
            kamino_url: "https://api.kamino.finance".into(),
            vybe_url: "https://api.vybenetwork.xyz/v4/wallets".into(),
            vybe_key: std::env::var("VYBE_API_KEY").ok(),
        }
    }

    pub async fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        if !matches!(
            method,
            "getGenesisHash"
                | "getBalance"
                | "getTokenAccountsByOwner"
                | "getMultipleAccounts"
                | "getLatestBlockhash"
                | "getFeeForMessage"
                | "getProgramAccounts"
                | "getBlockHeight"
                | "getMinimumBalanceForRentExemption"
        ) {
            return Err(Failure::Invalid);
        }
        let req = self
            .http
            .post(&self.rpc_url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
        let body = read(req, 2_097_152).await?;
        rpc_result(&body)
    }

    pub async fn tool(&self, name: &str, arguments: Value) -> Result<Value> {
        if !matches!(
            name,
            "coffer_get_overview"
                | "coffer_quote_swap"
                | "coffer_search_tokens"
                | "coffer_list_pools"
                | "coffer_get_pool"
                | "coffer_get_wallet_positions"
        ) {
            return Err(Failure::Invalid);
        }
        let req=self.http.post(&self.mcp_url)
            .header("Accept","application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}));
        let body = read(req, 65_536).await?;
        let data = body
            .lines()
            .find_map(|line| line.strip_prefix("data:"))
            .unwrap_or(&body);
        let result = rpc_result(data)?;
        if result["isError"] == true {
            return Err(Failure::Provider);
        }
        parse(
            result["content"][0]["text"]
                .as_str()
                .ok_or(Failure::Provider)?,
        )
    }
}

pub(super) fn pair_result(batch: &Value, id: u64) -> Result<&Value> {
    // Each batch has exactly two distinct expected IDs. Responses may be reordered.
    let row = batch
        .as_array()
        .filter(|v| v.len() == 2)
        .and_then(|v| v.iter().find(|r| r["id"] == id))
        .ok_or(Failure::Provider)?;
    if row["jsonrpc"] != "2.0" || row.get("error").is_some() || row["result"].is_null() {
        return Err(Failure::Provider);
    }
    Ok(&row["result"])
}

pub(super) fn parse(text: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|_| Failure::Provider)
}

fn rpc_result(body: &str) -> Result<Value> {
    let v = parse(body)?;
    if v["id"] != 1 || !v["error"].is_null() || v["result"].is_null() {
        return Err(Failure::Provider);
    }
    Ok(v["result"].clone())
}

pub(super) async fn read(request: RequestBuilder, max: usize) -> Result<String> {
    charge()?;
    // Admission and reading the entire body share the adapter's timeout.
    let _slot = scan_permit().await?;
    let mut res = request.send().await.map_err(|_| Failure::Provider)?;
    if !res.status().is_success() {
        return Err(Failure::Provider);
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| Failure::Provider)? {
        if chunk.len() > max - body.len() {
            return Err(Failure::Provider);
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| Failure::Provider)
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[tokio::test]
    async fn protocol_scan_limits_bursts_without_spending_the_action_budget() {
        bounded(async {
            protocols(async {
                let first = scan_permit().await?.unwrap();
                let _second = scan_permit().await?.unwrap();
                let _third = scan_permit().await?.unwrap();
                assert!(
                    tokio::time::timeout(Duration::from_millis(5), scan_permit())
                        .await
                        .is_err()
                );
                drop(first);
                let _fourth = scan_permit().await?.unwrap();
                for _ in 0..20 {
                    charge()?;
                }
                assert!(matches!(charge(), Err(Failure::Busy)));
                Ok::<_, Failure>(())
            })
            .await?;
            assert!(scan_permit().await?.is_none());
            for _ in 0..MAX_REQUESTS {
                charge()?;
            }
            assert!(matches!(charge(), Err(Failure::Busy)));
            Ok(())
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn concurrent_sources_share_one_bound_but_independent_turns_do_not() {
        async fn consume() -> Result<()> {
            let half = || async {
                for _ in 0..3 {
                    tokio::task::yield_now().await;
                    charge()?;
                }
                Ok::<_, Failure>(())
            };
            tokio::try_join!(half(), half())?;
            assert!(matches!(charge(), Err(Failure::Busy)));
            assert!(matches!(charge(), Err(Failure::Busy)));
            Ok(())
        }
        let (one, two) = tokio::join!(bounded(consume()), bounded(consume()));
        one.unwrap();
        two.unwrap();
        charge().unwrap();
    }

    #[tokio::test]
    async fn deadline_cancels_the_turn() {
        let never = std::future::pending::<Result<()>>();
        assert!(matches!(
            within(Duration::from_millis(5), never).await,
            Err(Failure::Timeout)
        ));
    }
}
