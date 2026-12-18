use super::*;
const BENEFICIARY: &str = "0x2222222222222222222222222222222222222222";

// The wallet has an aToken balance even though getUserAccountData reports
// neither collateral nor debt. Return the batches in reverse order, like an
// RPC provider that finishes the cheaper requests first.
async fn avalanche_receipts(Json(request): Json<Value>) -> Json<Value> {
    rpc_reply(&request, |q| {
        let id = q["id"].as_u64().unwrap();
        let to = q["params"][0]["to"].as_str().unwrap_or_default();
        let result = match id {
            4 | 10 if to.eq_ignore_ascii_case("0x625E7708f30cA75bfd92586e17077590C60eb4cD") => {
                assert_eq!(
                    q["params"][0]["data"],
                    format!("0x70a08231{:0>64}", &EVM[2..])
                );
                assert_eq!(q["params"][1], "0x2a");
                format!("0x{:064x}", 14999)
            }
            4 if to.eq_ignore_ascii_case("0xB97EF9Ef8734C71904D8002F8b6Bc66Dd9c48a6E") => {
                format!("0x{:064x}", 45203)
            }
            5 if q["params"][0]["data"]
                .as_str()
                .is_some_and(|s| s.starts_with("0x70a08231")) =>
            {
                format!("0x{:064x}", 0)
            }
            6 => format!("0x{}{}", "0".repeat(64 * 5), "f".repeat(64)),
            7 | 11..=13 => format!("0x{:064x}", 0),
            _ => return avax_result(q),
        };
        json!({"jsonrpc":"2.0","id":id,"result":result})
    })
}

async fn avalanche_wallet() -> Router {
    let mut svc = services().await;
    svc.avax_url = resilience::fixture(Router::new().route("/", post(avalanche_receipts))).await;
    let url = std::env::var("CWALLET_TEST_DATABASE_URL").unwrap();
    routes(connect(&url, svc).await.unwrap())
}

async fn avalanche_login(r: &Router, seed: u8) -> Value {
    let (status, login) = call(
        r,
        "POST",
        "/v1/login",
        proof(r, seed, Uuid::new_v4()).await,
        "",
    )
    .await;
    assert_eq!(status, 200);
    login
}

fn avalanche_request(login: &Value, message: &str) -> Value {
    json!({"session":login["session"],"message":message,"chain":"avalanche","evm_address":EVM,"uiVersion":1,"avalancheActions":1})
}

fn assert_aave_receipt(reply: &Value) {
    let positions = &reply["ui"]["blocks"][2];
    assert_eq!(positions["type"], "positions", "{reply}");
    let sources = &positions["sources"];
    assert_eq!(sources["aave"]["collateralUsd8"], "0");
    assert_eq!(sources["aave"]["debtUsd8"], "0");
    assert!(sources["aave"]["healthFactor"].is_null());
    assert_eq!(
        sources["aaveReserves"]["USDC"],
        json!({"supplied":"14999","borrowed":"0","decimals":6})
    );
    assert_eq!(
        sources["aaveReserves"]["WAVAX"],
        json!({"supplied":"0","borrowed":"0","decimals":18})
    );
}

#[tokio::test]
async fn avalanche_chat_and_wallet_open_distinguish_supply_from_collateral() {
    let r = avalanche_wallet().await;
    let login = avalanche_login(&r, 237).await;
    let token = login["token"].as_str().unwrap();
    let mut request = avalanche_request(&login, "whats my aave position?");
    let (status, reply) = call(&r, "POST", "/v1/chat", request.clone(), token).await;
    assert_eq!(status, 200, "{reply}");
    assert!(
        reply["answer"].as_str().unwrap().contains("0.014999"),
        "{reply}"
    );
    assert!(reply["plan"].is_null() && reply["action"].is_null());
    assert_aave_receipt(&reply);
    request.as_object_mut().unwrap().remove("message");
    request["event"] = json!("wallet_open");
    request["storageVersion"] = json!(1);
    let (status, opened) = call(&r, "POST", "/v1/chat", request, token).await;
    assert_eq!(status, 200, "{opened}");
    assert_eq!(opened["event"], "wallet_open");
    assert!(opened["plan"].is_null() && opened["action"].is_null());
    assert_aave_receipt(&opened);
}

