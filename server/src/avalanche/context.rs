//! One pinned wallet snapshot for the model. Only validated numeric values leave this module.
use super::{
    decimal, number, quantity, words, Failure, Result, Services, AAVE, ACCOUNT_DATA, BALANCE_OF,
    POSITIONS, USDC,
};
use crate::upstream::{pair_result, parse, read};
use serde_json::{json, Value};

const WAVAX: &str = "0xB31f66AA3C1e785363F0875A1B74E27b85FD66c7";

fn aave_context(data: &str) -> Result<Value> {
    let [collateral, debt, available, threshold, ltv, health] = words(data)?;
    if number(threshold)? > 10_000 || number(ltv)? > 10_000 {
        return Err(Failure::Provider);
    }
    let debt = number(debt)?;
    let health = if debt == 0 {
        // Aave returns uint256::MAX when health is undefined without debt.
        if !health.bytes().all(|b| matches!(b, b'f' | b'F')) && number(health)? != 0 {
            return Err(Failure::Provider);
        }
        None
    } else {
        Some(decimal(number(health)?, 18))
    };
    Ok(json!({
        "collateralUsd8":number(collateral)?.to_string(),
        "debtUsd8":debt.to_string(),
        "availableUsd8":number(available)?.to_string(),
        "healthFactor":health,
    }))
}

fn decode(block: u64, response: &Value) -> Result<Value> {
    // JSON-RPC batches can arrive in any order. Never infer identity from array order.
    let mut replies = [None; 5];
    for item in response.as_array().ok_or(Failure::Provider)? {
        let id = item["id"]
            .as_u64()
            .filter(|id| (3..=7).contains(id))
            .ok_or(Failure::Provider)?;
        if item["jsonrpc"] != "2.0" || replies[(id - 3) as usize].replace(item).is_some() {
            return Err(Failure::Provider);
        }
    }
    let result = |i: usize| {
        replies[i]
            .filter(|item| item.get("error").is_none())
            .and_then(|item| item["result"].as_str())
    };
    let balance = |data: &str| -> Result<String> {
        let [word] = words(data)?;
        Ok(number(word)?.to_string())
    };
    // A failed call is unknown. A successfully read zero is the string "0".
    // Malformed token ABI data invalidates the response rather than producing a balance.
    Ok(json!({
        "block":block,
        "avax":quantity(result(0).ok_or(Failure::Provider)?)?.to_string(),
        "usdc":result(1).map(balance).transpose()?,
        "wavax":result(2).map(balance).transpose()?,
        "aave":result(3).and_then(|raw| aave_context(raw).ok()),
        "uniswapNfts":result(4).and_then(|raw| balance(raw).ok()),
    }))
}

