use super::*;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

async fn turn(s: &Services, text: &str, balances: Option<Value>) -> cards::Turn {
    let owner = public(1);
    let result = upstream::bounded(async {
        let mut fresh = s
            .snapshot_for_turn(&owner, None, true, portfolio::defi::Scan::for_chat(text))
            .await;
        let details = fresh
            .as_object_mut()
            .unwrap()
            .remove("details")
            .unwrap_or(Value::Null);
        if let Some(balances) = balances {
            fresh["balances"] = balances;
        }
        fresh["cards"] = json!(true);
        let history = auth::History::from([("Old question".into(), "Private answer".into())]);
        s.present(&owner, text, &history, None, &mut fresh, &details)
            .await
    })
    .await
    .unwrap();
    assert!(result.plan.is_none(), "{text}");
    let ui = result.ui.as_ref().unwrap();
    assert_eq!(ui["account"], owner.to_string());
    assert_eq!(ui["chain"], "solana");
    assert!(ui["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .all(
            |block| !matches!(block["control"].as_str(), Some("review" | "sign"))
                && block["type"] != "transaction"
        ));
    result
}

fn quotes(result: &cards::Turn, input: &str, output: &str, amount: &str) -> Value {
    assert!(result.action.is_none());
    let blocks = &result.ui.as_ref().unwrap()["blocks"];
    assert_eq!(blocks.as_array().unwrap().len(), 2, "{}", result.answer);
    let card = &blocks[1];
    assert_eq!(card["type"], "quotes");
    assert_eq!(card["input"], input);
    assert_eq!(card["output"], output);
    assert_eq!(card["amount"], amount);
    assert_eq!(card["slippageBps"], 50);
    card["routes"].clone()
}

#[tokio::test]
async fn explicit_swap_and_read_only_quote_keep_the_same_verified_prices() {
    let s = services().await;
    let quote = turn(&s, "Quote 0.1 SOL to USDC", None).await;
    assert!(quote.answer.contains("quote only"));
    let routes = quotes(&quote, "SOL", "USDC", "0.1");
    assert_eq!(
        routes,
        json!([
            {"protocol":"coffer","expected":"5.45","minimum":"5.42275"},
            {"protocol":"jupiter","expected":"5.4","minimum":"5.373"}
        ])
    );
    for (command, prefix) in [
        ("Swap 0.1 SOL to USDC", "Swap"),
        ("Свапни 0,1 SOL на USDC", "Обмен"),
    ] {
        let swap = turn(&s, command, None).await;
        assert!(swap.answer.starts_with(prefix), "{}", swap.answer);
        assert_eq!(quotes(&swap, "SOL", "USDC", "0.1"), routes);
    }
    let reverse = turn(&s, "Swap 0.123456 USDC to SOL", None).await;
    let routes = quotes(&reverse, "USDC", "SOL", "0.123456");
    assert_eq!(routes.as_array().unwrap().len(), 1);
    assert_eq!(routes[0]["protocol"], "coffer");
}

#[tokio::test]
async fn shares_use_spendable_lamports_and_only_initialized_usdc() {
    let s = services().await;
    for (command, amount) in [
        ("Свапни половину SOL на USDC", "0.495"),
        ("Swap 25% SOL to USDC", "0.2475"),
        ("Swap 100% SOL to USDC", "0.99"),
        ("Swap 0.01% SOL to USDC", "0.000099"),
    ] {
        let swap = turn(&s, command, None).await;
        quotes(&swap, "SOL", "USDC", amount);
    }
    let odd = turn(
        &s,
        "Swap half SOL to USDC",
        Some(json!({"SOL":"0.010000003"})),
    )
    .await;
    quotes(&odd, "SOL", "USDC", "0.000000001");
    let usdc = turn(
        &s,
        "Swap 25% USDC to SOL",
        Some(json!({
            "SOL":"0.01","USDC":"99","initializedUsdcAta":"1.000007"
        })),
    )
    .await;
    quotes(&usdc, "USDC", "SOL", "0.250001");
}

#[tokio::test]
async fn unknown_or_empty_balances_never_invent_a_share() {
    let s = services().await;
    for (balances, command, reason) in [
        (Value::Null, "Swap half SOL to USDC", "unknown"),
        (json!({"SOL":"0"}), "Swap half SOL to USDC", "No spendable"),
        (
            json!({"SOL":"0.01"}),
            "Swap half SOL to USDC",
            "No spendable",
        ),
        (
            json!({"SOL":"0.009","initializedUsdcAta":"5"}),
            "Swap half USDC to SOL",
            "No spendable",
        ),
        (
            json!({"SOL":"1","USDC":"99"}),
            "Swap half USDC to SOL",
            "unknown",
        ),
    ] {
        let r = turn(&s, command, Some(balances)).await;
        assert!(r.answer.contains(reason), "{}", r.answer);
        assert_eq!(
            r.ui.unwrap()["blocks"][1],
            json!({
                "type":"builder","operation":"swap","control":"open","family":"jupiter"
            })
        );
    }
    let exact = turn(&s, "Swap 0.1 SOL to USDC", Some(json!({"SOL":"0"}))).await;
    assert!(exact.answer.contains("Insufficient funds"));
    quotes(&exact, "SOL", "USDC", "0.1");
}