#[tokio::test]
async fn avalanche_withdraw_and_receipt_redemption_return_user_bound_review_steps() {
    let r = avalanche_wallet().await;
    let login = avalanche_login(&r, 238).await;
    let token = login["token"].as_str().unwrap();
    let mut ids = std::collections::HashSet::new();
    for message in [
        "can you withdrawal all usdc from my aave account ?",
        "lets swap all aavausdc to usdc",
    ] {
        let (status, reply) = call(
            &r,
            "POST",
            "/v1/chat",
            avalanche_request(&login, message),
            token,
        )
        .await;
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["session"], login["session"]);
        assert_eq!(reply["action"], "avalanche", "{reply}");
        assert!(
            reply["answer"].as_str().unwrap().contains("0.014999"),
            "{reply}"
        );
        let plan = &reply["plan"];
        assert_eq!(plan["kind"], "avalanche-aave");
        assert_eq!(plan["operation"], "withdraw");
        assert_eq!(plan["asset"], "USDC");
        assert_eq!(plan["withdrawAll"], true);
        assert_eq!(plan["amount"], "14999");
        assert_eq!(plan["balance"], "14999");
        assert_eq!(plan["balanceKind"], "supplied");
        assert_eq!(plan["preflight"], "balance-and-risk-checked");
        assert_eq!(plan["from"], EVM);
        assert_eq!(plan["to"], "0x794a61358D6845594F94dc1DB02A252b5b4814aD");
        assert_eq!(
            plan["data"],
            format!(
                "0x69328dec{:0>64}{}{:0>64}",
                "b97ef9ef8734c71904d8002f8b6bc66dd9c48a6e",
                "f".repeat(64),
                &EVM[2..]
            )
        );
        assert!(plan["approval"].is_null() && plan["approvalReset"].is_null());
        let ui = &reply["ui"];
        assert!(ids.insert(Uuid::parse_str(ui["id"].as_str().unwrap()).unwrap()));
        assert_eq!(ui["account"], EVM);
        let card = ui["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["type"] == "transaction")
            .unwrap();
        assert_eq!(card["kind"], "avalanche-aave");
        assert_eq!(card["control"], "review");
        assert_eq!(card["steps"], json!(["plan"]));
        assert_eq!(
            card["expiresAt"].as_u64().unwrap(),
            ui["issuedAt"].as_u64().unwrap() + 45
        );
    }
}

#[tokio::test]
async fn avalanche_actions_require_a_negotiated_version_and_the_avalanche_account() {
    let r = avalanche_wallet().await;
    let login = avalanche_login(&r, 239).await;
    let token = login["token"].as_str().unwrap();
    let mut req = avalanche_request(&login, "Balance");
    for open in [false, true] {
        let mut sample = req.clone();
        if open {
            sample.as_object_mut().unwrap().remove("message");
            sample["event"] = json!("wallet_open");
            sample["storageVersion"] = json!(1);
        }
        let mut solana = sample.clone();
        solana["chain"] = json!("solana");
        solana.as_object_mut().unwrap().remove("evm_address");
        let mut wrong_version = sample.clone();
        wrong_version["avalancheActions"] = json!(2);
        let mut wrong_ui = sample.clone();
        wrong_ui["uiVersion"] = json!(2);
        for invalid in [solana, wrong_version, wrong_ui] {
            assert_eq!(call(&r, "POST", "/v1/chat", invalid, token).await.0, 400);
        }
    }
    let mut no_ui = req.clone();
    no_ui.as_object_mut().unwrap().remove("uiVersion");
    assert_eq!(call(&r, "POST", "/v1/chat", no_ui, token).await.0, 400);
    req.as_object_mut().unwrap().remove("avalancheActions");
    let (status, legacy) = call(&r, "POST", "/v1/chat", req, token).await;
    assert_eq!(status, 200, "{legacy}");
    let sources = &legacy["ui"]["blocks"][2]["sources"];
    assert!(sources["aave"].is_object(), "{legacy}");
    assert!(sources.get("aaveReserves").is_none());
    assert!(sources["aave"]["healthFactor"].is_null());
}

