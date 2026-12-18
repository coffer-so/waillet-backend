//! Stateless public Coffer FAQ. No wallet dispatcher, session identity or client-chosen tools.
use crate::{
    agent::overview, faq_knowledge, guard, upstream, App, Failure, Reply, Result, Services, Visitor,
};
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{post, MethodRouter},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use solana_pubkey::Pubkey;
use std::time::Duration;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FaqQuestion {
    question: String,
}

pub(super) fn endpoint(state: App) -> MethodRouter<App> {
    post(ask)
        .options(|| async { StatusCode::NO_CONTENT })
        .layer(DefaultBodyLimit::max(8192))
        .layer(middleware::from_fn_with_state(state, gate))
}

fn allowed_site(headers: &HeaderMap) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    match origins.next() {
        None => true, // A command-line or server-side client.
        Some(origin) => {
            origins.next().is_none()
                && matches!(
                    origin.as_bytes(),
                    b"https://coffer.so" | b"https://www.coffer.so"
                )
        }
    }
}

fn allowed_preflight(headers: &HeaderMap) -> bool {
    let mut method = headers
        .get_all(header::ACCESS_CONTROL_REQUEST_METHOD)
        .iter();
    headers.contains_key(header::ORIGIN)
        && method.next().is_some_and(|m| m == "POST")
        && method.next().is_none()
        && headers
            .get_all(header::ACCESS_CONTROL_REQUEST_HEADERS)
            .iter()
            .all(|h| {
                h.to_str().is_ok_and(|s| {
                    s.split(',')
                        .all(|field| field.trim().eq_ignore_ascii_case("content-type"))
                })
            })
}

// Browser permissions are scoped to this route and never grant credentialed access.
// Bound concurrent parsing and work. Only a valid question reaches durable
// admission. After admission a disconnect cannot restore a slot.
async fn gate(State(s): State<App>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let preflight = request.method() == Method::OPTIONS;
    if !allowed_site(headers) || (preflight && !allowed_preflight(headers)) {
        return (StatusCode::FORBIDDEN, Json(json!({"error":403}))).into_response();
    }
    let origin = headers.get(header::ORIGIN).cloned();
    let mut response = if preflight {
        next.run(request).await
    } else if request.method() != Method::POST {
        StatusCode::METHOD_NOT_ALLOWED.into_response()
    } else {
        upstream::bounded(async {
            let _slot = s
                .memory
                .faq
                .try_acquire()
                .map_err(|_| Failure::Unavailable)?;
            if request.uri().query().is_some()
                || request.headers().contains_key(header::CONTENT_ENCODING)
            {
                return Err(Failure::Invalid);
            }
            Ok(next.run(request).await)
        })
        .await
        .unwrap_or_else(IntoResponse::into_response)
    };
    let h = response.headers_mut();
    h.insert(header::VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = origin {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        h.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("Retry-After"),
        );
        if preflight {
            h.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("POST"),
            );
            h.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("Content-Type"),
            );
            h.insert(
                header::ACCESS_CONTROL_MAX_AGE,
                HeaderValue::from_static("600"),
            );
        }
    }
    response
}

async fn ask(
    State(s): State<App>,
    Visitor(ip): Visitor,
    body: std::result::Result<Json<FaqQuestion>, JsonRejection>,
) -> Response {
    let Json(input) = match body {
        Ok(input) => input,
        Err(error) => {
            let code = match error.status() {
                StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNSUPPORTED_MEDIA_TYPE => {
                    error.status()
                }
                _ => StatusCode::BAD_REQUEST,
            };
            return (code, Json(json!({"error":code.as_u16()}))).into_response();
        }
    };
    answer(&s, ip, &input.question).await.into_response()
}

async fn answer(s: &App, ip: std::net::IpAddr, input: &str) -> Reply {
    let question = input.trim();
    if question.is_empty() || input.chars().count() > 600 || guard::unsafe_text(input) {
        return Err(Failure::Invalid);
    }
    s.store.admit_faq(ip).await?;
    let services = &s.services;
    if let Some(answer) = crate::pool_rank::answer(services, question).await {
        return Ok(Json(json!({"answer":brief(&answer)?})));
    }
    let (stats, tokens, metrics) = tokio::join!(
        public_read(services, "coffer_get_overview", json!({})),
        public_read(services, "coffer_search_tokens", json!({"limit":100})),
        crate::observations::pools(services, question, true),
    );
    let context = json!({
        "question":question,
        "network":"solana-mainnet",
        "documentation":crate::reference::retrieve(question,true),
        "poolReport":crate::observations::scope(&metrics),
        "overviewAtUtc":httpdate::fmt_http_date(std::time::SystemTime::now()),
        "protocolReference":faq_knowledge::references(question),
        "coffer":stats.as_ref().and_then(public_stats),
        "exactTokens":tokens.as_ref().and_then(|v|matching_tokens(question,v)),
    });
    let text = services.answer_faq(context).await.map_err(|error| {
        if matches!(error, Failure::Busy) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            Failure::Retry(86_400 - (now.as_secs() % 86_400) as u32)
        } else {
            error
        }
    })?;
    let text = crate::observations::with_metrics(question, &text, &metrics, 800);
    let answer = brief(&text).inspect_err(|_| services.monitor.fault("model"))?;
    Ok(Json(json!({"answer":answer})))
}