#[tokio::test]
async fn named_swap_commands_keep_the_explicit_local_builder() {
    let s = services().await;
    for (command, family) in [
        ("Coffer swap 0.1 SOL to USDC", "coffer"),
        ("Свапни 0,1 SOL на USDC через кофер", "coffer"),
        ("Jupiter swap 0.1 SOL to USDC", "jupiter"),
        ("Swap 0.1 SOL to USDC via Jupiter", "jupiter"),
    ] {
        let r = turn(&s, command, None).await;
        assert_eq!(r.action, Some(family), "{command}");
        assert_eq!(
            r.ui.unwrap()["blocks"][1],
            json!({
                "type":"builder","operation":"swap","control":"open","family":family
            })
        );
    }
}

#[tokio::test]
async fn forged_routes_are_removed_and_embedded_transactions_never_escape() {
    let mut s = services().await;
    // The fixture returns a forged Coffer mint for amount 2. Jupiter echoes
    // the wrong amount for that input and a valid but opaque order for 0.1.
    s.jupiter_url = resilience::fixture(Router::new().route(
        "/",
        get(|| async {
            Json(
                json!({"inputMint":SOL,"outputMint":USDC,"inAmount":"100000000",
            "outAmount":"6000000","otherAmountThreshold":"5970000","slippageBps":50,
            "transaction":"untrusted-payload","instruction":"untrusted-payload"}),
            )
        }),
    ))
    .await;
    let swap = turn(&s, "Swap 0.1 SOL to USDC", None).await;
    let routes = quotes(&swap, "SOL", "USDC", "0.1");
    assert_eq!(
        routes[0],
        json!({"protocol":"jupiter","minimum":"5.97","expected":"6"})
    );
    assert_eq!(routes[1]["protocol"], "coffer");
    assert!(!swap.ui.unwrap().to_string().contains("untrusted-payload"));
    let rejected = turn(&s, "Swap 2 SOL to USDC", None).await;
    assert_eq!(quotes(&rejected, "SOL", "USDC", "2"), json!([]));
    assert!(rejected.answer.contains("check prices again"));
}

async fn planner(reply: &'static str) -> (Services, UnboundedReceiver<Value>) {
    let (tx, rx) = unbounded_channel();
    let mut s = services().await;
    s.profile.url = resilience::fixture(Router::new().route("/",post(move |Json(body):Json<Value>| {
        tx.send(body).unwrap();
        async move {
            Json(json!({"done":true,"message":{"content":reply},"prompt_eval_count":17,"eval_count":1}))
        }
    }))).await;
    (s, rx)
}

#[tokio::test]
async fn natural_half_asks_only_for_a_bounded_step_and_recomputes_amount_locally() {
    let (s, mut requests) = planner("HALF").await;
    let message = "Cambia la mitad de SOL a USDC";
    let balances = json!({"SOL":"2.01","USDC":"1","initializedUsdcAta":"1","gasBufferSOL":"0.01"});
    let swap = turn(&s, message, Some(balances.clone())).await;
    quotes(&swap, "SOL", "USDC", "1");
    let body = requests.try_recv().unwrap();
    assert!(requests.try_recv().is_err());
    assert_eq!(body["options"]["num_predict"], 64);
    assert!(body.get("tools").is_none());
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    assert_eq!(body["messages"][0]["content"], crate::swap_plan::GUIDE);
    let intent: Value =
        serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        intent,
        json!({
            "question":message,"input":"SOL","output":"USDC","balances":balances,
            "allowed":["SMALL","HALF","ALL","SKIP"]
        })
    );
}

#[tokio::test]
async fn open_ended_swap_rejects_untrusted_and_out_of_scope_model_choices() {
    for reply in [
        "SKIP",
        "EXACT",
        "HALF 1 SOL",
        r#"{"amount":"99","action":"swap"}"#,
    ] {
        let (s, mut requests) = planner(reply).await;
        let r = turn(&s, "Cambia la mitad de SOL a USDC", None).await;
        assert!(requests.try_recv().is_ok());
        assert!(r.action.is_none());
        assert_eq!(
            r.ui.unwrap()["blocks"],
            json!([{"type":"text","source":"answer"}])
        );
    }
}

#[tokio::test]
async fn pool_metadata_has_no_remote_assets_or_images() {
    let Json(data) = crate::coffer_lp_metadata().await;
    assert_eq!(data["symbol"], "cLP");
    assert_eq!(data["name"], "Coffer SOL-USDC 50/50");
    assert_eq!(data.as_object().unwrap().len(), 3);
    assert!(!data.to_string().contains("http"));
}
