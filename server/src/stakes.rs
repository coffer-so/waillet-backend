//! Optional portfolio details. The caller verifies the Solana network first.
use crate::{
    chain::address,
    upstream::{parse, read},
    Services,
};
use serde_json::{json, Value};
use solana_pubkey::Pubkey;
use std::{collections::HashSet, time::Duration};
use tokio::time::timeout;

const STAKE: &str = "Stake11111111111111111111111111111111111111";
const TIMEOUT: Duration = Duration::from_secs(3);
const LIMIT: usize = 64;

fn key(value: &Value) -> Option<Pubkey> {
    let key = value.as_str()?.parse().ok()?;
    (key != Pubkey::default()).then_some(key)
}

fn integer(value: &Value) -> Option<u64> {
    let s = value.as_str()?;
    if !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn stakes(owner: &str, data: &Value) -> Option<Value> {
    let rows = data.as_array()?;
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for row in rows {
        let id = key(&row["pubkey"])?;
        let account = &row["account"];
        let parsed = &account["data"]["parsed"];
        let info = &parsed["info"];
        if !seen.insert(id)
            || account["owner"] != STAKE
            || account["executable"] != false
            || account["space"] != 200
            || info["meta"]["authorized"]["withdrawer"] != owner
        {
            return None;
        }
        let state = parsed["type"].as_str()?;
        let (validator, delegated, activation, deactivation) = match state {
            "initialized" if info["stake"].is_null() => (None, 0, None, None),
            "delegated" => {
                let d = &info["stake"]["delegation"];
                let end = integer(&d["deactivationEpoch"])?;
                (
                    Some(key(&d["voter"])?.to_string()),
                    integer(&d["stake"])?,
                    Some(integer(&d["activationEpoch"])?.to_string()),
                    (end != u64::MAX).then(|| end.to_string()),
                )
            }
            _ => return None,
        };
        let balance = account["lamports"].as_u64()?;
        if items.len() < LIMIT {
            // Delegation metadata is not an estimate of current active stake.
            items.push(json!({
                "account":id.to_string(),"state":state,"lamports":balance.to_string(),
                "validator":validator,"delegatedLamports":delegated.to_string(),
                "activationEpoch":activation,"deactivationEpoch":deactivation
            }));
        }
    }
    Some(json!({"count":rows.len(),"items":items}))
}

fn identifier(value: &Value) -> Option<&str> {
    let s = value.as_str()?;
    (s.len() <= 48
        && !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
    .then_some(s)
}

fn indexed(owner: &str, response: &Value) -> Option<Value> {
    let data = &response["data"];
    // The provider binds the wallet in the request path. Check any echoed
    // identity as well, including on an otherwise empty response.
    let matches = |v: &Value| {
        v.get("networkId").is_none_or(|id| id == "solana")
            && ["owner", "walletAddress", "wallet"]
                .iter()
                .all(|key| v.get(*key).is_none_or(|id| id == owner))
    };
    if !response["error"].is_null() || !matches(response) || !matches(data) {
        return None;
    }
    let rows = data["portfolio"].as_array()?;
    let mut items = Vec::new();
    for row in rows {
        if !matches(row) {
            return None;
        }
        let usd = match row.get("value")? {
            Value::Null => None,
            n => Some(n.as_f64().filter(|v| v.is_finite())?),
        };
        let platform = identifier(&row["platformId"])?;
        let kind = identifier(&row["type"])?;
        if items.len() < LIMIT {
            items.push(json!({"platformId":platform,"type":kind,"valueUsd":usd}));
        }
    }
    Some(json!({"count":rows.len(),"items":items}))
}

pub(crate) async fn positions(s: &Services, owner: &str) -> (Value, Value) {
    if address(owner).is_err() {
        return (Value::Null, Value::Null);
    }
    let native = async {
        // StakeStateV2 tag, reserve and staker precede the withdrawer (4+8+32).
        let config = json!({"encoding":"jsonParsed","commitment":"confirmed",
            "filters":[{"dataSize":200},{"memcmp":{"offset":44,"bytes":owner}}]});
        let data = s
            .rpc("getProgramAccounts", json!([STAKE, config]))
            .await
            .ok()?;
        stakes(owner, &data)
    };
    let vybe = async {
        let key = s.vybe_key.as_deref().filter(|key| !key.is_empty())?;
        let req = s
            .http
            .get(format!("{}/{owner}/defi-positions", s.vybe_url))
            .header("X-API-Key", key);
        let body = read(req, 1_048_576).await.ok()?;
        indexed(owner, &parse(&body).ok()?)
    };
    let (a, b) = tokio::join!(timeout(TIMEOUT, native), timeout(TIMEOUT, vybe));
    (
        a.ok().flatten().unwrap_or_default(),
        b.ok().flatten().unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;
    use axum::{
        http::HeaderMap,
        routing::{get, post},
        Json, Router,
    };

    const OWNER: &str = "9hSR6S7WPtxmTojgo6GG3k4yDPecgJY292j7xrsUGWBu";
    const VOTE: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

    fn account() -> Value {
        json!({"pubkey":Pubkey::new_unique().to_string(),"account":{
        "owner":STAKE,"space":200,"executable":false,"lamports":9007199255800000u64,
        "data":{"parsed":{"type":"delegated","info":{"meta":{"authorized":{"withdrawer":OWNER}},
            "stake":{"delegation":{"voter":VOTE,"stake":"9007199254740993","activationEpoch":"38","deactivationEpoch":u64::MAX.to_string()}}
        }}}}})
    }

    #[test]
    fn stake_state_preserves_integer_precision_and_detects_spoofing() {
        let mut a = account();
        let data = stakes(OWNER, &json!([a])).unwrap();
        assert_eq!(
            data["items"][0],
            json!({
                "account":a["pubkey"],"lamports":"9007199255800000","state":"delegated",
                "validator":VOTE,"delegatedLamports":"9007199254740993","activationEpoch":"38","deactivationEpoch":null
            })
        );
        assert!(stakes(VOTE, &json!([a])).is_none());
        assert!(stakes(OWNER, &json!([a, a])).is_none());
        let d = "/account/data/parsed/info/stake/delegation";
        a.pointer_mut(d).unwrap()["deactivationEpoch"] = json!("99");
        assert_eq!(
            stakes(OWNER, &json!([a])).unwrap()["items"][0]["deactivationEpoch"],
            "99"
        );
        for (path, bad) in [
            ("/pubkey", json!("invalid")),
            ("/account/owner", json!(VOTE)),
            ("/account/space", json!(199)),
            ("/account/executable", json!(true)),
            ("/account/data/parsed/type", json!("uninitialized")),
            (
                "/account/data/parsed/info/stake/delegation/voter",
                json!("fake"),
            ),
            (
                "/account/data/parsed/info/stake/delegation/stake",
                json!("+100"),
            ),
        ] {
            let mut bad_row = a.clone();
            *bad_row.pointer_mut(path).unwrap() = bad;
            assert!(stakes(OWNER, &json!([bad_row])).is_none(), "{path}");
        }
        let parsed = &mut a["account"]["data"]["parsed"];
        parsed["type"] = json!("initialized");
        parsed["info"]["stake"] = Value::Null;
        let item = &stakes(OWNER, &json!([a])).unwrap()["items"][0];
        assert_eq!(item["delegatedLamports"], "0");
        assert!(item["validator"].is_null() && item["activationEpoch"].is_null());
        let rows: Vec<_> = (0..65).map(|_| account()).collect();
        let many = stakes(OWNER, &json!(rows)).unwrap();
        assert_eq!(many["count"], 65);
        assert_eq!(many["items"].as_array().unwrap().len(), 64);
    }

    #[test]
    fn indexed_positions_preserve_unknown_valuations_without_upstream_prose() {
        let mut p = json!({"networkId":"solana","platformId":"orca","type":"liquidity",
            "value":null,"label":"arbitrary","link":"untrusted"});
        let data = |p: &Value| json!({"data":{"portfolio":vec![p;65]}});
        let result = indexed(OWNER, &data(&p)).unwrap();
        assert_eq!(result["count"], 65);
        assert_eq!(result["items"].as_array().unwrap().len(), 64);
        assert_eq!(
            result["items"][0],
            json!({"platformId":"orca","type":"liquidity","valueUsd":null})
        );
        for (field, bad) in [
            ("networkId", "ethereum"),
            ("platformId", "<script>"),
            ("type", ""),
            ("owner", VOTE),
            ("value", "NaN"),
        ] {
            let mut invalid = p.clone();
            invalid[field] = json!(bad);
            assert!(indexed(OWNER, &data(&invalid)).is_none());
        }
        assert!(indexed(
            OWNER,
            &json!({"walletAddress":VOTE,"data":{"portfolio":[]}})
        )
        .is_none());
        assert!(indexed(OWNER, &json!({"error":true,"data":{"portfolio":[]}})).is_none());
        p["value"] = json!(-2.5);
        assert_eq!(
            indexed(OWNER, &data(&p)).unwrap()["items"][0]["valueUsd"],
            -2.5
        );
    }

    #[tokio::test]
    async fn partial_sources_do_not_hide_each_other() {
        let rpc = |Json(req): Json<Value>| async move {
            assert_eq!(req["method"], "getProgramAccounts");
            assert_eq!(
                req["params"],
                json!([STAKE,{"encoding":"jsonParsed","commitment":"confirmed",
                "filters":[{"dataSize":200},{"memcmp":{"offset":44,"bytes":OWNER}}]}])
            );
            Json(json!({"id":1,"result":[account()]}))
        };
        let vybe = |headers: HeaderMap| async move {
            assert_eq!(headers["x-api-key"], "fixture");
            Json(json!({"data":{"portfolio":[]}}))
        };
        let router = Router::new()
            .route("/", post(rpc))
            .route(&format!("/{OWNER}/defi-positions"), get(vybe));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = Services::production(Profile::load(include_str!("../agent.toml")).unwrap());
        s.rpc_url = format!("http://{}", listener.local_addr().unwrap());
        s.vybe_url = s.rpc_url.clone();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        s.vybe_key = None;
        let (a, b) = positions(&s, OWNER).await;
        assert_eq!(a["count"], 1);
        assert!(b.is_null());
        s.vybe_key = Some("fixture".into());
        let (a, b) = positions(&s, OWNER).await;
        assert_eq!(a["count"], 1);
        assert_eq!(b["count"], 0);
        s.rpc_url.push_str("/unavailable");
        let (a, b) = positions(&s, OWNER).await;
        assert!(a.is_null());
        assert_eq!(b, json!({"count":0,"items":[]}));
        assert_eq!(positions(&s, "../other").await, (Value::Null, Value::Null));
        task.abort();
    }
}
