//! Fixed Avalanche C-Chain exact-input quote and unsigned call. No signing or RPC submission.
use super::{number, quantity, words, Failure, Result, Services, BALANCE_OF, USDC};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

// https://developers.uniswap.org/docs/protocols/v3/deployments/v3-avalanche-deployments
// WETH9() on both Avalanche deployments returns the wrapped native asset WAVAX.
const QUOTER: &str = "0xbe0F5544EC67e9B3b2D979aaA43f18Fd87E6257F";
const ROUTER: &str = "0xbb00FF08d01D300023C629E8fFfFcb65A5a578cE";
const WAVAX: &str = "0xB31f66AA3C1e785363F0875A1B74E27b85FD66c7";
const FEE: u32 = 500;

fn address_word(address: &str) -> String {
    format!("{:0>64}", address[2..].to_ascii_lowercase())
}

fn quote_call(raw: u128) -> String {
    // QuoterV2.quoteExactInputSingle((address,address,uint256,uint24,uint160))
    let input = address_word(WAVAX);
    let output = address_word(USDC);
    format!("0xc6a5026a{input}{output}{raw:064x}{FEE:064x}{:064x}", 0)
}

fn limits(result: &str, bps: u16) -> Result<(u128, u128)> {
    let [amount, sqrt_after, ticks, gas] = words(result)?;
    let expected = number(amount)?;
    // WAVAX sorts before USDC. Reject quotes that reach the router's zeroForOne
    // price limit (MIN_SQRT_RATIO + 1), where the full input may not be spent.
    if expected == 0
        || number(sqrt_after)? <= 4_295_128_740
        || number(ticks)? > u128::from(u32::MAX)
        || number(gas)? == 0
    {
        return Err(Failure::Provider);
    }
    let minimum = expected
        .checked_mul(10_000 - u128::from(bps))
        .ok_or(Failure::Provider)?
        / 10_000;
    if minimum == 0 {
        return Err(Failure::Invalid);
    }
    Ok((expected, minimum))
}

fn router_call(owner: &str, raw: u128, minimum: u128, deadline: u64) -> String {
    // SwapRouter02.exactInputSingle((address,address,uint24,address,uint256,uint256,uint160))
    let input = address_word(WAVAX);
    let output = address_word(USDC);
    let recipient = address_word(owner);
    let swap = format!(
        "04e45aaf{input}{output}{FEE:064x}{recipient}{raw:064x}{minimum:064x}{:064x}",
        0
    );
    // multicall(uint256,bytes[]) with exactly one 228-byte call. Offsets point
    // to the array and its first element. Right-pad the bytes to a word boundary.
    format!(
        "0x5ae401dc{deadline:064x}{:064x}{:064x}{:064x}{:064x}{swap}{:056x}",
        64, 1, 32, 228, 0
    )
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Failure::Unavailable)
}

