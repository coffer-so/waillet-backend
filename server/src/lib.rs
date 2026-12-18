#![forbid(unsafe_code)]

mod advice;
mod agent;
mod auth;
mod avalanche;
mod cards;
mod chain;
mod changes;
mod dashboard;
mod discovery;
mod faq;
mod faq_knowledge;
mod faq_limit;
mod guard;
mod legacy_chrome;
mod lending_rates;
mod local_action;
mod market_facts;
mod market_prices;
mod model;
pub mod monitor;
mod observations;
mod pool_rank;
mod portfolio;
mod prices;
mod public_compute;
mod reference;
mod rpc_config;
mod session;
mod stakes;
mod swap_intent;
mod swap_plan;
mod upstream;
mod usage;
mod welcome;
mod yields;

use auth::{Identity, Proof, Store};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chain::address;
use serde::Deserialize;
use serde_json::{json, Value};
use session::{Memory, Visitor};
use std::{net::IpAddr, sync::Arc, time::Duration};
use upstream::Services;
use uuid::Uuid;

struct Api {
    services: Services,
    memory: Memory,
    trusted_proxy: Option<IpAddr>,
    store: Store,
}
type App = Arc<Api>;
type Reply = Result<Json<Value>>;

#[derive(Debug)]
enum Failure {
    Invalid,
    Unauthorized,
    Busy,
    Cooldown,
    Retry(u32),
    Conflict,
    Provider,
    Timeout,
    Unavailable,
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Invalid => StatusCode::BAD_REQUEST,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Busy | Self::Cooldown | Self::Retry(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Conflict => StatusCode::CONFLICT,
            Self::Provider => StatusCode::BAD_GATEWAY,
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        };
        let mut response = (status, Json(json!({"error":status.as_u16()}))).into_response();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let seconds = match self {
                Self::Retry(secs) => secs,
                Self::Cooldown => 10,
                _ => 60,
            };
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
        }
        response
    }
}
type Result<T> = std::result::Result<T, Failure>;

#[derive(Deserialize)]
#[serde(untagged)]
enum ChatRequest {
    Message(Question),
    Open(welcome::Open),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    message: String,
    session: Uuid,
    chain: Option<String>,
    evm_address: Option<String>,
    #[serde(rename = "uiVersion")]
    ui_version: Option<u8>,
    #[serde(rename = "avalancheActions")]
    avalanche_actions: Option<u8>,
}

async fn challenge(
    State(s): State<App>,
    Visitor(ip): Visitor,
    body: auth::Input<Identity>,
) -> axum::response::Result<Json<Value>> {
    let Json(id) = s.memory.check_auth(ip, body)?;
    let id = s.memory.check_auth(ip, id.validate())?;
    let _slot = s.memory.challenge(ip)?;
    Ok(Json(json!({"nonce":s.store.challenge(id).await?})))
}
async fn login(
    State(s): State<App>,
    Visitor(ip): Visitor,
    body: auth::Input<Proof>,
) -> axum::response::Result<Json<Value>> {
    let Json(proof) = s.memory.check_auth(ip, body)?;
    let proof = s.memory.check_auth(ip, proof.parse())?;
    let _slot = s.memory.login(ip)?;
    Ok(Json(s.store.login(proof).await?))
}
async fn reset(
    State(s): State<App>,
    Visitor(ip): Visitor,
    headers: HeaderMap,
) -> axum::response::Result<Json<Value>> {
    let c = s.memory.check_auth(ip, s.store.claims(&headers))?;
    let _slot = s.memory.reserve(ip, None)?;
    Ok(Json(json!({"session":s.store.current(&c,true).await?.id})))
}
async fn wallet(
    State(s): State<App>,
    Visitor(ip): Visitor,
    headers: HeaderMap,
) -> axum::response::Result<Json<Value>> {
    let c = s.memory.check_auth(ip, s.store.claims(&headers))?;
    let _slot = s.memory.reserve(ip, None)?;
    let assets = s.services.balances(&address(&c.sub)?).await?;
    Ok(Json(
        json!({"network":"mainnet","address":c.sub,"assets":assets}),
    ))
}
async fn chat(
    State(s): State<App>,
    Visitor(ip): Visitor,
    headers: HeaderMap,
    Json(request): Json<ChatRequest>,
) -> Reply {
    let c = s.store.claims(&headers)?;
    // One deadline for the authenticated operation, including SQL admission and save.
    match request {
        ChatRequest::Message(q) => {
            let chrome = legacy_chrome::requested(&headers);
            upstream::bounded(chat_turn(&s, ip, c, q, chrome)).await
        }
        ChatRequest::Open(event) => upstream::bounded_open(welcome::open(&s, ip, c, event)).await,
    }
}

