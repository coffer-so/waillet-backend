//! Exercise the local wallet API with a disposable identity and one model call.
//! The sole signature is a locally constructed login challenge.
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signer, SigningKey};
use reqwest::{redirect::Policy, Client, RequestBuilder, StatusCode};
use serde_json::{json, Value};
use solana_pubkey::Pubkey;
use std::{
    process::ExitCode,
    time::{Duration, Instant},
};
use uuid::Uuid;

type Check<T> = Result<T, &'static str>;

async fn request(step: &'static str, req: RequestBuilder) -> Check<Value> {
    let start = Instant::now();
    let mut res = req.send().await.map_err(|_| step)?;
    let status = res.status();
    println!(
        "{step} HTTP {} ({} ms)",
        status.as_u16(),
        start.elapsed().as_millis()
    );
    if status != StatusCode::OK {
        return Err(step);
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| step)? {
        if chunk.len() > 65_536 - body.len() {
            return Err(step);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| step)
}

fn nonce(value: &Value) -> Check<&str> {
    value["nonce"]
        .as_str()
        .filter(|s| {
            Uuid::parse_str(s).is_ok_and(|id| {
                id.simple().to_string() == *s && id.get_version() == Some(uuid::Version::Random)
            })
        })
        .ok_or("challenge")
}

fn session(value: &Value) -> Option<Uuid> {
    Uuid::parse_str(value["session"].as_str()?)
        .ok()
        .filter(|id| !id.is_nil())
}

fn valid_answer(reply: &Value, id: Uuid) -> bool {
    session(reply) == Some(id)
        && reply["answer"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        && reply.get("plan") == Some(&Value::Null)
        && reply.get("action") == Some(&Value::Null)
}

fn client() -> Check<Client> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(50))
        .build()
        .map_err(|_| "client")
}

