//! An unlock event is a read. No conversation creation, save, model or action dispatch.
use crate::{active_account, address, auth, changes, dashboard, yields, App, Failure, Reply};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    net::IpAddr,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Open {
    event: String,
    session: Uuid,
    #[serde(rename = "uiVersion")]
    ui_version: u8,
    #[serde(rename = "avalancheActions")]
    avalanche_actions: Option<u8>,
    #[serde(rename = "storageVersion")]
    storage_version: u8,
    chain: Option<String>,
    evm_address: Option<String>,
    locale: Option<String>,
}

pub(super) async fn open(s: &App, ip: IpAddr, c: auth::Claims, q: Open) -> Reply {
    if q.event != "wallet_open" || q.ui_version != 1 || q.storage_version != 1 {
        return Err(Failure::Invalid);
    }
    let ru = match q.locale.as_deref() {
        None | Some("en") => false,
        Some("ru") => true,
        _ => return Err(Failure::Invalid),
    };
    let evm = active_account(q.chain.as_deref(), q.evm_address.as_deref(), true)?;
    if q.avalanche_actions.is_some_and(|v| v != 1 || evm.is_none()) {
        return Err(Failure::Invalid);
    }
    let _slot = s.memory.reserve(ip, None)?;
    s.store.check_session(&c, q.session).await?;
    s.memory.admit_open(&c.sub, evm.is_some())?;
    let owner = address(&c.sub)?;
    let svc = &s.services;
    let mut fresh = svc
        .snapshot_for_turn(&owner, evm, true, crate::portfolio::defi::Scan::Portfolio)
        .await;
    let details = fresh["details"].take();
    if q.avalanche_actions.is_some() {
        fresh["avalancheActions"] = json!(1);
    }
    let [portfolio, positions] = dashboard::blocks(svc, &fresh, &details).await;
    let tokens = portfolio["tokens"].as_array().expect("portfolio rows");
    let (prices, opportunities) = tokio::join!(
        changes::changes(svc, evm.is_some(), tokens),
        yields::shortlist(svc, evm.is_some(), tokens)
    );
    let answer = heading(&portfolio, &opportunities, ru);
    // A wallet lock or reset can race a slow data provider.
    s.store.check_session(&c, q.session).await?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::Unavailable)?
        .as_secs();
    Ok(Json(json!({
        "event":"wallet_open","storageVersion":1,"session":q.session,
        "answer":answer,"plan":null,"action":null,"suggestions":fresh["suggestions"],
        "ui":{"id":Uuid::new_v4(),"version":1,"account":fresh["address"],"chain":fresh["network"],
          "issuedAt":now,"blocks":[{"type":"text","source":"answer"},portfolio,positions,prices,opportunities]}
    })))
}

fn heading(wallet: &Value, offers: &Value, ru: bool) -> String {
    let mut out = match (ru, wallet["totalUsd"].as_str(), wallet["knownUsd"].as_str()) {
        (true, Some(sum), _) => format!("С возвращением! Оценка токенов в кошельке — ${sum}."),
        (false, Some(sum), _) => format!("Welcome back! Estimated token balance: ${sum}."),
        (true, None, Some(sum)) => {
            format!("С возвращением! Удалось оценить часть токенов на ${sum}.")
        }
        (false, None, Some(sum)) => format!(
            "Welcome back! Tokens with available prices total ${sum}. Some data is missing."
        ),
        (true, None, None) => "С возвращением! Оценка баланса пока недоступна.".into(),
        (false, None, None) => "Welcome back! A USD balance estimate is unavailable.".into(),
    };
    if offers["items"].as_array().is_some_and(|v| !v.is_empty()) {
        out.push_str(if ru {
            " Ниже — ставки по ликвидным рынкам. Доходность может меняться."
        } else {
            " Compare rates across liquid markets below. Yields can change."
        });
    }
    out
}
