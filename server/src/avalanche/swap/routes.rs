//! Independent wire checks for the dynamic routers. No broadcast RPC supported.
use super::*;
use crate::{model::Profile, upstream::bounded};
use axum::{routing::post, Json, Router};
use std::sync::{Arc, Mutex};

const OWNER: &str = "0x1111111111111111111111111111111111111111";
const ONE: u128 = 1_000_000_000_000_000_000;
const TOKENS: [(&str, &str); 4] = [
    ("USDC", "b97ef9ef8734c71904d8002f8b6bc66dd9c48a6e"),
    ("USDT", "9702230a8ea53601f5cd2dc00fdbc13d4df4a8c7"),
    ("WETH.e", "49d5c2bdffac6ce2bfdb6640f4f80f226bc10bab"),
    ("BTC.b", "152b9d0fdc40c096757f570a51e494bd4b943e50"),
];

fn quoted(amount: u128, sqrt: &str) -> String {
    format!("0x{amount:064x}{sqrt:0>64}{:064x}{:064x}", 4, 90_000)
}

#[test]
fn directional_sqrt_bounds_and_full_width_values() {
    let btc = Pool {
        token: BTC_B,
        fee: 500,
    };
    let upper = "fffd8963efd1fc6a506488495d951d5263988d26";
    let at_stop = "fffd8963efd1fc6a506488495d951d5263988d25";
    let near_stop = "fffd8963efd1fc6a506488495d951d5263988d24";
    for pool in [btc, LEGACY] {
        assert!(pool.limits(&quoted(200, upper), 50, false).is_err());
        assert!(pool.limits(&quoted(200, "1000276a3"), 50, false).is_err());
        assert!(pool.limits(&quoted(200, near_stop), 50, false).is_ok());
    }
    assert!(btc.limits(&quoted(200, at_stop), 50, false).is_err());
    assert!(LEGACY.limits(&quoted(200, at_stop), 50, false).is_ok());
    assert!(LEGACY.limits(&quoted(200, "1000276a4"), 50, false).is_err());
    assert!(LEGACY.limits(&quoted(200, "1000276a5"), 50, false).is_ok());
    let mut invalid = quoted(200, near_stop);
    invalid.replace_range(130..194, &format!("{:064x}", 1u64 << 32));
    assert!(btc.limits(&invalid, 50, false).is_err());
    assert!(btc
        .limits(
            &quoted(200, near_stop).replace(&format!("{:064x}", 90_000), &"0".repeat(64)),
            50,
            false
        )
        .is_err());
}

#[test]
fn fee_bearing_routes_never_exceed_requested_slippage() {
    for (amount, bps, minimum) in [
        (131, 50, 131),
        (2, 50, 2),
        (1, 500, 1),
        (131, 0, 131),
        (200, 50, 199),
        (20, 500, 19),
        (131, 500, 125),
    ] {
        let q = quoted(amount, "abcdefabcdef");
        assert_eq!(LEGACY.limits(&q, bps, false).unwrap(), (amount, minimum));
        assert!(minimum * 10_000 >= amount * (10_000 - u128::from(bps)));
    }
    assert_eq!(
        LEGACY
            .limits(&quoted(131, "abcdefabcdef"), 50, true)
            .unwrap()
            .1,
        130
    );
}

#[test]
fn shares_round_down_with_a_reserve_only_for_native_gas() {
    assert_eq!(
        Input::Share(10_000).resolve(u128::MAX, false).unwrap(),
        u128::MAX
    );
    assert_eq!(
        Input::Share(3333)
            .resolve(NATIVE_RESERVE + 15_007, true)
            .unwrap(),
        5001
    );
    assert_eq!(Input::Share(5000).resolve(ONE + 1, false).unwrap(), ONE / 2);
    assert!(Input::Share(5000)
        .resolve(NATIVE_RESERVE + 1, true)
        .is_err());
    assert!(Input::Share(10_000)
        .resolve(NATIVE_RESERVE - 1, true)
        .is_err());
}

fn service() -> Services {
    Services::production(Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap())
}

