//! Unsigned Avalanche C-Chain exact-input swaps. The planner selects an asset,
//! not calldata or a destination. Only a wallet can sign and submit a call.
use super::{number, quantity, words, Failure, Result, Services, BALANCE_OF, USDC};
use crate::upstream::{pair_result, parse, read};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

// https://developers.uniswap.org/docs/protocols/v3/deployments/v3-avalanche-deployments
// WETH9() on both Avalanche deployments returns the wrapped native asset WAVAX.
const QUOTER: &str = "0xbe0F5544EC67e9B3b2D979aaA43f18Fd87E6257F";
const ROUTER: &str = "0xbb00FF08d01D300023C629E8fFfFcb65A5a578cE";
const WAVAX: &str = "0xB31f66AA3C1e785363F0875A1B74E27b85FD66c7";
// Underlyings from https://github.com/bgd-labs/aave-address-book/blob/main/src/AaveV3Avalanche.sol
const USDT: &str = "0x9702230A8Ea53601f5cD2dc00fDBc13d4dF4A8c7";
const WETH_E: &str = "0x49D5c2BdFfac6CE2BFdB6640F4F80f226bc10bAB";
const BTC_B: &str = "0x152b9d0FdC40C096757F570A51E494bd4b943E50";
const FEES: [u32; 4] = [100, 500, 3000, 10000];
const NATIVE_RESERVE: u128 = 20_000_000_000_000_000;
const LEGACY: Pool = Pool {
    token: USDC,
    fee: 500,
};

#[derive(Clone, Copy)]
enum Input {
    Amount(u128),
    Share(u16),
}

impl Input {
    fn resolve(self, balance: u128, native: bool) -> Result<u128> {
        match self {
            Self::Amount(raw) => Ok(raw),
            Self::Share(bps) => {
                let spendable = if native {
                    balance
                        .checked_sub(NATIVE_RESERVE)
                        .ok_or(Failure::Invalid)?
                } else {
                    balance
                };
                // Exact floor over the full u128 domain, without multiplying a
                // potentially large balance by 10,000 before dividing.
                let frac = u128::from(bps);
                let raw = spendable / 10_000 * frac + spendable % 10_000 * frac / 10_000;
                if raw == 0 {
                    return Err(Failure::Invalid);
                }
                Ok(raw)
            }
        }
    }
}

fn address_word(address: &str) -> String {
    format!("{:0>64}", address[2..].to_ascii_lowercase())
}

#[derive(Clone, Copy)]
struct Pool {
    token: &'static str,
    fee: u32,
}

impl Pool {
    fn quote_call(self, raw: u128) -> String {
        // QuoterV2.quoteExactInputSingle((address,address,uint256,uint24,uint160))
        let input = address_word(WAVAX);
        let output = address_word(self.token);
        format!(
            "c6a5026a{input}{output}{raw:064x}{:064x}{:064x}",
            self.fee, 0
        )
    }

    fn limits(self, result: &str, bps: u16, legacy: bool) -> Result<(u128, u128)> {
        let [amount, sqrt_after, ticks, gas] = words(result)?;
        let expected = number(amount)?;
        // TickMath bounds are uint160. Compare both limbs without narrowing.
        // QuoterV2 and SwapRouter02 stop one unit inside the directional
        // bound. Reaching it could leave input unspent in the router.
        const MAX: (u128, u128) = (0xfffd8963, 0xefd1fc6a506488495d951d5263988d26);
        let sqrt = (number(&sqrt_after[..32])?, number(&sqrt_after[32..])?);
        let zero_for_one = WAVAX.to_ascii_lowercase() < self.token.to_ascii_lowercase();
        let lower = (0, 4_295_128_739 + u128::from(zero_for_one));
        let upper = (MAX.0, MAX.1 - u128::from(!zero_for_one));
        if expected == 0
            || sqrt <= lower
            || sqrt >= upper
            || number(ticks)? > u128::from(u32::MAX)
            || number(gas)? == 0
        {
            return Err(Failure::Provider);
        }
        let scaled = expected
            .checked_mul(10_000 - u128::from(bps))
            .ok_or(Failure::Provider)?;
        // Rounding down permits losses beyond the requested tolerance on
        // small quotes. Only the original wallet wire format requires floor.
        let minimum = if legacy {
            scaled / 10_000
        } else {
            scaled.div_ceil(10_000)
        };
        if minimum == 0 {
            return Err(Failure::Invalid);
        }
        Ok((expected, minimum))
    }

    fn router_call(self, owner: &str, raw: u128, minimum: u128, deadline: u64) -> String {
        // SwapRouter02.exactInputSingle((address,address,uint24,address,uint256,uint256,uint160))
        let input = address_word(WAVAX);
        let output = address_word(self.token);
        let recipient = address_word(owner);
        let swap = format!(
            "04e45aaf{input}{output}{:064x}{recipient}{raw:064x}{minimum:064x}{:064x}",
            self.fee, 0
        );
        // multicall(uint256,bytes[]) with exactly one 228-byte call. Offsets point
        // to the array and its first element. Right-pad the bytes to a word boundary.
        format!(
            "0x5ae401dc{deadline:064x}{:064x}{:064x}{:064x}{:064x}{swap}{:056x}",
            64, 1, 32, 228, 0
        )
    }
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Failure::Unavailable)
}