async fn run(port: u16) -> Check<()> {
    let http = client()?;
    let post = |route: &str| http.post(format!("http://127.0.0.1:{port}/v1/{route}"));
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).map_err(|_| "identity")?;
    let key = SigningKey::from_bytes(&seed);
    seed.fill(0);
    let address = Pubkey::new_from_array(key.verifying_key().to_bytes()).to_string();
    let device = Uuid::new_v4();
    let challenge = request(
        "challenge",
        post("challenge").json(&json!({"address":address,"device":device})),
    )
    .await?;
    let nonce = nonce(&challenge)?;
    let text = format!("CWallet login v1\nNetwork: solana:mainnet\nAudience: cwallet-agent\nAddress: {address}\nDevice: {device}\nNonce: {nonce}");
    let signature = STANDARD.encode(key.sign(text.as_bytes()).to_bytes());
    drop(key);
    let login = request(
        "login",
        post("login").json(&json!({
            "address":address,"device":device,"nonce":nonce,"signature":signature
        })),
    )
    .await?;
    let token = login["token"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("login")?;
    let id = session(&login).ok_or("login")?;

    // This explanation path does not fetch portfolio data or involve a chain RPC.
    let question = json!({
        "session": id,
        "chain": "avalanche",
        "evm_address": "0x0000000000000000000000000000000000000000",
        "message": "Explain what a network fee is in one short sentence."
    });
    let answer = request("chat", post("chat").bearer_auth(token).json(&question)).await;
    // Attempt cleanup even if inference failed or returned an unexpected action.
    let reset = request("reset", post("reset").bearer_auth(token).json(&json!({}))).await?;
    if session(&reset).ok_or("reset")? == id {
        return Err("reset");
    }
    if !valid_answer(&answer?, id) {
        return Err("chat");
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let start = Instant::now();
    let result = run(8787).await;
    let ms = start.elapsed().as_millis();
    match result {
        Ok(()) => {
            println!("Inference and reset OK ({ms} ms)");
            ExitCode::SUCCESS
        }
        Err(step) => {
            eprintln!("Check failed at {step} ({ms} ms)");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::HeaderMap, routing::post, Json, Router};
    use ed25519_dalek::{Signature, VerifyingKey};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[test]
    fn rejects_arbitrary_login_bytes_and_non_text_results() {
        let id = Uuid::new_v4();
        for n in [
            "payload",
            "00000000000000000000000000000000",
            "656A38E30E1847A8AB6EB34A303DAACB",
        ] {
            assert!(nonce(&json!({"nonce":n})).is_err());
        }
        let good = json!({"session":id,"answer":"A short answer.","plan":null,"action":null});
        assert!(valid_answer(&good, id));
        for (field, v) in [
            ("answer", json!("  ")),
            ("session", json!(Uuid::new_v4())),
            ("action", json!("send")),
            ("plan", json!({})),
        ] {
            let mut bad = good.clone();
            bad[field] = v;
            assert!(!valid_answer(&bad, id));
        }
    }

    #[tokio::test]
    async fn verifies_signature_authorization_and_reset_after_failure() {
        let id = Uuid::new_v4();
        let attempts = Arc::new(AtomicUsize::new(0));
        let resets = attempts.clone();
        let login = move |Json(body): Json<Value>| async move {
            let address = body["address"].as_str().unwrap();
            let device = body["device"].as_str().unwrap();
            let nonce = nonce(&body).unwrap();
            let text = format!("CWallet login v1\nNetwork: solana:mainnet\nAudience: cwallet-agent\nAddress: {address}\nDevice: {device}\nNonce: {nonce}");
            let key = address.parse::<Pubkey>().unwrap();
            let verifier = VerifyingKey::from_bytes(&key.to_bytes()).unwrap();
            let bytes = STANDARD
                .decode(body["signature"].as_str().unwrap())
                .unwrap();
            verifier
                .verify_strict(text.as_bytes(), &Signature::from_slice(&bytes).unwrap())
                .unwrap();
            Json(json!({"session": id, "token": "fixture"}))
        };
        let chat = move |h: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(h["authorization"], "Bearer fixture");
            assert_eq!(session(&body), Some(id));
            assert_eq!(body["chain"], "avalanche");
            assert_eq!(body["evm_address"].as_str().unwrap().len(), 42);
            let status = if attempts.load(Ordering::SeqCst) == 1 {
                StatusCode::BAD_GATEWAY
            } else {
                StatusCode::OK
            };
            (
                status,
                Json(json!({"session": id, "answer": "Example", "plan": null, "action": null})),
            )
        };
        let reset = move |h: HeaderMap| async move {
            assert_eq!(h["authorization"], "Bearer fixture");
            let next = if resets.fetch_add(1, Ordering::SeqCst) == 2 {
                id
            } else {
                Uuid::new_v4()
            };
            Json(json!({"session": next}))
        };
        let router = Router::new()
            .route(
                "/v1/challenge",
                post(|| async { Json(json!({"nonce": Uuid::new_v4().simple().to_string()})) }),
            )
            .route("/v1/login", post(login))
            .route("/v1/chat", post(chat))
            .route("/v1/reset", post(reset));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        assert_eq!(run(port).await, Ok(()));
        assert_eq!(run(port).await, Err("chat"));
        assert_eq!(run(port).await, Err("reset"));
        task.abort();
    }

    #[tokio::test]
    async fn ignores_redirects_raw_errors_and_excessive_bodies() {
        let router = Router::new()
            .route(
                "/redirect",
                post(|| async { axum::response::Redirect::temporary("/valid") }),
            )
            .route("/valid", post(|| async { Json(json!({})) }))
            .route("/oversize", post(|| async { Json("x".repeat(65_536)) }))
            .route("/malformed", post(|| async { "invalid data" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = client().unwrap();
        for path in ["redirect", "oversize", "malformed"] {
            let req = http.post(format!("{base}/{path}"));
            assert_eq!(request("chat", req).await, Err("chat"));
        }
        task.abort();
    }
}