fn active_account<'a>(
    chain: Option<&str>,
    evm_address: Option<&'a str>,
    require_nonzero: bool,
) -> Result<Option<&'a str>> {
    match (chain.unwrap_or("solana"), evm_address) {
        ("solana", None) => Ok(None),
        ("avalanche", Some(a))
            if a.len() == 42
                && a.starts_with("0x")
                && a[2..].bytes().all(|c| c.is_ascii_hexdigit())
                && (!require_nonzero || a[2..].bytes().any(|c| c != b'0')) =>
        {
            Ok(Some(a))
        }
        _ => Err(Failure::Invalid),
    }
}

async fn chat_turn(s: &App, ip: IpAddr, c: auth::Claims, q: Question, chrome: bool) -> Reply {
    let rich = match q.ui_version {
        None => false,
        Some(1) => true,
        _ => return Err(Failure::Invalid),
    };
    let text = q.message.trim();
    let evm = active_account(q.chain.as_deref(), q.evm_address.as_deref(), rich)?;
    if q.avalanche_actions
        .is_some_and(|v| v != 1 || !rich || evm.is_none())
    {
        return Err(Failure::Invalid);
    }
    if text.is_empty() || text.encode_utf16().count() > 1024 {
        return Err(Failure::Invalid);
    }
    // A wallet-side pool creation requires a public metadata URI. Only the exact
    // fixed command may carry it. Never fetch, store or forward that URI.
    let metadata = evm.is_none() && guard::creation_metadata(&q.message);
    let text = if metadata { "Coffer create" } else { text };
    if !metadata && guard::unsafe_text(&q.message) {
        return Err(Failure::Invalid);
    }
    let (convo, enrolled) = s.store.load_turn(&c, q.session).await?;
    // A SQL cooldown rejection spends no in-memory capacity. If the
    // process-wide gate refuses this request, the SQL transaction rolls back.
    let admission = s.store.begin_chat(&c.sub).await?;
    let _slot = s.memory.reserve_wallet(ip, &c.sub, enrolled)?;
    // A restart, fresh token, chain or new device cannot reset this subject's quota.
    // Charge before the first outbound request, even if a provider subsequently fails.
    admission.commit().await.map_err(Failure::from)?;
    let owner = address(&c.sub)?;
    let mut services = s.services.clone();
    services.meter = services.meter.as_ref().map(|m| m.for_wallet(enrolled));
    let mut fresh = services
        .snapshot_for_turn(&owner, evm, rich, portfolio::defi::Scan::for_chat(text))
        .await;
    let cards::Turn {
        answer,
        plan,
        action,
        ui,
    } = if rich {
        let details = fresh
            .as_object_mut()
            .unwrap()
            .remove("details")
            .unwrap_or(Value::Null);
        fresh["cards"] = json!(true);
        if q.avalanche_actions.is_some() {
            fresh["avalancheActions"] = json!(1);
        }
        services
            .present(&owner, text, &convo.history, evm, &mut fresh, &details)
            .await?
    } else {
        let (answer, plan, action) = services
            .respond_with_context(&owner, text, &convo.history, evm, &fresh)
            .await?;
        let mut turn = cards::Turn {
            answer,
            plan,
            action,
            ui: None,
        };
        if chrome && evm.is_some() {
            legacy_chrome::adapt(text, &mut turn);
        }
        turn
    };
    s.store
        .save(
            &c,
            convo,
            if evm.is_some() {
                format!("[Avalanche] {text}")
            } else {
                text.to_owned()
            },
            answer.clone(),
        )
        .await?;
    let mut reply = json!({"session":q.session,"answer":answer,"plan":plan,"action":action,"suggestions":fresh["suggestions"]});
    if let Some(ui) = ui {
        reply["ui"] = ui;
    }
    Ok(Json(reply))
}