impl Services {
    // Older clients reconstruct a fixed WAVAX/USDC pool and reject extra fields.
    pub(crate) async fn avax_swap(
        &self,
        evm: &str,
        raw: u128,
        bps: u16,
        native: bool,
    ) -> Result<Value> {
        self.swap_plan(evm, Input::Amount(raw), bps, native, None)
            .await
    }

    pub(crate) async fn avax_route(
        &self,
        evm: &str,
        raw: u128,
        bps: u16,
        native: bool,
        output: &str,
    ) -> Result<Value> {
        self.swap_plan(evm, Input::Amount(raw), bps, native, Some(output))
            .await
    }

    pub(crate) async fn avax_share_route(
        &self,
        evm: &str,
        share_bps: u16,
        bps: u16,
        native: bool,
        output: &str,
    ) -> Result<Value> {
        self.swap_plan(evm, Input::Share(share_bps), bps, native, Some(output))
            .await
    }

    async fn swap_quote(
        &self,
        token: &'static str,
        raw: u128,
        bps: u16,
        block: &str,
        legacy: bool,
    ) -> Result<(Pool, u128, u128)> {
        if legacy {
            let data = format!("0x{}", LEGACY.quote_call(raw));
            let quote = self
                .avax_read(3, "eth_call", json!([{"to":QUOTER,"data":data},block]))
                .await?;
            let (expected, minimum) = LEGACY.limits(&quote, bps, true)?;
            return Ok((LEGACY, expected, minimum));
        }
        let pools = FEES.map(|fee| Pool { token, fee });
        let calls: Vec<_> = pools
            .iter()
            .enumerate()
            .map(|(i, pool)| (10 + i as u8, QUOTER, pool.quote_call(raw)))
            .collect();
        let results = self.avax_batch(block, &calls, 8192).await?;
        // A missing pool normally reverts. Never switch output assets when
        // no requested pair can be quoted. Break amount ties by lower fee.
        pools
            .into_iter()
            .zip(results)
            .filter_map(|(pool, result)| {
                let (expected, minimum) = pool.limits(&result?, bps, false).ok()?;
                Some((pool, expected, minimum))
            })
            .max_by_key(|(pool, expected, _)| (*expected, std::cmp::Reverse(pool.fee)))
            .ok_or(Failure::Provider)
    }

    // Return input funds and spendable native balance for gas. WAVAX cannot
    // pay for gas, so require a separate native read at the same block.
    async fn swap_funds(&self, evm: &str, block: &str, native: bool) -> Result<(u128, u128)> {
        if native {
            let value = self
                .avax_read(4, "eth_getBalance", json!([evm, block]))
                .await?;
            let balance = quantity(&value)?;
            return Ok((balance, balance));
        }
        let data = format!("0x{BALANCE_OF}{}", address_word(evm));
        let batch = [
            json!({"jsonrpc":"2.0","id":4,"method":"eth_call","params":[{"to":WAVAX,"data":data},block]}),
            json!({"jsonrpc":"2.0","id":7,"method":"eth_getBalance","params":[evm,block]}),
        ];
        let response = parse(&read(self.http.post(&self.avax_url).json(&batch), 1024).await?)?;
        let text = |id| {
            pair_result(&response, id)?
                .as_str()
                .ok_or(Failure::Provider)
        };
        Ok((number(words::<1>(text(4)?)?[0])?, quantity(text(7)?)?))
    }