async fn public_read(s: &Services, name: &'static str, arguments: Value) -> Option<Value> {
    // The question, addresses, identity and model output never become tool arguments.
    match tokio::time::timeout(Duration::from_secs(3), s.tool(name, arguments)).await {
        Ok(Ok(value)) => Some(value),
        _ => {
            s.monitor.fault("mcp");
            None
        }
    }
}

fn public_stats(v: &Value) -> Option<Value> {
    if v["network"] != "mainnet" {
        return None;
    }
    let mut result = overview(v);
    let mut versions = vec![];
    if let Some(rows) = v["protocolVersions"].as_array() {
        for row in rows.iter().take(6) {
            let Some(version) = row["version"].as_u64() else {
                continue;
            };
            let mut programs = json!({});
            for key in ["cubicPool", "protocolAdmin", "stld"] {
                if let Some(id) = row["programs"][key]
                    .as_str()
                    .filter(|s| s.parse::<Pubkey>().is_ok())
                {
                    programs[key] = json!(id);
                }
            }
            if programs.as_object().is_some_and(|p| !p.is_empty()) {
                versions.push(json!({"version":version,"programs":programs}));
            }
        }
    }
    result["protocolVersions"] = json!(versions);
    Some(result)
}

// Only exact, unique symbol/mint matches in a complete catalog are usable.
// Do not forward pool names, URLs, recommendations, or arbitrary token metadata.
fn matching_tokens(question: &str, v: &Value) -> Option<Value> {
    let rows = v["tokens"].as_array()?;
    if v.get("network").is_some_and(|n| n != "mainnet")
        || rows.len() > 100
        || v["totalMatches"].as_u64()? != rows.len() as u64
    {
        return None;
    }
    let mut matches = vec![];
    for term in question
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.'))
        .map(|term| term.trim_matches('.'))
        .filter(|s| !s.is_empty())
    {
        let mut found = rows.iter().filter(|r| {
            r["mint"] == term
                || r["symbol"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(term))
        });
        let Some(row) = found.next() else { continue };
        if found.next().is_some() {
            continue;
        }
        let Some(symbol) = row["symbol"].as_str().filter(|s| {
            (1..=16).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        }) else {
            continue;
        };
        let Some(mint) = row["mint"].as_str().filter(|s| s.parse::<Pubkey>().is_ok()) else {
            continue;
        };
        let item = json!({"symbol":symbol, "mint":mint, "poolCount":row["poolCount"].as_u64()});
        if !matches.contains(&item) {
            matches.push(item);
        }
        if matches.len() == 3 {
            break;
        }
    }
    Some(json!(matches))
}

fn brief(text: &str) -> Result<String> {
    let paragraph = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !faq_knowledge::identifier(&paragraph.to_ascii_lowercase(), "coffer")
        || paragraph.chars().count() > 800
    {
        return Err(Failure::Provider);
    }
    Ok(paragraph)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_faq_tokens_exclude_lookalikes_and_incomplete_catalogs() {
        let usdc = json!({"mint":crate::agent::USDC,"symbol":"USDC","poolCount":3});
        let mut catalog = json!({"tokens":[usdc],"totalMatches":1});
        for q in [
            "USDC.e",
            "USDC_FAKE",
            "xxUSDC",
            "USDC-1",
            "USDC9",
            "a.USDC",
            "USD",
        ] {
            assert_eq!(matching_tokens(q, &catalog), Some(json!([])), "{q}");
        }
        for q in ["USDC?", "$usdc.", "USDC USDC", crate::agent::USDC] {
            assert_eq!(matching_tokens(q, &catalog), Some(json!([usdc])), "{q}");
        }
        catalog["totalMatches"] = json!(2);
        assert!(matching_tokens("USDC", &catalog).is_none());
        catalog["tokens"] = json!([usdc, usdc]);
        assert_eq!(matching_tokens("USDC", &catalog), Some(json!([])));
        assert!(public_stats(&json!({"network":"devnet","poolCount":12})).is_none());
        assert!(brief("This is a scoffer.").is_err());
        assert!(brief("Coffer是什么？").is_ok());
    }
}