fn routes(s: App) -> Router {
    Router::new()
        .route("/health", get(|| async { StatusCode::NO_CONTENT }))
        .route("/ready", get(monitor::ready))
        .route("/v1/challenge", post(challenge))
        .route("/v1/login", post(login))
        .route("/v1/wallet", get(wallet))
        .route("/v1/prices", get(market_prices::public))
        .route("/v1/metadata/coffer-sol-usdc.json", get(coffer_lp_metadata))
        .route("/v1/chat", post(chat))
        .route("/v1/coffer/faq", faq::endpoint(s.clone()))
        .route("/v1/reset", post(reset))
        .layer(DefaultBodyLimit::max(4096))
        .layer(axum::middleware::map_response(
            |mut response: Response| async move {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                response
            },
        ))
        .layer(axum::middleware::from_fn_with_state(
            s.services.monitor.clone(),
            monitor::observe,
        ))
        .with_state(s)
}

// The factory requires a permanent metadata URI. This immutable document
// contains text only and never dereferences a mint or a remote URL.
async fn coffer_lp_metadata() -> Json<Value> {
    Json(
        json!({"name":"Coffer SOL-USDC 50/50","symbol":"cLP","description":"Liquidity provider token for a 50/50 Coffer SOL and USDC pool on Solana."}),
    )
}

fn token_limit(value: Option<&str>) -> Result<u64> {
    value
        .unwrap_or("1000000")
        .parse::<u64>()
        .ok()
        .filter(|v| (1..=i64::MAX as u64).contains(v))
        .ok_or(Failure::Invalid)
}

fn demo_limits(value: Option<&str>) -> Result<bool> {
    match value {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        _ => Err(Failure::Invalid),
    }
}

async fn connect(database_url: &str, mut services: Services) -> Result<App> {
    let demo = demo_limits(std::env::var("WAILLET_DEMO_LIMITS").ok().as_deref())?;
    let trusted_proxy = session::trusted_proxy()?;
    let limit = token_limit(std::env::var("WAILLET_DAILY_TOKEN_LIMIT").ok().as_deref())?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(6)
        .acquire_timeout(Duration::from_secs(4))
        .connect(database_url)
        .await?;
    sqlx::raw_sql(include_str!("../schema.sql"))
        .execute(&pool)
        .await?;
    // A restart signs users out. The next local unlock resumes the durable conversation.
    let mut key = vec![0; 32];
    getrandom::fill(&mut key).map_err(|_| Failure::Unavailable)?;
    services.meter = Some(usage::Meter::new(pool.clone(), limit));
    let state = Arc::new(Api {
        services,
        memory: Memory::with_demo(demo),
        trusted_proxy,
        store: Store { pool, key, demo },
    });
    spawn_sweep(Arc::downgrade(&state), Duration::from_secs(60));
    Ok(state)
}

fn spawn_sweep(weak: std::sync::Weak<Api>, interval: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(s) = weak.upgrade() {
            if s.store.prune().await.is_err() {
                s.services.monitor.fault("sweep");
            }
            drop(s);
            tokio::time::sleep(interval).await;
        }
    })
}

/// Validate proxy and provider configuration before opening listeners or touching the database.
pub fn check_provider(config: &str) -> std::io::Result<()> {
    demo_limits(std::env::var("WAILLET_DEMO_LIMITS").ok().as_deref())
        .map_err(|_| std::io::Error::other("Invalid WAILLET_DEMO_LIMITS"))?;
    session::trusted_proxy()
        .map_err(|_| std::io::Error::other("Invalid WAILLET_TRUSTED_PROXY_IP"))?;
    rpc_config::load()?;
    model::Profile::load(config).map(drop)
}

pub async fn app(database_url: &str, config: &str) -> std::io::Result<Router> {
    Ok(routers(database_url, config).await?.0)
}

pub async fn routers(database_url: &str, config: &str) -> std::io::Result<(Router, Router)> {
    let mut services = Services::production(model::Profile::load(config)?);
    rpc_config::load()?.apply(&mut services);
    let s = connect(database_url, services)
        .await
        .map_err(|_| std::io::Error::other("CWallet database initialization failed"))?;
    Ok((routes(s.clone()), monitor::routes(s)))
}

#[cfg(test)]
mod tests;