async fn fixture(fault: &'static str) -> (Services, Arc<Mutex<Vec<Value>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = calls.clone();
    let rpc = move |Json(req): Json<Value>| {
        log.lock().unwrap().push(req.clone());
        async move {
            if req[0]["method"] == "eth_chainId" {
                let chain = if fault == "chain" { "0x1" } else { "0xa86a" };
                return Json(json!([
                    {"jsonrpc":"2.0","id":2,"result":"0x2a"},
                    {"jsonrpc":"2.0","id":1,"result":chain}
                ]));
            }
            let balance = 2 * ONE + 1;
            if req[0]["method"] == "eth_call" && req[0]["id"] == 4 {
                let gas = if fault == "empty gas" {
                    "0x0"
                } else {
                    "0xde0b6b3a7640000"
                };
                let id = if fault == "ambiguous gas" { 4 } else { 7 };
                return Json(json!([
                    {"jsonrpc":"2.0","id":id,"result":gas},
                    {"jsonrpc":"2.0","id":4,"result":format!("0x{balance:064x}")}
                ]));
            }
            if req.is_array() {
                let out =
                    |id, n| json!({"jsonrpc":"2.0","id":id,"result":quoted(n,"abcdefabcdef")});
                let error = |id| json!({"jsonrpc":"2.0","id":id,"error":{"code":3}});
                return Json(match fault {
                    "duplicates" => json!([out(10, 55), out(10, 66), error(12), error(13)]),
                    "empty" => json!([error(10), error(11), error(12), error(13)]),
                    "bad" => {
                        json!([out(10,0),out(11,0),error(12),{"jsonrpc":"2.0","id":13,"result":"0xf"}])
                    }
                    "dust" => json!([error(10), out(11, 131), error(12), error(13)]),
                    "tie" => json!([out(12, 65), out(11, 65), out(10, 55), error(13)]),
                    _ => json!([out(13, 50), out(12, 20_000), out(11, 19_999), error(10)]),
                });
            }
            let data = match req["method"].as_str().unwrap() {
                "eth_getBalance" => format!("0x{balance:x}"),
                "eth_gasPrice" => if fault == "price" { "0x0" } else { "0x3" }.into(),
                "eth_estimateGas" => if fault == "gas" { "0x1" } else { "0x2741a" }.into(),
                method => panic!("unexpected RPC {method}"),
            };
            Json(json!({"jsonrpc":"2.0","id":req["id"],"result":data}))
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut s = service();
    s.avax_url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route("/", post(rpc));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (s, calls)
}

#[tokio::test]
async fn best_direct_pool_reconstructs_calldata_and_uses_one_pinned_block() {
    for (symbol, address) in TOKENS {
        let (s, calls) = fixture("").await;
        let p = bounded(s.avax_route(OWNER, ONE, 50, true, symbol))
            .await
            .unwrap();
        assert_eq!(p["fee"], 3000);
        assert_eq!(p["tokenOut"], symbol);
        assert_eq!(p["expectedOut"], "20000");
        assert_eq!(p["minOut"], "19900");
        assert_eq!(p["value"], "0xde0b6b3a7640000");
        assert_eq!(p["preflight"], "gas-estimated");
        assert_eq!(p["to"], ROUTER);
        let data = p["data"].as_str().unwrap();
        assert_eq!(&data[330..338], "04e45aaf");
        assert_eq!(&data[402..466], format!("{address:0>64}"));
        assert_eq!(&data[466..530], format!("{:064x}", 3000));
        assert_eq!(&data[530..594], format!("{:0>64}", &OWNER[2..]));
        assert_eq!(&data[594..658], format!("{ONE:064x}"));
        assert_eq!(&data[658..722], format!("{:064x}", 19_900));
        let events = calls.lock().unwrap();
        assert_eq!(events.len(), 5);
        let quote = events[3].as_array().unwrap();
        assert_eq!(quote.len(), 4);
        for (request, fee) in quote.iter().zip([100, 500, 3000, 10_000]) {
            assert_eq!(request["params"][1], "0x2a");
            assert_eq!(request["params"][0]["to"], QUOTER);
            let d = request["params"][0]["data"].as_str().unwrap();
            assert_eq!(&d[74..138], format!("{address:0>64}"));
            assert_eq!(&d[138..202], format!("{ONE:064x}"));
            assert_eq!(&d[202..266], format!("{fee:064x}"));
        }
        let funds = events
            .iter()
            .find(|r| r["method"] == "eth_getBalance")
            .unwrap();
        assert_eq!(funds["params"], json!([OWNER, "0x2a"]));
        assert_eq!(
            events[4]["params"],
            json!([{"from":OWNER,"to":ROUTER,"value":p["value"],"data":data},"0x2a"])
        );
    }
}

#[tokio::test]
async fn relative_swaps_tie_break_and_exclude_gas_reserve() {
    for native in [true, false] {
        let (s, _) = fixture("tie").await;
        let p = bounded(s.avax_share_route(OWNER, 5000, 50, native, "USDT"))
            .await
            .unwrap();
        let raw = if native {
            ONE - NATIVE_RESERVE / 2
        } else {
            ONE
        };
        assert_eq!(p["fee"], 500);
        assert_eq!(p["amountIn"], raw.to_string());
        assert_eq!(p["balance"], (2 * ONE + 1).to_string());
        assert_eq!(
            p["value"],
            if native {
                format!("0x{raw:x}")
            } else {
                "0x0".into()
            }
        );
    }
}

#[tokio::test]
async fn dust_minimum_is_bound_and_wavax_cannot_pay_for_gas() {
    let (s, _) = fixture("dust").await;
    let plan = bounded(s.avax_route(OWNER, ONE / 100, 50, true, "BTC.b"))
        .await
        .unwrap();
    assert_eq!(plan["minOut"], "131");
    assert_eq!(
        &plan["data"].as_str().unwrap()[658..722],
        format!("{:064x}", 131)
    );
    let (s, calls) = fixture("empty gas").await;
    let plan = bounded(s.avax_route(OWNER, ONE, 50, false, "USDC"))
        .await
        .unwrap();
    assert_eq!(plan["preflight"], "insufficient-avax-for-gas");
    assert_eq!(plan["gasEstimate"], "0x2741a");
    {
        let log = calls.lock().unwrap();
        assert_eq!(log.len(), 5);
        let batch = log.iter().find(|r| r[0]["id"] == 4).unwrap();
        assert_eq!(batch[0]["params"][0]["to"], WAVAX);
        assert_eq!(batch[0]["params"][1], "0x2a");
        assert_eq!(batch[1]["method"], "eth_getBalance");
        assert_eq!(batch[1]["params"], json!([OWNER, "0x2a"]));
    }
    let (s, _) = fixture("ambiguous gas").await;
    assert!(matches!(
        bounded(s.avax_route(OWNER, ONE, 50, false, "USDC")).await,
        Err(Failure::Provider)
    ));
}

#[tokio::test]
async fn rejected_routes_never_substitute_a_different_asset() {
    let (s, calls) = fixture("").await;
    for output in ["", "USDC.e", "USDT.e", "ETH", "BTC", ROUTER, WAVAX] {
        assert!(matches!(
            s.avax_route(OWNER, ONE, 50, true, output).await,
            Err(Failure::Invalid)
        ));
    }
    for share in [0, 10_001, u16::MAX] {
        assert!(matches!(
            s.avax_share_route(OWNER, share, 50, true, "USDC").await,
            Err(Failure::Invalid)
        ));
    }
    assert!(calls.lock().unwrap().is_empty());
    for fault in ["duplicates", "empty", "bad", "chain", "price", "gas"] {
        let (s, calls) = fixture(fault).await;
        assert!(
            matches!(
                s.avax_route(OWNER, ONE, 50, true, "USDT").await,
                Err(Failure::Provider)
            ),
            "{fault}"
        );
        if fault == "chain" {
            assert_eq!(calls.lock().unwrap().len(), 1);
        }
    }
}

#[tokio::test]
#[ignore = "read-only Avalanche mainnet quotes, live pool availability required"]
async fn live_avax_direct_quotes() {
    let s = service();
    for (symbol, _) in TOKENS {
        let plan = bounded(s.avax_route(OWNER, ONE / 100, 50, true, symbol))
            .await
            .unwrap();
        assert_eq!(plan["tokenOut"], symbol);
        assert!(plan["minOut"].as_str().unwrap().parse::<u128>().unwrap() > 0);
        println!(
            "{} {} fee={} amountOut={}",
            plan["blockNumber"], symbol, plan["fee"], plan["expectedOut"]
        );
    }
}