async fn turn(s: &Services, text: &str, evm: Option<&str>) -> cards::Turn {
    let owner = public(1);
    upstream::bounded(async {
        let mut fresh = s
            .snapshot_for_turn(&owner, evm, true, portfolio::defi::Scan::for_chat(text))
            .await;
        let details = fresh
            .as_object_mut()
            .unwrap()
            .remove("details")
            .unwrap_or(Value::Null);
        fresh["cards"] = json!(true);
        s.present(
            &owner,
            text,
            &auth::History::new(),
            evm,
            &mut fresh,
            &details,
        )
        .await
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn user_transfer_and_short_followup_keep_the_same_session_without_replaying() {
    let url = std::env::var("CWALLET_TEST_DATABASE_URL").unwrap();
    let state = connect(&url, services().await).await.unwrap();
    let r = routes(state.clone());
    let device = Uuid::new_v4();
    let (_, login) = call(&r, "POST", "/v1/login", proof(&r, 243, device).await, "").await;
    let t = login["token"].as_str().unwrap();
    let recipient = public(33).to_string();
    let input = format!("0.01 сол отправь сюда {recipient}");
    let request = |message: &str| json!({"message":message,"session":login["session"],"chain":"solana","uiVersion":1});
    let (status, first) = call(&r, "POST", "/v1/chat", request(&input), t).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["plan"]["recipient"], recipient);
    assert_eq!(first["plan"]["amount"], "10000000");
    let (status, second) = call(&r, "POST", "/v1/chat", request("делай"), t).await;
    assert_eq!(status, 200, "{second}");
    assert!(second["plan"].is_null() && second["action"].is_null());
    assert_eq!(
        second["ui"]["blocks"][1],
        json!({"type":"builder","control":"open","family":"send","operation":"send"})
    );
    let (_, again) = call(&r, "POST", "/v1/login", proof(&r, 243, device).await, "").await;
    assert_eq!(again["session"], login["session"]);
    assert_eq!(
        again["history"],
        json!([[input, first["answer"]], ["делай", second["answer"]]])
    );
}

#[tokio::test]
async fn typed_coffer_builders_and_read_only_positions_are_separate() {
    let s = services().await;
    let pool = "6NjpZAqu5BHnNf9xMKgesVS6WBGE4ZLT8DvrdsGCjLg5";
    for (query, op) in [
        (format!("Coffer add 1 USDC to {pool}"), "add"),
        (format!("Coffer remove 1 LP from {pool}"), "remove"),
        ("Coffer swap 0.1 SOL to USDC".to_owned(), "swap"),
    ] {
        let reply = turn(&s, &query, None).await;
        assert_eq!(reply.action, Some("coffer"), "{query}");
        assert!(reply.plan.is_none());
        let blocks = reply.ui.unwrap()["blocks"].clone();
        assert!(
            blocks
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["type"] == "builder" && b["family"] == "coffer" && b["operation"] == op),
            "{blocks}"
        );
    }
    for (query, included) in [
        ("Где мои позиции в Кофере?", "Coffer"),
        ("Что у меня в Камино?", "Kamino Lend"),
        ("Покажи мои позиции", "Orca"),
        ("Meteora positions", "Meteora"),
    ] {
        let reply = turn(&s, query, None).await;
        assert!(
            reply.answer.contains(included),
            "{query} {:?}",
            reply.answer
        );
        assert!(reply.plan.is_none() && reply.action.is_none());
        assert_eq!(reply.ui.unwrap()["blocks"][2]["type"], "positions");
    }
}

#[tokio::test]
async fn release_sends_only_current_verified_command_in_the_active_network() {
    let s = services().await;
    for (q, evm, kind, amount) in [
        (
            format!("send 0.01 sol here {}", public(2)),
            None,
            "solana-send",
            "10000000",
        ),
        (
            format!("0,01 сол отправь сюда {}", public(2)),
            None,
            "solana-send",
            "10000000",
        ),
        (
            format!("Envía 0.01 SOL a {}", public(2)),
            None,
            "solana-send",
            "10000000",
        ),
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
    assert_eq!(card["routes"][0]["minimum"], "5.42275");
    assert_eq!(card["routes"][1]["minimum"], "5.373");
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
async fn coffer_operation_questions_explain_without_opening_a_builder() {
    let service = services().await;
    for text in [
        "Coffer swap risks?",
        "Coffer add какие комиссии",
        "Coffer remove fees",
        "Coffer create 怎么做？",
    ] {
        let r = turn(&service, text, None).await;
        assert_eq!(r.answer, "Answer in English.");
        assert!(r.action.is_none() && r.plan.is_none());
        assert_eq!(
            r.ui.unwrap()["blocks"],
            json!([{"type":"text","source":"answer"}])
        );
    }
    let r = turn(&service, "Coffer add 10 USDC", None).await;
    assert_eq!(r.action, Some("coffer"));
    assert_eq!(r.ui.unwrap()["blocks"][1]["operation"], "add");
}

#[tokio::test]
async fn avalanche_local_forms_follow_the_command_parser_without_creating_plans() {
    let s = services().await;
    for (q, family, op) in [
        ("Please wrap 1 AVAX", "avalanche", "wrap"),
        (
            "Can you unwrap 1 WAVAX on Avalanche?",
            "avalanche",
            "unwrap",
        ),
        ("LP?", "avalanche", "lp"),
        ("Please Uniswap LP!", "avalanche", "lp"),
        ("Please send 1 AVAX", "send", "send"),
        ("Uniswap swap 10 USDC to WAVAX", "avalanche", "swap"),
    ] {
        let r = turn(&s, q, Some(EVM)).await;
        assert!(r.plan.is_none());
        assert_eq!(r.action, Some("avalanche"));
        assert_eq!(
            r.ui.unwrap()["blocks"][1],
            json!({"type":"builder","control":"open","family":family,"operation":op}),
            "{q}"
        );
    }
    for q in [
        "Please Uniswap swap 10 USDC to WAVAX",
        "Uniswap swap 1 USDC to WAVAX?",
    ] {
        let r = turn(&s, q, Some(EVM)).await;
        assert!(r.plan.is_none() && r.action.is_none());
        assert_eq!(r.ui.unwrap()["blocks"].as_array().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn quote_card_discards_inconsistent_minimum_or_slippage_independently() {
    let mut s = services().await;
    for (bps, min) in [(50, "5372999"), (100, "5373000"), (0, "5400000")] {
        s.jupiter_url = resilience::fixture(Router::new().route(
            "/",
            get(move || async move {
                Json(
                    json!({"inputMint":SOL,"outputMint":USDC,"inAmount":"100000000",
                "outAmount":"5400000","otherAmountThreshold":min,"slippageBps":bps}),
                )
            }),
        ))
        .await;
        let r = turn(&s, "Quote 0.1 SOL to USDC", None).await;
        assert!(r.plan.is_none() && r.action.is_none());
        assert!(r.answer.contains("Jupiter — unavailable"));
        let card = r.ui.unwrap()["blocks"][1].clone();
        assert_eq!(card["slippageBps"], 50);
        assert_eq!(card["routes"].as_array().unwrap().len(), 1);
        assert_eq!(card["routes"][0]["protocol"], "coffer");
    }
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
    for i in 0..60 {
        let key = if i % 2 == 0 { "a" } else { "b" };
        drop(m.reserve_wallet([192, 0, 2, 4].into(), key, false).unwrap());
    }
    assert_eq!(
        Failure::Retry(2).into_response().headers()["Retry-After"],
        "2"
    );
    assert_eq!(
        Failure::Cooldown.into_response().headers()["Retry-After"],
        "10"
    );
}

#[tokio::test]
async fn demo_wallet_cooldown_survives_reset_device_and_chain_switch() {
    let app = connect(
        &std::env::var("CWALLET_TEST_DATABASE_URL").unwrap(),
        services().await,
    )
    .await
    .unwrap();
    let r = routes(Arc::new(Api {
        services: app.services.clone(),
        memory: Memory::with_demo(true),
        trusted_proxy: None,
        store: Store {
            pool: app.store.pool.clone(),
            key: app.store.key.clone(),
            demo: true,
        },
    }));
    let mut logins = Vec::new();
    for signer in [241, 241, 242] {
        let body = proof(&r, signer, Uuid::new_v4()).await;
        let (status, login) = call(&r, "POST", "/v1/login", body, "").await;
        assert_eq!(status, 200);
        logins.push(login);
    }
    let token = |index: usize| logins[index]["token"].as_str().unwrap();
    assert_ne!(token(0), token(1));
    let balance = |index: usize| json!({"session":logins[index]["session"],"message":"Balance"});
    assert_eq!(
        call(&r, "POST", "/v1/chat", balance(0), token(0)).await.0,
        200
    );
    let (status, reset) = call(&r, "POST", "/v1/reset", json!({}), token(0)).await;
    assert_eq!(status, 200);
    let after_reset = json!({"session":reset["session"],"message":"Balance"});
    assert_eq!(
        call(&r, "POST", "/v1/chat", after_reset, token(0)).await.0,
        429
    );
    let other_chain = json!({"session":logins[1]["session"],"message":"Balance","chain":"avalanche","evm_address":EVM});
    assert_eq!(
        call(&r, "POST", "/v1/chat", other_chain, token(1)).await.0,
        429
    );
    assert_eq!(
        call(&r, "POST", "/v1/chat", balance(2), token(2)).await.0,
        200
    );
}

#[tokio::test]
async fn chrome_compatibility_is_confined_to_unversioned_avalanche_plans() {
    let state = connect(
        &std::env::var("CWALLET_TEST_DATABASE_URL").unwrap(),
        services().await,
    )
    .await
    .unwrap();
    let r = routes(state);
    let auth = call(
        &r,
        "POST",
        "/v1/login",
        proof(&r, 187, Uuid::new_v4()).await,
        "",
    )
    .await
    .1;
    let token = auth["token"].as_str().unwrap();
    let mut body = json!({"message":"Aave borrow 1 USDC","session":auth["session"],"chain":"avalanche","evm_address":EVM});
    let zero = format!("0x{}", "0".repeat(40));
    let mut bad = body.clone();
    bad["uiVersion"] = json!(1);
    bad["evm_address"] = json!(zero);
    assert_eq!(
        call(&r, "POST", "/v1/chat", bad.clone(), token).await.0,
        400
    );
    bad.as_object_mut().unwrap().remove("message");
    bad["event"] = json!("wallet_open");
    bad["storageVersion"] = json!(1);
    assert_eq!(call(&r, "POST", "/v1/chat", bad, token).await.0, 400);

    for rich in [false, true] {
        if rich {
            body["uiVersion"] = json!(1);
        }
        let req = Request::post("/v1/chat")
            .extension(ConnectInfo(
                "127.0.0.1:43000".parse::<SocketAddr>().unwrap(),
            ))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("X-Waillet-Client", "chrome")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = r.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), 200);
        let reply: Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 65536).await.unwrap()).unwrap();
        if rich {
            assert_eq!(reply["plan"]["kind"], "avalanche-aave");
            assert_eq!(reply["action"], "avalanche");
            assert_eq!(reply["ui"]["version"], 1);
        } else {
            assert!(
                reply["plan"].is_null() && reply["action"].is_null() && reply.get("ui").is_none()
            );
            assert!(reply["answer"].as_str().unwrap().contains("Preview only"));
        }
    }
}

#[tokio::test]
async fn paid_capacity_follows_signed_owner_until_expiry_and_never_uses_client_fields() {
    let state = connect(
        &std::env::var("CWALLET_TEST_DATABASE_URL").unwrap(),
        services().await,
    )
    .await
    .unwrap();
    let api = routes(state.clone());
    let owner = public(188).to_string();
    let mut keys = Vec::new();
    for i in [188, 189] {
        let login = call(
            &api,
            "POST",
            "/v1/login",
            proof(&api, i, Uuid::new_v4()).await,
            "",
        )
        .await
        .1;
        keys.push(login);
    }
    let identity = |login: &Value| {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", login["token"].as_str().unwrap())
                .parse()
                .unwrap(),
        );
        (
            state.store.claims(&headers).unwrap(),
            Uuid::parse_str(login["session"].as_str().unwrap()).unwrap(),
        )
    };
    let (alice, sid) = identity(&keys[0]);
    let (bob, other) = identity(&keys[1]);
    let db = &state.store.pool;
    assert!(!state.store.load_turn(&alice, sid).await.unwrap().1);
    sqlx::query("INSERT INTO inference_clients VALUES(sha256($1),now()+interval '1 minute')")
        .bind(owner.as_bytes())
        .execute(db)
        .await
        .unwrap();
    assert!(state.store.load_turn(&alice, sid).await.unwrap().1);
    assert!(!state.store.load_turn(&bob, other).await.unwrap().1);
    assert!(matches!(
        state.store.load_turn(&bob, sid).await,
        Err(Failure::Conflict)
    ));
    let forged = json!({"session":other,"message":"Balance","enrolled":true});
    assert_eq!(
        call(
            &api,
            "POST",
            "/v1/chat",
            forged,
            keys[1]["token"].as_str().unwrap()
        )
        .await
        .0,
        422
    );
    for n in 0..15 {
        drop(
            state
                .memory
                .reserve_wallet(
                    [192, 0, 2, n + 1].into(),
                    &public(20 + n).to_string(),
                    false,
                )
                .unwrap(),
        );
    }
    for (i, want) in [(1, 429), (0, 200)] {
        let login = &keys[i];
        let req = json!({"session":login["session"],"message":"What is a network fee?"});
        let (status, _) = call(
            &api,
            "POST",
            "/v1/chat",
            req,
            login["token"].as_str().unwrap(),
        )
        .await;
        assert_eq!(status, want);
    }
    let charged: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_admissions WHERE wallet_hash=sha256($1))",
    )
    .bind(bob.sub.as_bytes())
    .fetch_one(db)
    .await
    .unwrap();
    assert!(
        !charged,
        "local capacity rejection must roll back durable admission"
    );
    sqlx::query("UPDATE inference_clients SET expires_at=now() WHERE wallet_hash=sha256($1)")
        .bind(owner.as_bytes())
        .execute(db)
        .await
        .unwrap();
    assert!(!state.store.load_turn(&alice, sid).await.unwrap().1);
}

