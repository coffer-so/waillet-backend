use super::*;
const BENEFICIARY: &str = "0x2222222222222222222222222222222222222222";

async fn turn(s: &Services, text: &str, evm: Option<&str>) -> cards::Turn {
    let owner = public(1);
    upstream::bounded(async {
        let mut fresh = s.snapshot_for_turn(&owner, evm, true).await;
        let details = fresh
            .as_object_mut()
            .unwrap()
            .remove("details")
            .unwrap_or(Value::Null);
        fresh["cards"] = json!(true);
        s.present(&owner, text, &auth::History::new(), evm, &fresh, &details)
            .await
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn release_sends_only_current_verified_command_in_the_active_network() {
    let s = services().await;
    for (q, evm, kind, amount) in [
        (
            format!("Переведи 0,1 SOL на кошелёк {}", public(2)),
            None,
            "solana-send",
            "100000000",
        ),
        (
            format!("Transfer 1 USDC to {}", public(2)),
            None,
            "solana-send",
            "1000000",
        ),
        (
            format!("send 1 {USDC} {}", public(2)),
            None,
            "solana-send",
            "1000000",
        ),
        (
            format!("send 0.1 AVAX to {BENEFICIARY}"),
            Some(EVM),
            "avalanche-send",
            "100000000000000000",
        ),
    ] {
        let r = turn(&s, &q, evm).await;
        let plan = r.plan.unwrap();
        let ui = r.ui.unwrap();
        assert_eq!(plan["amount"], amount);
        assert_eq!(ui["blocks"].as_array().unwrap().len(), 2);
        let card = &ui["blocks"][1];
        assert_eq!(card["kind"], kind);
        assert_eq!(card["control"], "review");
        assert_eq!(card["source"], "plan");
        assert_eq!(card["steps"], json!(["plan"]));
        assert_eq!(
            card["expiresAt"].as_u64().unwrap(),
            ui["issuedAt"].as_u64().unwrap() + 45
        );
        assert_eq!(evm.is_some(), r.action == Some("avalanche"));
    }
    for (q, chain) in [
        ("send 1 SOL to nobody".into(), None),
        ("отправь 3".into(), None),
        (format!("send 1 UNKNOWN to {}", public(2)), None),
        (format!("send 1 SOL to {BENEFICIARY}"), None),
        (
            format!("send 1 AVAX to {BENEFICIARY} and swap 2"),
            Some(EVM),
        ),
        (format!("send 01 AVAX to {BENEFICIARY}"), Some(EVM)),
        (format!("send 0 AVAX to {BENEFICIARY}"), Some(EVM)),
    ] {
        let result = turn(&s, &q, chain).await;
        assert!(result.plan.is_none() && result.action.is_none());
        assert_eq!(result.ui.unwrap()["blocks"][1]["type"], "builder");
    }
}

#[tokio::test]
async fn text_cannot_create_review_cards_or_call_a_builder() {
    let mut s = services().await;
    for model in ["transfer-text", "action-text", "wallet-view"] {
        s.profile.model = model.into();
        let r = turn(&s, "¿Qué tengo?", None).await;
        assert!(r.plan.is_none() && r.action.is_none());
        let ui = r.ui.unwrap();
        let blocks = ui["blocks"].as_array().unwrap();
        assert!(blocks.iter().all(|b| matches!(
            b["type"].as_str(),
            Some("text" | "portfolio" | "positions" | "suggestions")
        )));
        if model == "wallet-view" {
            assert_eq!(r.answer, "Tu cartera.");
            assert_eq!(blocks[1]["coverage"], "complete");
            assert!(blocks[1]["totalUsd"].is_null());
            assert_eq!(blocks[2]["sources"]["coffer"]["items"][0]["valueUsd"], 5.5);
            assert_eq!(blocks[2]["sources"]["staking"]["count"], 0);
        } else {
            assert_eq!(blocks.len(), 1);
        }
    }
    let quote = turn(&s, "Quote 0.1 SOL to USDC", None).await;
    assert!(quote.plan.is_none());
    let card = quote.ui.unwrap()["blocks"][1].clone();
    assert_eq!(card["routes"][0]["expected"], "5.45");
    assert_eq!(card["routes"][1]["minimum"], "5.3");
    for (q, family) in [
        ("Jupiter swap", "jupiter"),
        ("Coffer create", "coffer"),
        ("Kamino supply 10 USDC", "kamino"),
    ] {
        let r = turn(&s, q, None).await;
        assert!(r.plan.is_none());
        assert_eq!(r.ui.unwrap()["blocks"][1]["family"], family);
    }
    let r = turn(&s, "Баланс", Some(EVM)).await;
    let ui = r.ui.unwrap();
    assert_eq!(ui["blocks"][1]["coverage"], "partial");
    assert_eq!(ui["blocks"][2]["sources"]["uniswapNfts"], "3");
    assert_eq!(ui["blocks"][2]["sources"]["aave"]["healthFactor"], "2");
}

#[tokio::test]
async fn open_is_versioned_read_only_scoped_and_independent_of_chat_quota() {
    let mut svc = services().await;
    svc.profile.model = "unsafe".into();
    let state = connect(&std::env::var("CWALLET_TEST_DATABASE_URL").unwrap(), svc)
        .await
        .unwrap();
    let r = routes(state.clone());
    let address = public(186).to_string();
    let device = Uuid::new_v4();
    let auth = call(&r, "POST", "/v1/login", proof(&r, 186, device).await, "")
        .await
        .1;
    let t = auth["token"].as_str().unwrap();
    let id = &auth["session"];
    let event =
        json!({"session":id,"event":"wallet_open","uiVersion":1,"storageVersion":1,"locale":"ru"});
    assert_eq!(
        call(&r, "POST", "/v1/chat", event.clone(), "anonymous")
            .await
            .0,
        401
    );
    for (key, bad, code) in [
        ("storageVersion", json!(2), 400),
        ("event", json!("trade"), 400),
        ("message", json!("send 1 SOL"), 422),
        ("session", json!(Uuid::new_v4()), 409),
        ("locale", json!("zz"), 400),
        ("uiVersion", json!(2), 400),
        ("chain", json!("avalanche"), 400),
    ] {
        let mut invalid = event.clone();
        invalid[key] = bad;
        assert_eq!(
            call(&r, "POST", "/v1/chat", invalid, t).await.0,
            code,
            "{key}"
        );
    }
    let (status, result) = call(&r, "POST", "/v1/chat", event.clone(), t).await;
    assert_eq!(status, 200);
    assert_eq!(result["ui"]["account"], address);
    assert_eq!(result["event"], "wallet_open");
    assert_eq!(result["storageVersion"], 1);
    assert!(result["plan"].is_null() && result["action"].is_null());
    assert!(result["answer"].as_str().unwrap().contains("возвращением"));
    for (i, key) in [
        "text",
        "portfolio",
        "positions",
        "priceChanges",
        "opportunities",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(result["ui"]["blocks"][i]["type"], *key);
    }
    assert_eq!(call(&r, "POST", "/v1/chat", event.clone(), t).await.0, 429);
    let mut avax = event.clone();
    avax["chain"] = json!("avalanche");
    avax["evm_address"] = json!(EVM);
    let (status, result) = call(&r, "POST", "/v1/chat", avax, t).await;
    assert_eq!(status, 200);
    assert_eq!(result["ui"]["account"], EVM);
    let h: Value = sqlx::query_scalar("SELECT history FROM chats WHERE address=$1 AND device=$2")
        .bind(&address)
        .bind(device)
        .fetch_one(&state.store.pool)
        .await
        .unwrap();
    assert_eq!(h, json!([]));
    let msg = json!({"message":"Balance","uiVersion":1,"session":id});
    let (status, reply) = call(&r, "POST", "/v1/chat", msg.clone(), t).await;
    assert_eq!(status, 200);
    assert_eq!(reply["ui"]["version"], 1);
    assert_eq!(reply["ui"]["blocks"][1]["type"], "portfolio");
    let (status, legacy) = call(
        &r,
        "POST",
        "/v1/chat",
        json!({"message":"Balance","session":id}),
        t,
    )
    .await;
    assert_eq!(status, 200);
    assert!(legacy.get("ui").is_none());
    assert_eq!(call(&r, "POST", "/v1/chat", msg, t).await.0, 429);
    assert_eq!(call(&r, "POST", "/v1/reset", json!({}), t).await.0, 200);
    assert_eq!(call(&r, "POST", "/v1/chat", event, t).await.0, 409);
}

#[test]
fn deployment_flag_is_strict_and_test_limits_allow_two_people() {
    assert!(!demo_limits(None).unwrap() && !demo_limits(Some("0")).unwrap());
    assert!(demo_limits(Some("1")).unwrap());
    assert!(demo_limits(Some("true")).is_err());
    let m = Memory::with_demo(true);
    for i in 0..12 {
        let key = if i % 2 == 0 { "a" } else { "b" };
        drop(m.reserve([192, 0, 2, 4].into(), Some(key)).unwrap());
    }
    assert_eq!(
        Failure::Cooldown.into_response().headers()["Retry-After"],
        "10"
    );
}