    async fn swap_plan(
        &self,
        evm: &str,
        input: Input,
        bps: u16,
        native: bool,
        output: Option<&str>,
    ) -> Result<Value> {
        let owner = evm.strip_prefix("0x").ok_or(Failure::Invalid)?;
        // 0x01 and 0x02 are special recipient aliases in SwapRouter02.
        if owner.len() != 40
            || !owner.bytes().all(|c| c.is_ascii_hexdigit())
            || matches!(owner.trim_start_matches('0'), "" | "1" | "2")
            || evm.eq_ignore_ascii_case(ROUTER)
            || matches!(input, Input::Amount(0) | Input::Share(0 | 10_001..))
            || bps > 500
        {
            return Err(Failure::Invalid);
        }
        let legacy = output.is_none();
        let symbol = output.unwrap_or("USDC");
        let token = match symbol {
            "USDC" => USDC,
            "USDT" => USDT,
            "WETH.e" => WETH_E,
            "BTC.b" => BTC_B,
            _ => return Err(Failure::Invalid),
        };
        let block = if legacy {
            if quantity(&self.avax_read(1, "eth_chainId", json!([])).await?)? != 43114 {
                return Err(Failure::Provider);
            }
            self.avax_read(2, "eth_blockNumber", json!([])).await?
        } else {
            // Reserve one HTTP request for the planner by combining the head reads.
            self.avax_head().await?
        };
        u64::try_from(quantity(&block)?).map_err(|_| Failure::Provider)?;
        let ((balance, gas_balance), price) = tokio::try_join!(
            self.swap_funds(evm, &block, native),
            self.avax_read(5, "eth_gasPrice", json!([]))
        )?;
        let raw = input.resolve(balance, native)?;
        let (pool, expected, minimum) = self.swap_quote(token, raw, bps, &block, legacy).await?;
        let price = quantity(&price)?;
        if price == 0 || price > u128::from(u64::MAX) {
            return Err(Failure::Provider);
        }
        let deadline = now()?.checked_add(120).ok_or(Failure::Unavailable)?;
        let data = pool.router_call(evm, raw, minimum, deadline);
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
                    let available = if native {
                        gas_balance - raw
                    } else {
                        gas_balance
                    };
                    let status = if available < price * gas {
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
        let mut plan = json!({
            "kind":"avalanche-swap","chainId":43114,"from":evm,
            "tokenIn":if native {"AVAX"} else {"WAVAX"},"tokenOut":symbol,
            "amountIn":raw.to_string(),"expectedOut":expected.to_string(),"minOut":minimum.to_string(),
            "slippageBps":bps,"deadline":deadline,"to":ROUTER,"value":value,"data":data,
            "balance":balance.to_string(),"blockNumber":block,"gasPrice":format!("0x{price:x}"),
            "gasEstimate":estimate,"preflight":preflight
        });
        if !legacy {
            plan["fee"] = json!(pool.fee);
        }
        Ok(plan)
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
        assert_eq!(format!("0x{}", LEGACY.quote_call(ONE)), QUOTE);
        assert_eq!(LEGACY.router_call(OWNER, ONE, MIN, 2_000_000_000), CALL);
        assert_eq!(
            LEGACY.limits(&quoted(5_960_453), 50, true).unwrap(),
            (5_960_453, MIN)
        );
        assert_eq!(LEGACY.limits(&quoted(100), 0, true).unwrap().1, 100);
        assert_eq!(LEGACY.limits(&quoted(100), 500, true).unwrap().1, 95);
    }

    fn quoted(amount: u128) -> String {
        format!(
            "0x{amount:064x}{:064x}{:064x}{:064x}",
            193_476_119_402_498_689_258_045u128, 0, 84_871
        )
    }

    async fn fixture(native: bool, balance: u128, fault: u8) -> Services {
        let app = Router::new().route("/",post(move |Json(req): Json<Value>| async move {
            if req.is_array() {
                assert!(!native);
                assert_eq!(req, json!([
                    {"jsonrpc":"2.0","id":4,"method":"eth_call","params":[{"to":WAVAX,"data":format!("0x70a08231000000000000000000000000{}",&OWNER[2..])},"0x42"]},
                    {"jsonrpc":"2.0","id":7,"method":"eth_getBalance","params":[OWNER,"0x42"]}
                ]));
                return Json(json!([
                    {"jsonrpc":"2.0","id":4,"result":format!("0x{balance:064x}")},
                    {"jsonrpc":"2.0","id":7,"result":"0xde0b6b3a7640000"}
                ]));
            }
            let id = req["id"].as_u64().unwrap();
            let (method,params,result) = match id {
                1 => ("eth_chainId",json!([]),if fault == 7 {"0x1"}else{"0xa86a"}.to_owned()),
                2 => ("eth_blockNumber",json!([]),"0x42".to_owned()),
                3 => ("eth_call",json!([{"to":QUOTER,"data":QUOTE},"0x42"]),quoted(5_960_453)),
                4 if native => ("eth_getBalance",json!([OWNER,"0x42"]),format!("0x{balance:x}")),
                5 => ("eth_gasPrice",json!([]),"0x1234".to_owned()),
                6 => {
                    let data = req["params"][0]["data"].as_str().unwrap();
                    let deadline = u64::from_str_radix(&data[10..74], 16).unwrap();
                    let value = if native {"0xde0b6b3a7640000"} else {"0x0"};
                    let tx = json!({"from":OWNER,"to":ROUTER,"value":value,
                        "data":LEGACY.router_call(OWNER,ONE,MIN,deadline)});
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
                    "data":LEGACY.router_call(OWNER,ONE,MIN,deadline),"balance":(2*ONE).to_string(),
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
            assert!(LEGACY.limits(&data, 50, true).is_err());
        }
    }

    #[tokio::test]
    async fn required_reads_fail_closed_and_payment_shortfalls_are_explicit() {
        for id in [1, 2, 3, 4, 5, 7] {
            let service = fixture(true, ONE, id).await;
            assert!(matches!(
                bounded(service.avax_swap(OWNER, ONE, 50, true)).await,
                Err(Failure::Provider)
            ));
        }
        let s = fixture(true, 2 * ONE, 0).await;
        // A missing gas estimate can be shown as a preview. An exhausted
        // request budget, however, must abort the turn.
        let exhausted = bounded(async {
            s.avax_read(1, "eth_chainId", json!([])).await?;
            s.avax_swap(OWNER, ONE, 50, true).await
        })
        .await;
        assert!(matches!(exhausted, Err(Failure::Busy)));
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

#[cfg(test)]
mod routes;
