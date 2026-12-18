//! Unsigned Aave V3 C-Chain calls. Never accept a destination or calldata from the caller.
use super::{decimal, lending, number, quantity, words, AAVE, ACCOUNT_DATA, BALANCE_OF, USDC};
use crate::{Failure, Result, Services};
use serde_json::{json, Value};

// https://github.com/bgd-labs/aave-address-book/blob/main/src/AaveV3Avalanche.sol
const ORACLE: &str = "0xEBd36016B3eD09D4693Ed4251c67Bd858c3c7C9C";
const WAVAX: &str = "0xB31f66AA3C1e785363F0875A1B74E27b85FD66c7";
const A_USDC: &str = "0x625E7708f30cA75bfd92586e17077590C60eb4cD";
const V_USDC: &str = "0xFCCf3cAbbe80101232d343252614b6A3eE81C989";
const A_WAVAX: &str = "0x6d80113e533a2C0fe82EaBD35f1875DcEA89Ea97";
const V_WAVAX: &str = "0x4a1c3aD6Ed28a636ee1751C69071f6be75DEb8B8";

fn address_word(address: &str) -> Result<String> {
    let digits = address.strip_prefix("0x").ok_or(Failure::Invalid)?;
    if digits.len() != 40
        || !digits.bytes().all(|b| b.is_ascii_hexdigit())
        || digits.bytes().all(|b| b == b'0')
    {
        return Err(Failure::Invalid);
    }
    Ok(format!("{:0>64}", digits.to_ascii_lowercase()))
}

fn scalar(data: &str) -> Result<u128> {
    let [word] = words(data)?;
    number(word)
}

fn check_reserve(data: &str, decimals: u32, op: &str) -> Result<()> {
    // ReserveConfiguration.sol packs decimals and these flags into the low 64 bits.
    let [word] = words(data)?;
    let config = number(&word[48..])?;
    if (config >> 48) & 255 != u128::from(decimals)
        || config & (1 << 56) == 0
        || config & (1 << 60) != 0
        || (matches!(op, "supply" | "borrow") && config & (1 << 57) != 0)
        || (op == "borrow" && config & (1 << 58) == 0)
    {
        return Err(Failure::Provider);
    }
    Ok(())
}

// Mirror the extension's conservative 1.2 health floor. Charge the full USD
// withdrawal against weighted backing, even if some of it is not collateral.
fn risk_floor(
    account: &str,
    raw: u128,
    price: u128,
    decimals: u32,
    borrow: bool,
) -> Result<Option<String>> {
    let [collateral, debt, room, threshold, _, _] = words(account)?;
    if price == 0 {
        return Err(Failure::Provider);
    }
    let usd = raw
        .checked_mul(price)
        .ok_or(Failure::Invalid)?
        .div_ceil(10u128.pow(decimals));
    let mut backing = number(collateral)?
        .checked_mul(number(threshold)?)
        .ok_or(Failure::Provider)?
        / 10_000;
    let mut debt = number(debt)?;
    if borrow {
        if usd > number(room)? {
            return Err(Failure::Invalid);
        }
        debt = debt.checked_add(usd).ok_or(Failure::Invalid)?;
    } else if debt == 0 {
        return Ok(None);
    } else {
        backing = backing.checked_sub(usd).ok_or(Failure::Invalid)?;
    }
    let floor = backing
        .checked_mul(10u128.pow(18))
        .ok_or(Failure::Provider)?
        / debt;
    if floor < 1_200_000_000_000_000_000 {
        return Err(Failure::Invalid);
    }
    Ok(Some(decimal(floor, 18)))
}

impl Services {
    pub(crate) async fn aave_plan(
        &self,
        evm: &str,
        op: &str,
        asset: &str,
        raw: u128,
    ) -> Result<Value> {
        self.lending_plan(evm, op, asset, Some(raw), false).await
    }