impl Services {
    pub(crate) async fn avax_swap(
        &self,
        evm: &str,
        raw: u128,
        bps: u16,
        native: bool,
    ) -> Result<Value> {
        let owner = evm.strip_prefix("0x").ok_or(Failure::Invalid)?;
        // 0x01 and 0x02 are special recipient aliases in SwapRouter02.
        if owner.len() != 40
            || !owner.bytes().all(|c| c.is_ascii_hexdigit())
            || matches!(owner.trim_start_matches('0'), "" | "1" | "2")
            || evm.eq_ignore_ascii_case(ROUTER)
            || raw == 0
            || bps > 500
        {
            return Err(Failure::Invalid);
        }
        if quantity(&self.avax_read(1, "eth_chainId", json!([])).await?)? != 43114 {
            return Err(Failure::Provider);
        }
        let block = self.avax_read(2, "eth_blockNumber", json!([])).await?;
        u64::try_from(quantity(&block)?).map_err(|_| Failure::Provider)?;
        let quote = json!([{"to":QUOTER,"data":quote_call(raw)},block]);
        let funds = if native {
            self.avax_read(4, "eth_getBalance", json!([evm, block]))
        } else {
            let data = format!("0x{BALANCE_OF}{}", address_word(evm));
            self.avax_read(4, "eth_call", json!([{"to":WAVAX,"data":data},block]))
        };
        let (quote, funds, price) = tokio::try_join!(
            self.avax_read(3, "eth_call", quote),
            funds,
            self.avax_read(5, "eth_gasPrice", json!([]))
        )?;
        let (expected, minimum) = limits(&quote, bps)?;
        let balance = if native {
            quantity(&funds)?
        } else {
            number(words::<1>(&funds)?[0])?
        };
        let price = quantity(&price)?;
        if price == 0 || price > u128::from(u64::MAX) {
            return Err(Failure::Provider);
        }
        let deadline = now()?.checked_add(120).ok_or(Failure::Unavailable)?;
        let data = router_call(evm, raw, minimum, deadline);
        let value = if native {
            format!("0x{raw:x}")
        } else {
            "0x0".into()
        };
        // Public addresses can request quotes without having funds or an allowance.
        // Never synthesize a gas limit, approval, or a successful simulation.
        let (preflight, estimate) = if balance < raw {
            ("insufficient-balance", None)
        } else {
            let tx = json!({"from":evm,"to":ROUTER,"value":value,"data":data});
            match self
                .avax_read(6, "eth_estimateGas", json!([tx, block]))
                .await
            {
                Ok(hex) => {
                    let gas = quantity(&hex)?;
                    if !(21_000..=1_500_000).contains(&gas) {
                        return Err(Failure::Provider);
                    }
                    let status = if native && balance - raw < price * gas {
                        "insufficient-avax-for-gas"
                    } else {
                        "gas-estimated"
                    };
                    (status, Some(hex))
                }
                Err(Failure::Provider) => ("gas-estimate-unavailable", None),
                Err(e) => return Err(e),
            }
        };
        Ok(json!({
            "kind":"avalanche-swap","chainId":43114,"from":evm,
            "tokenIn":if native {"AVAX"} else {"WAVAX"},"tokenOut":"USDC",
            "amountIn":raw.to_string(),"expectedOut":expected.to_string(),"minOut":minimum.to_string(),
            "slippageBps":bps,"deadline":deadline,"to":ROUTER,"value":value,"data":data,
            "balance":balance.to_string(),"blockNumber":block,"gasPrice":format!("0x{price:x}"),
            "gasEstimate":estimate,"preflight":preflight
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Profile, upstream::bounded};
    use axum::{routing::post, Json, Router};

    const OWNER: &str = "0x1111111111111111111111111111111111111111";
    const ONE: u128 = 1_000_000_000_000_000_000;
    const MIN: u128 = 5_930_650;
    // Independently encoded with the extension's ethers.Interface ABI.
    const QUOTE: &str = concat!(
        "0xc6a5026a",
        "000000000000000000000000b31f66aa3c1e785363f0875a1b74e27b85fd66c7",
        "000000000000000000000000b97ef9ef8734c71904d8002f8b6bc66dd9c48a6e",
        "0000000000000000000000000000000000000000000000000de0b6b3a7640000",
        "00000000000000000000000000000000000000000000000000000000000001f4",
        "0000000000000000000000000000000000000000000000000000000000000000"
    );
    const CALL: &str = concat!(
        "0x5ae401dc",
        "0000000000000000000000000000000000000000000000000000000077359400",
        "0000000000000000000000000000000000000000000000000000000000000040",
        "0000000000000000000000000000000000000000000000000000000000000001",
        "0000000000000000000000000000000000000000000000000000000000000020",
        "00000000000000000000000000000000000000000000000000000000000000e4",
        "04e45aaf000000000000000000000000b31f66aa3c1e785363f0875a1b74e27b",
        "85fd66c7000000000000000000000000b97ef9ef8734c71904d8002f8b6bc66d",
        "d9c48a6e00000000000000000000000000000000000000000000000000000000",
        "000001f400000000000000000000000011111111111111111111111111111111",
        "111111110000000000000000000000000000000000000000000000000de0b6b3",
        "a764000000000000000000000000000000000000000000000000000000000000",
        "005a7e9a00000000000000000000000000000000000000000000000000000000",
        "0000000000000000000000000000000000000000000000000000000000000000"
    );

    #[test]
    fn exact_quotes_and_router_bytes_match_ethers() {
        assert_eq!(quote_call(ONE), QUOTE);
        assert_eq!(router_call(OWNER, ONE, MIN, 2_000_000_000), CALL);
        assert_eq!(limits(&quoted(5_960_453), 50).unwrap(), (5_960_453, MIN));
        assert_eq!(limits(&quoted(100), 0).unwrap().1, 100);
        assert_eq!(limits(&quoted(100), 500).unwrap().1, 95);
    }

    fn quoted(amount: u128) -> String {
        format!(
            "0x{amount:064x}{:064x}{:064x}{:064x}",
            193_476_119_402_498_689_258_045u128, 0, 84_871
        )
    }

    async fn fixture(native: bool, balance: u128, fault: u8) -> Services {
        let app = Router::new().route("/",post(move |Json(req): Json<Value>| async move {
            let id = req["id"].as_u64().unwrap();
            let (method,params,result) = match id {
                1 => ("eth_chainId",json!([]),"0xa86a".to_owned()),
                2 => ("eth_blockNumber",json!([]),"0x42".to_owned()),
                3 => ("eth_call",json!([{"to":QUOTER,"data":QUOTE},"0x42"]),quoted(5_960_453)),
                4 if native => ("eth_getBalance",json!([OWNER,"0x42"]),format!("0x{balance:x}")),
                4 => ("eth_call",json!([{"to":WAVAX,"data":format!("0x70a08231000000000000000000000000{}",&OWNER[2..])},"0x42"]),format!("0x{balance:064x}")),
                5 => ("eth_gasPrice",json!([]),"0x1234".to_owned()),
                6 => {
                    let data = req["params"][0]["data"].as_str().unwrap();
                    let deadline = u64::from_str_radix(&data[10..74], 16).unwrap();
                    let value = if native {"0xde0b6b3a7640000"} else {"0x0"};
                    let tx = json!({"from":OWNER,"to":ROUTER,"value":value,
                        "data":router_call(OWNER,ONE,MIN,deadline)});
                    ("eth_estimateGas",json!([tx,"0x42"]),"0x2741a".to_owned())
                }
                _ => panic!("unexpected RPC call"),
            };
            assert_eq!(req, json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
            if id == u64::from(fault) {
                Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000}}))
            } else {
                Json(json!({"jsonrpc":"2.0","id":id,"result":result}))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile = Profile::configured("provider='ollama'\nmodel='fixture'", |_| None).unwrap();
        let mut service = Services::production(profile);
        service.avax_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        service
    }

    #[tokio::test]
    async fn native_and_wrapped_have_distinct_payment_and_balance_paths() {
        for native in [true, false] {
            let service = fixture(native, 2 * ONE, 0).await;
            let start = now().unwrap();
            let plan = bounded(service.avax_swap(OWNER, ONE, 50, native))
                .await
                .unwrap();
            let deadline = plan["deadline"].as_u64().unwrap();
            assert!((start + 120..=now().unwrap() + 120).contains(&deadline));
            assert_eq!(
                plan,
                json!({
                    "kind":"avalanche-swap","chainId":43114,"from":OWNER,
                    "tokenIn":if native {"AVAX"} else {"WAVAX"},"tokenOut":"USDC",
                    "amountIn": ONE.to_string(),"expectedOut":"5960453","minOut":MIN.to_string(),
                    "slippageBps":50,"deadline":deadline,"to":ROUTER,
                    "value":if native {"0xde0b6b3a7640000"} else {"0x0"},
                    "data":router_call(OWNER,ONE,MIN,deadline),"balance":(2*ONE).to_string(),
                    "blockNumber":"0x42","gasPrice":"0x1234","gasEstimate":"0x2741a","preflight":"gas-estimated"
                })
            );
        }
    }

    #[tokio::test]
    async fn rejected_amounts_special_recipients_and_invalid_quotes() {
        let service = fixture(true, 0, 0).await;
        for alias in [0, 1, 2] {
            let owner = format!("0x{alias:040x}");
            assert!(matches!(
                service.avax_swap(&owner, ONE, 50, true).await,
                Err(Failure::Invalid)
            ));
        }
        for (owner, amount, bps) in [
            (OWNER, 0, 50),
            (OWNER, ONE, 501),
            ("0x", ONE, 0),
            (ROUTER, ONE, 50),
        ] {
            assert!(matches!(
                service.avax_swap(owner, amount, bps, true).await,
                Err(Failure::Invalid)
            ));
        }
        for data in [
            "0x00".into(),
            quoted(0),
            quoted(1),
            quoted(u128::MAX),
            format!("0x{:064x}{}{:064x}", 100, "0".repeat(128), 10),
        ] {
            assert!(limits(&data, 50).is_err());
        }
    }

    #[tokio::test]
    async fn required_reads_fail_closed_and_payment_shortfalls_are_explicit() {
        for id in 1..=5 {
            let service = fixture(true, ONE, id).await;
            assert!(matches!(
                bounded(service.avax_swap(OWNER, ONE, 50, true)).await,
                Err(Failure::Provider)
            ));
        }
        for (native, funds, id, expected) in [
            (true, 0, 0, "insufficient-balance"),
            (true, ONE, 0, "insufficient-avax-for-gas"),
            (false, ONE, 6, "gas-estimate-unavailable"),
        ] {
            let service = fixture(native, funds, id).await;
            let plan = bounded(service.avax_swap(OWNER, ONE, 50, native))
                .await
                .unwrap();
            assert_eq!(plan["preflight"], expected);
            assert_eq!(plan["gasEstimate"].is_null(), funds == 0 || id == 6);
        }
    }
}
