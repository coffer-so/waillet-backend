use crate::{Failure, Result};
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone)]
pub(super) struct Services {
    pub monitor: std::sync::Arc<crate::monitor::Monitor>,
    pub meter: Option<crate::usage::Meter>,
    pub http: Client,
    pub rpc_url: String,
    pub mcp_url: String,
    pub jupiter_url: String,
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
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .expect("HTTP client"),
            rpc_url: std::env::var("CWALLET_RPC_URL")
                .unwrap_or_else(|_| "https://api.mainnet-beta.solana.com".into()),
            mcp_url: "https://mcp.coffer.so/mcp".into(),
            jupiter_url: "https://api.jup.ag/swap/v2/order".into(),
            profile,
            kamino_url: "https://api.kamino.finance".into(),
            vybe_url: "https://api.vybenetwork.xyz/v4/wallets".into(),
            vybe_key: std::env::var("VYBE_API_KEY").ok(),
        }
    }

    pub async fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let req = self
            .http
            .post(&self.rpc_url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
        let body = read(req, 2_097_152).await?;
        rpc_result(&body)
    }

    pub async fn tool(&self, name: &str, arguments: Value) -> Result<Value> {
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