    // None is an explicit "withdraw all", never an absent or invalid numeral.
    // New clients batch discovery to leave a request for language planning.
    pub(super) async fn lending_plan(
        &self,
        evm: &str,
        op: &str,
        asset: &str,
        requested: Option<u128>,
        batch_head: bool,
    ) -> Result<Value> {
        let (token, supplied, variable, decimals) = match asset {
            "USDC" => (USDC, A_USDC, V_USDC, 6),
            "WAVAX" => (WAVAX, A_WAVAX, V_WAVAX, 18),
            _ => return Err(Failure::Invalid),
        };
        if requested == Some(0) || (requested.is_none() && op != "withdraw") {
            return Err(Failure::Invalid);
        }
        let owner = address_word(evm)?;
        let underlying = address_word(token)?;
        let pool = address_word(AAVE)?;
        let amount = requested.map_or_else(|| "f".repeat(64), |raw| format!("{raw:064x}"));
        // IPool.sol uses referral code zero, variable rate mode 2, and the same
        // wallet as sender, beneficiary, debt holder and withdrawal recipient.
        let data = match op {
            "supply" => format!("0x617ba037{underlying}{amount}{owner}{:064x}", 0),
            "repay" => format!("0x573ade81{underlying}{amount}{:064x}{owner}", 2),
            "withdraw" => format!("0x69328dec{underlying}{amount}{owner}"),
            "borrow" => format!("0xa415bcad{underlying}{amount}{:064x}{:064x}{owner}", 2, 0),
            _ => return Err(Failure::Invalid),
        };

        let block = if batch_head {
            self.avax_head().await?
        } else {
            if quantity(&self.avax_read(1, "eth_chainId", json!([])).await?)? != 43114 {
                return Err(Failure::Provider);
            }
            self.avax_read(2, "eth_blockNumber", json!([])).await?
        };
        let height = u64::try_from(quantity(&block)?).map_err(|_| Failure::Provider)?;
        let call = |id, to: &'static str, data: String| {
            self.avax_read(id, "eth_call", json!([{"to":to,"data":data},block]))
        };
        let (balance_token, holder, kind) = match op {
            "withdraw" => (supplied, owner.clone(), "supplied"),
            "borrow" => (token, address_word(supplied)?, "reserveLiquidity"),
            _ => (token, owner.clone(), "wallet"),
        };
        let spends = matches!(op, "supply" | "repay");
        let (config, balance, check, account) = tokio::try_join!(
            call(3, AAVE, format!("0xc44b11f7{underlying}")),
            call(4, balance_token, format!("0x{BALANCE_OF}{holder}")),
            if spends {
                call(5, token, format!("0xdd62ed3e{owner}{pool}"))
            } else {
                call(5, ORACLE, format!("0xb3596f07{underlying}"))
            },
            if op == "repay" {
                call(6, variable, format!("0x{BALANCE_OF}{owner}"))
            } else {
                call(6, AAVE, format!("0x{ACCOUNT_DATA}{owner}"))
            }
        )?;
        check_reserve(&config, decimals, op)?;
        let balance = scalar(&balance)?;
        let raw = requested.unwrap_or(balance);
        if raw == 0 || (balance < raw && op != "supply") {
            return Err(Failure::Invalid);
        }
        let mut plan = json!({
            "kind":"avalanche-aave","chainId":43114,"from":evm,"operation":op,
            "asset":asset,"token":token,"decimals":decimals,"amount":raw.to_string(),
            "to":AAVE,"value":"0x0","data":data,"block":height,
            "balance":balance.to_string(),"balanceKind":kind,"approval":null,"approvalReset":null
        });
        if requested.is_none() {
            plan["withdrawAll"] = json!(true);
        }
        if op == "repay" {
            let debt = scalar(&account)?;
            if raw > debt {
                return Err(Failure::Invalid);
            }
            plan["variableDebt"] = json!(debt.to_string());
            plan["risk"] = json!("Variable debt can accrue interest before confirmation.");
        } else {
            plan["risk"] = json!(lending(&account)?);
        }
        if spends {
            // Compare full-width words to support existing uint256 allowances.
            // A nonzero insufficient allowance must be reset in a separate transaction.
            let [allowance] = words(&check)?;
            let allowance = allowance.to_ascii_lowercase();
            plan["allowanceHex"] = json!(format!("0x{allowance}"));
            if balance < raw {
                // Keep an unfunded supply as a preview. Do not request an allowance yet.
                plan["preflight"] = json!("insufficient-balance");
            } else if allowance < amount {
                let approve = |value: u128| {
                    json!({
                        "chainId":43114,"from":evm,"to":token,"value":"0x0",
                        "spender":AAVE,"amount":value.to_string(),"data":format!("0x095ea7b3{pool}{value:064x}")
                    })
                };
                if number(&allowance)? > 0 {
                    plan["preflight"] = json!("allowance-reset-required");
                    plan["approvalReset"] = approve(0);
                } else {
                    plan["preflight"] = json!("approval-required");
                }
                plan["approval"] = approve(raw);
            } else {
                plan["preflight"] = json!("balance-and-allowance-checked");
            }
        } else {
            let price = scalar(&check)?;
            plan["preflight"] = json!("balance-and-risk-checked");
            plan["priceUsd8"] = json!(price.to_string());
            plan["estimatedHealthFloor"] =
                json!(risk_floor(&account, raw, price, decimals, op == "borrow")?);
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Profile, upstream::bounded};
    use axum::{routing::post, Json, Router};
    use std::sync::{Arc, Mutex};