#[tokio::test]
async fn conversational_aave_planner_rechecks_owner_but_never_turns_a_model_reply_into_consent() {
    let mut svc = services().await;
    svc.avax_url = resilience::fixture(Router::new().route("/", post(avalanche_receipts))).await;
    for (reply, expected) in [
        ("WITHDRAW", true),
        ("BORROW", false),
        ("SWAP", false),
        ("POSITION", false),
        ("I can explain this.", false),
    ] {
        svc.profile.url=resilience::fixture(Router::new().route("/",post(move |Json(body):Json<Value>|async move{
            let end=body["messages"].as_array().unwrap().last().unwrap();
            let ctx:Value=serde_json::from_str(end["content"].as_str().unwrap()).unwrap();
            assert_eq!(ctx["candidates"],json!([["WITHDRAW","Aave withdraw all USDC"]]));
            assert_eq!(ctx["myAaveTokenUnits"]["USDC"]["supplied"],"0.014999");
            assert!(ctx.get("address").is_none());
            Json(json!({"done":true,"message":{"content":reply},"prompt_eval_count":17,"eval_count":1}))
        }))).await;
        let owner = public(1);
        let message = "I'd like my entire USDC deposit back from Aave please";
        let mut fresh = json!({"network":"avalanche","address":EVM,"avalancheActions":1,"avalanche":{"aaveReserves":{"USDC":{"supplied":"14999","borrowed":"0"},"WAVAX":{"supplied":"0","borrowed":"0"}}}});
        let turn = upstream::bounded(svc.present(
            &owner,
            message,
            &auth::History::new(),
            Some(EVM),
            &mut fresh,
            &Value::Null,
        ))
        .await
        .unwrap();
        assert!(turn.plan.is_none() && turn.action.is_none());
        let ui = turn.ui.unwrap();
        let blocks = ui["blocks"].as_array().unwrap();
        assert!(!blocks.iter().any(|b| b["type"] == "transaction"));
        assert_eq!(blocks.iter().any(|b| b["type"] == "suggestions"), expected);
        if expected {
            assert!(turn.answer.contains("0.014999"));
            assert_eq!(
                fresh["suggestions"],
                json!([{"command":"Aave withdraw all USDC","demo":false}])
            );
        } else {
            assert_eq!(fresh["suggestions"], json!([]));
        }
    }
}