impl Services {
    pub(crate) async fn avax_context(&self, evm: &str) -> Result<Value> {
        let owner = evm
            .strip_prefix("0x")
            .filter(|s| {
                s.len() == 40
                    && s.bytes().all(|b| b.is_ascii_hexdigit())
                    && s.bytes().any(|b| b != b'0')
            })
            .ok_or(Failure::Invalid)?;
        // Chain and height share one request so the refresh budget (5) covers detail reads.
        // Neither carries wallet data; the chain is checked before any wallet query.
        let head = [
            json!({"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}),
            json!({"jsonrpc":"2.0","id":2,"method":"eth_blockNumber","params":[]}),
        ];
        let head = parse(&read(self.http.post(&self.avax_url).json(&head), 1024).await?)?;
        let text = |id| pair_result(&head, id)?.as_str().ok_or(Failure::Provider);
        if quantity(text(1)?)? != 43114 {
            return Err(Failure::Provider);
        }
        let block = text(2)?.to_owned();
        let height = u64::try_from(quantity(&block)?).map_err(|_| Failure::Provider)?;
        let call = |id: u8, to: &str, selector: &str| {
            let data = format!("0x{selector}{owner:0>64}");
            json!({"jsonrpc":"2.0","id":id,"method":"eth_call","params":[{"to":to,"data":data},block]})
        };
        let batch = [
            json!({"jsonrpc":"2.0","id":3,"method":"eth_getBalance","params":[evm,block]}),
            call(4, USDC, BALANCE_OF),
            call(5, WAVAX, BALANCE_OF),
            call(6, AAVE, ACCOUNT_DATA),
            call(7, POSITIONS, BALANCE_OF),
        ];
        let request = self.http.post(&self.avax_url).json(&batch);
        let mut data = decode(height, &parse(&read(request, 4096).await?)?)?;
        let held = data["uniswapNfts"]
            .as_str()
            .and_then(|n| n.parse::<u128>().ok());
        let details = self.avax_details(owner, &block, held).await;
        // Extra keys stay in model context only. The wallet-ui v1 positions block forwards
        // exactly `aave` and `uniswapNfts`, whose shapes are unchanged.
        data["aaveReserves"] = details.reserves.unwrap_or(Value::Null);
        data["uniswapPositions"] = match (held, details.positions) {
            (Some(held), Some(items)) => json!({
                "held":held.to_string(),"shown":items.len(),
                "items":items.iter().map(|p| p.json()).collect::<Vec<_>>(),
            }),
            _ => Value::Null,
        };
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;
    use axum::{routing::post, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    const OWNER: &str = "0x1111111111111111111111111111111111111111";

    fn result(id: u8, data: &str) -> Value {
        json!({"jsonrpc":"2.0","id":id,"result":data})
    }

    fn batch() -> Value {
        json!([
            result(7, &format!("0x{:064x}", 3)),
            result(3, "0xde0b6b3a7640001"),
            result(
                6,
                &format!(
                    "0x{:064x}{:064x}{:064x}{:064x}{:064x}{:064x}",
                    1_000_000_000,
                    400_000_000,
                    350_000_000,
                    8000,
                    7500,
                    2_000_000_000_000_000_000u128
                )
            ),
            result(5, &format!("0x{:064x}", 0)),
            result(4, &format!("0x{:064x}", 1_230_000)),
        ])
    }

    async fn fixture(chain: &'static str) -> (Services, Arc<AtomicUsize>) {
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let app = Router::new().route("/",post(move |Json(req):Json<Value>| async move {
            let response = match count.fetch_add(1,Ordering::Relaxed) {
                0 => {
                    assert_eq!(req,json!([{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]},
                        {"jsonrpc":"2.0","id":2,"method":"eth_blockNumber","params":[]}]));
                    json!([result(2,"0x42"),result(1,chain)])
                }
                1 => {
                    assert_eq!(req.as_array().unwrap().len(),5);
                    assert_eq!(req[0],json!({"jsonrpc":"2.0","id":3,"method":"eth_getBalance","params":[OWNER,"0x42"]}));
                    for (i,(to,selector)) in [(USDC,"70a08231"),(WAVAX,"70a08231"),(AAVE,"bf92857c"),(POSITIONS,"70a08231")].iter().enumerate() {
                        let data = format!("0x{selector}000000000000000000000000{}", &OWNER[2..]);
                        assert_eq!(req[i+1],json!({"jsonrpc":"2.0","id":i+4,"method":"eth_call","params":[{"to":to,"data":data},"0x42"]}));
                    }
                    batch()
                }
                2..=4 => super::super::positions::tests::detail_reply(&req, OWNER, "0x42"),
                _ => panic!("unexpected sixth request"),
            };
            Json(response)
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile = Profile::configured("provider='ollama'\nmodel='fixture'", |_| None).unwrap();
        let mut service = Services::production(profile);
        service.avax_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (service, requests)
    }

    #[tokio::test]
    async fn five_requests_one_block_and_unordered_results() {
        let (s, requests) = fixture("0xa86a").await;
        // The wallet refresh budget is five requests; details must fit inside it.
        let data = crate::upstream::refresh(s.avax_context(OWNER))
            .await
            .unwrap();
        assert_eq!(requests.load(Ordering::Relaxed), 5);
        let position = |id: u8,
                        t0: &str,
                        t1: &str,
                        fee: u32,
                        lo: i32,
                        hi: i32,
                        liq: &str,
                        tick: Option<i32>,
                        status: &str| {
            json!({
            "tokenId":id.to_string(),"token0":t0,"symbol0":"WAVAX","token1":t1,"symbol1":"USDC",
            "feePips":fee,"tickLower":lo,"tickUpper":hi,"currentTick":tick,"liquidity":liq,
            "tokensOwed0":"5","tokensOwed1":"7","status":status})
        };
        let (w, u) = (WAVAX.to_ascii_lowercase(), USDC.to_ascii_lowercase());
        assert_eq!(
            data,
            json!({
                "block":66,"avax":"1000000000000000001","usdc":"1230000","wavax":"0",
                "aave":{"collateralUsd8":"1000000000","debtUsd8":"400000000","availableUsd8":"350000000","healthFactor":"2"},
                "uniswapNfts":"3",
                "aaveReserves":{"USDC":{"decimals":6,"supplied":"1500000","borrowed":"0"},
                    "WAVAX":{"decimals":18,"supplied":"0","borrowed":"100000000000000000"}},
                "uniswapPositions":{"held":"3","shown":3,"items":[
                    position(100,&w,&u,500,-10,10,"99",Some(0),"in-range"),
                    position(101,&w,&u,500,20,30,"5",Some(0),"out-of-range"),
                    position(102,&w,&u,3000,-60,60,"0",None,"closed"),
                ]}
            })
        );
    }

    #[tokio::test]
    async fn wrong_chain_and_malformed_owners_never_send_wallet_data() {
        let (s, requests) = fixture("0xa869").await;
        for bad in [
            "0x",
            "0x0000000000000000000000000000000000000000",
            "0x111111111111111111111111111111111111111Z",
        ] {
            assert!(matches!(s.avax_context(bad).await, Err(Failure::Invalid)));
        }
        assert_eq!(requests.load(Ordering::Relaxed), 0);
        assert!(matches!(
            s.avax_context(OWNER).await,
            Err(Failure::Provider)
        ));
        assert_eq!(requests.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn unavailable_is_distinct_from_zero_and_provider_text_is_discarded() {
        let mut data = batch();
        data[4] = json!({"jsonrpc":"2.0","id":4,"error":{"message":"untrusted-provider-data"}});
        data[0] = result(7, "invalid");
        data[2] = result(6, "0x11");
        let filtered = decode(1, &data).unwrap();
        assert_eq!(
            filtered,
            json!({"block":1,"avax":"1000000000000000001","usdc":null,"wavax":"0","aave":null,"uniswapNfts":null})
        );
        let empty = format!("0x{}{}", "0".repeat(320), "f".repeat(64));
        assert_eq!(
            aave_context(&empty).unwrap(),
            json!({
                "collateralUsd8":"0","debtUsd8":"0","availableUsd8":"0","healthFactor":null
            })
        );
    }

    #[test]
    fn ambiguous_responses_and_invalid_native_or_token_data_are_rejected() {
        for bad in [
            result(99, "0x1"),
            result(4, "0x1"),
            result(3, "0x01"),
            json!({"id":3,"result":"0x1"}),
            json!({"id":"3","jsonrpc":"2.0","result":"0x1"}),
        ] {
            let mut rows = batch();
            rows[1] = bad;
            assert!(decode(42, &rows).is_err());
        }
        let mut duplicate = batch();
        duplicate[0] = result(4, &format!("0x{:064x}", 2));
        assert!(decode(42, &duplicate).is_err());
        let mut rows = batch();
        rows[3] = result(5, "0x01");
        assert!(decode(42, &rows).is_err());
        assert!(decode(42, &json!({})).is_err());
        assert!(decode(42, &json!([])).is_err());
    }
}