    const OWNER: &str = "0x1111111111111111111111111111111111111111";
    const ACTIVE: u128 = (5 << 56) | (6 << 48);
    const UNIT: u128 = 1_000_000;
    const PRICE: u128 = 100_000_000;

    fn word(n: u128) -> String {
        format!("0x{n:064x}")
    }

    fn account(debt: u128) -> String {
        format!(
            "0x{:064x}{debt:064x}{:064x}{:064x}{:064x}{:064x}",
            10 * PRICE,
            4 * PRICE,
            8000,
            7500,
            2_000_000_000_000_000_000u128
        )
    }

    async fn fixture(replies: [String; 6]) -> (Services, Arc<Mutex<Vec<Value>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let records = calls.clone();
        let router = Router::new().route(
            "/",
            post(move |Json(req): Json<Value>| {
                let reply = |item: &Value| {
                    let id = item["id"].as_u64().unwrap();
                    json!({"jsonrpc":"2.0","id":id,"result":replies[id as usize - 1]})
                };
                let body = if let Some(batch) = req.as_array() {
                    Value::Array(batch.iter().rev().map(reply).collect())
                } else {
                    reply(&req)
                };
                records.lock().unwrap().push(req);
                async move { Json(body) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut service = Services::production(
            Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        );
        service.avax_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (service, calls)
    }

    fn replies(op: &str) -> [String; 6] {
        [
            "0xa86a".into(),
            "0x2a".into(),
            word(ACTIVE),
            word(2 * UNIT),
            word(if matches!(op, "supply" | "repay") {
                0
            } else {
                PRICE
            }),
            if op == "repay" {
                word(UNIT)
            } else {
                account(4 * PRICE)
            },
        ]
    }

    // Independent ethers.Interface.encodeFunctionData vectors using the IPool and ERC-20 signatures.
    const SUPPLY: &str = concat!(
        "0x617ba037",
        "000000000000000000000000b97ef9ef8734c71904d8002f8b6bc66dd9c48a6e",
        "00000000000000000000000000000000000000000000000000000000000f4240",
        "0000000000000000000000001111111111111111111111111111111111111111",
        "0000000000000000000000000000000000000000000000000000000000000000",
    );
    const WITHDRAW: &str = concat!(
        "0x69328dec",
        "000000000000000000000000b97ef9ef8734c71904d8002f8b6bc66dd9c48a6e",
        "00000000000000000000000000000000000000000000000000000000000f4240",
        "0000000000000000000000001111111111111111111111111111111111111111",
    );
    const BORROW: &str = concat!(
        "0xa415bcad",
        "000000000000000000000000b97ef9ef8734c71904d8002f8b6bc66dd9c48a6e",
        "00000000000000000000000000000000000000000000000000000000000f4240",
        "0000000000000000000000000000000000000000000000000000000000000002",
        "0000000000000000000000000000000000000000000000000000000000000000",
        "0000000000000000000000001111111111111111111111111111111111111111",
    );
    const REPAY: &str = concat!(
        "0x573ade81",
        "000000000000000000000000b97ef9ef8734c71904d8002f8b6bc66dd9c48a6e",
        "00000000000000000000000000000000000000000000000000000000000f4240",
        "0000000000000000000000000000000000000000000000000000000000000002",
        "0000000000000000000000001111111111111111111111111111111111111111",
    );
    const APPROVE: &str = concat!(
        "0x095ea7b3",
        "000000000000000000000000794a61358d6845594f94dc1db02a252b5b4814ad",
        "00000000000000000000000000000000000000000000000000000000000f4240",
    );

    #[tokio::test]
    async fn exact_calls_and_block_pinned_budget() {
        for (op, expected) in [
            ("supply", SUPPLY),
            ("repay", REPAY),
            ("borrow", BORROW),
            ("withdraw", WITHDRAW),
        ] {
            let (s, calls) = fixture(replies(op)).await;
            let plan = bounded(s.aave_plan(OWNER, op, "USDC", UNIT)).await.unwrap();
            assert_eq!(plan["to"], AAVE);
            assert_eq!(plan["from"], OWNER);
            assert_eq!(plan["value"], "0x0");
            assert_eq!(plan["data"], expected);
            assert_eq!(plan["chainId"], 43114);
            assert_eq!(plan["amount"], UNIT.to_string());
            assert_eq!(plan["block"], 42);
            assert_eq!(plan["balance"], "2000000");
            assert!(plan["risk"].is_string());
            assert!(plan["approvalReset"].is_null());
            let owner = address_word(OWNER).unwrap();
            let token = address_word(USDC).unwrap();
            let mut observed = calls.lock().unwrap().clone();
            observed.sort_by_key(|req| req["id"].as_u64().unwrap());
            assert_eq!(observed.len(), 6);
            assert_eq!(observed[0]["method"], "eth_chainId");
            assert_eq!(observed[1]["method"], "eth_blockNumber");
            let check = |id: usize, to: &str, data: String| {
                assert_eq!(
                    observed[id - 1],
                    json!({"jsonrpc":"2.0","method":"eth_call","id":id,
                    "params":[{"to":to,"data":data},"0x2a"]})
                );
            };
            check(3, AAVE, format!("0xc44b11f7{token}"));
            let holder = if op == "borrow" {
                address_word(A_USDC).unwrap()
            } else {
                owner.clone()
            };
            check(
                4,
                if op == "withdraw" { A_USDC } else { USDC },
                format!("0x70a08231{holder}"),
            );
            if matches!(op, "supply" | "repay") {
                assert_eq!(plan["approval"]["data"], APPROVE);
                assert_eq!(plan["approval"]["spender"], AAVE);
                assert_eq!(plan["approval"]["to"], USDC);
                assert_eq!(plan["approval"]["amount"], "1000000");
                check(
                    5,
                    USDC,
                    format!("0xdd62ed3e{owner}{}", address_word(AAVE).unwrap()),
                );
            } else {
                assert!(plan["approval"].is_null());
                assert_eq!(
                    plan["estimatedHealthFloor"],
                    if op == "borrow" { "1.6" } else { "1.75" }
                );
                check(5, ORACLE, format!("0xb3596f07{token}"));
            }
            if op == "repay" {
                assert_eq!(plan["variableDebt"], "1000000");
                check(6, V_USDC, format!("0x70a08231{owner}"));
            } else {
                check(6, AAVE, format!("0xbf92857c{owner}"));
            }
        }
    }

    #[tokio::test]
    async fn withdraw_all_uses_atoken_balance_even_with_zero_collateral() {
        // The dashboard rounds 14999 units to 0.015 USDC. Use the actual
        // owner balance for review, and Aave's max sentinel only on the wire.
        for (symbol, underlying, receipt, decimals) in
            [("USDC", USDC, A_USDC, 6), ("WAVAX", WAVAX, A_WAVAX, 18)]
        {
            let mut data = replies("withdraw");
            data[2] = word((5 << 56) | (decimals << 48));
            data[3] = word(14_999);
            data[5] = format!("0x{}{}", "0".repeat(320), "f".repeat(64));
            let (s, calls) = fixture(data).await;
            let plan = bounded(s.lending_plan(OWNER, "withdraw", symbol, None, true))
                .await
                .unwrap();
            assert_eq!(plan["operation"], "withdraw");
            assert_eq!(plan["withdrawAll"], true);
            assert_eq!(plan["amount"], "14999");
            assert_eq!(plan["balance"], "14999");
            assert_eq!(plan["balanceKind"], "supplied");
            assert_eq!(plan["token"], underlying);
            assert_eq!(plan["to"], AAVE);
            assert_eq!(plan["value"], "0x0");
            assert!(plan["approval"].is_null() && plan["approvalReset"].is_null());
            assert!(plan["estimatedHealthFloor"].is_null());
            assert_eq!(
                plan["data"],
                format!(
                    "0x69328dec{:0>64}{}{:0>64}",
                    underlying[2..].to_ascii_lowercase(),
                    "f".repeat(64),
                    &OWNER[2..]
                )
            );
            let requests = calls.lock().unwrap();
            assert_eq!(requests.len(), 5);
            assert_eq!(requests[0][0]["method"], "eth_chainId");
            assert_eq!(requests[0][1]["method"], "eth_blockNumber");
            assert!(requests[1..].iter().all(|r| r["params"][1] == "0x2a"));
            let balance = requests.iter().find(|r| r["id"] == 4).unwrap();
            assert_eq!(balance["params"][0]["to"], receipt);
            assert_eq!(
                balance["params"][0]["data"],
                format!("0x70a08231{:0>64}", &OWNER[2..])
            );
        }
    }

    #[tokio::test]
    async fn withdraw_all_cannot_bypass_balance_or_debt_checks() {
        let (s, calls) = fixture(replies("withdraw")).await;
        for op in ["supply", "borrow", "repay"] {
            assert!(matches!(
                s.lending_plan(OWNER, op, "USDC", None, true).await,
                Err(Failure::Invalid)
            ));
        }
        assert!(calls.lock().unwrap().is_empty());
        for (supplied, requested, debt) in [
            (0, None, 0),
            (14_999, Some(15_000), 0),
            (2 * UNIT, None, 6 * PRICE), // floor 1.0, below 1.2
        ] {
            let mut data = replies("withdraw");
            data[3] = word(supplied);
            data[5] = account(debt);
            let (s, _) = fixture(data).await;
            assert!(matches!(
                s.lending_plan(OWNER, "withdraw", "USDC", requested, true)
                    .await,
                Err(Failure::Invalid)
            ));
        }
        let max = s
            .lending_plan(OWNER, "withdraw", "USDC", None, true)
            .await
            .unwrap();
        assert_eq!(max["estimatedHealthFloor"], "1.5");
        let exact = s
            .lending_plan(OWNER, "withdraw", "USDC", Some(2 * UNIT), true)
            .await
            .unwrap();
        assert!(exact.get("withdrawAll").is_none());
        assert_eq!(exact["amount"], max["amount"]);
        assert_ne!(exact["data"], max["data"]);
    }

    #[tokio::test]
    async fn wavax_and_existing_allowances() {
        let raw = 10u128.pow(18);
        for allowed in [word(1), word(raw), format!("0x{}", "f".repeat(64))] {
            let mut data = replies("repay");
            data[2] = word((5 << 56) | (18 << 48));
            data[3] = word(raw);
            data[4] = allowed.clone();
            data[5] = word(raw);
            let (s, calls) = fixture(data).await;
            let plan = s.aave_plan(OWNER, "repay", "WAVAX", raw).await.unwrap();
            assert_eq!(plan["token"], WAVAX);
            assert_eq!(plan["amount"], raw.to_string());
            assert!(calls
                .lock()
                .unwrap()
                .iter()
                .any(|req| req["params"][0]["to"] == V_WAVAX));
            if allowed == word(1) {
                assert_eq!(plan["approvalReset"]["to"], WAVAX);
                assert_eq!(
                    plan["approvalReset"]["data"],
                    format!("0x095ea7b3{}{:064x}", address_word(AAVE).unwrap(), 0)
                );
                assert_eq!(plan["approval"]["amount"], raw.to_string());
            } else {
                assert!(plan["approval"].is_null() && plan["approvalReset"].is_null());
            }
        }
    }

    #[tokio::test]
    async fn supply_preflight_never_requests_an_approval_for_unfunded_previews() {
        for (balance, allowance, expected) in [
            (0, 0, "insufficient-balance"),
            (UNIT - 1, 1, "insufficient-balance"),
            (UNIT, 0, "approval-required"),
            (UNIT, 1, "allowance-reset-required"),
            (UNIT, UNIT, "balance-and-allowance-checked"),
        ] {
            let mut data = replies("supply");
            data[3] = word(balance);
            data[4] = word(allowance);
            let (s, _) = fixture(data).await;
            let plan = s.aave_plan(OWNER, "supply", "USDC", UNIT).await.unwrap();
            assert_eq!(plan["data"], SUPPLY);
            assert_eq!(plan["preflight"], expected);
            assert_eq!(
                plan["approval"].is_null(),
                balance < UNIT || allowance >= UNIT
            );
            assert_eq!(
                plan["approvalReset"].is_object(),
                expected == "allowance-reset-required"
            );
        }
    }

    #[tokio::test]
    async fn invalid_input_and_unsafe_or_unverifiable_state_never_produce_a_plan() {
        let (s, calls) = fixture(replies("supply")).await;
        for (owner, op, token, amount) in [
            (
                "0x0000000000000000000000000000000000000000",
                "supply",
                "USDC",
                1,
            ),
            ("0xINVALID", "borrow", "USDC", 1),
            (OWNER, "withdraw", "USDC.e", 1),
            (OWNER, "supply", "AVAX", 1),
            (OWNER, "approve", "USDC", 1),
            (OWNER, "borrow", "WAVAX", 0),
        ] {
            assert!(matches!(
                s.aave_plan(owner, op, token, amount).await,
                Err(Failure::Invalid)
            ));
        }
        assert!(calls.lock().unwrap().is_empty());
        for (op, index, reply) in [
            ("supply", 0, "0xa869".into()),
            ("repay", 1, "0x01".into()),
            ("supply", 2, word(ACTIVE | (1 << 57))),
            ("withdraw", 2, word(ACTIVE | (1 << 60))),
            ("borrow", 2, word(ACTIVE ^ (1 << 58))),
            ("repay", 2, word(ACTIVE ^ (1 << 56))),
            ("withdraw", 2, word(0)),
            ("withdraw", 3, word(UNIT - 1)),
            ("repay", 3, word(UNIT - 1)),
            ("borrow", 3, word(0)),
            ("repay", 4, "0x01".into()),
            ("repay", 5, word(UNIT - 1)),
            ("borrow", 4, word(0)),
            ("borrow", 4, word(5 * PRICE)),
            ("borrow", 5, account(6 * PRICE)),
            ("withdraw", 5, account(6 * PRICE)),
            ("supply", 5, "0x".into()),
        ] {
            let mut data = replies(op);
            data[index] = reply;
            let (s, _) = fixture(data).await;
            assert!(
                s.aave_plan(OWNER, op, "USDC", UNIT).await.is_err(),
                "{op} {index}"
            );
        }
        assert_eq!(
            risk_floor(&account(0), UNIT, PRICE, 6, false).unwrap(),
            None
        );
        assert!(risk_floor(&account(UNIT), u128::MAX, PRICE, 6, true).is_err());
    }
}
