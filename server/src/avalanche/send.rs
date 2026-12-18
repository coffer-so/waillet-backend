//! One unsigned Avalanche C-Chain transfer. The caller never supplies calldata.
use super::{number, parse, quantity, read, words, Failure, Result, Services, BALANCE_OF, USDC};
use num_bigint::BigUint;
use serde_json::{json, Value};
use sha3::{Digest, Keccak256};

pub(crate) const WAVAX: &str = "0xB31f66AA3C1e785363F0875A1B74E27b85FD66c7";

pub(crate) fn address(input: &str) -> Result<()> {
    let digits = input.strip_prefix("0x").ok_or(Failure::Invalid)?;
    // Like the wallet, exclude zero and the reserved low address range.
    if digits.len() != 40
        || !digits.bytes().all(|c| c.is_ascii_hexdigit())
        || digits.trim_start_matches('0').len() <= 4
    {
        return Err(Failure::Invalid);
    }
    // https://eips.ethereum.org/EIPS/eip-55 — preserve and verify mixed case.
    if digits.bytes().any(|c| c.is_ascii_lowercase())
        && digits.bytes().any(|c| c.is_ascii_uppercase())
    {
        let hash = Keccak256::digest(digits.to_ascii_lowercase());
        for (i, c) in digits.bytes().enumerate() {
            let mask = if i % 2 == 0 { 0x80 } else { 0x08 };
            if c.is_ascii_alphabetic() && c.is_ascii_uppercase() != (hash[i / 2] & mask != 0) {
                return Err(Failure::Invalid);
            }
        }
    }
    Ok(())
}

fn asset(token: &str) -> Result<(&'static str, Option<&str>, Option<u8>)> {
    if token.eq_ignore_ascii_case("AVAX") {
        return Ok(("AVAX", None, Some(18)));
    }
    for (symbol, contract, decimals) in [("USDC", USDC, 6), ("WAVAX", WAVAX, 18)] {
        if token.eq_ignore_ascii_case(symbol) {
            return Ok((symbol, Some(contract), Some(decimals)));
        }
        if token.eq_ignore_ascii_case(contract) {
            address(token)?;
            return Ok((symbol, Some(contract), Some(decimals)));
        }
    }
    address(token)?;
    Ok(("ERC20", Some(token), None))
}

// Reject invalid input before sending wallet information to the RPC. For an
// unknown token the final scale is only available after reading decimals().
fn parse_amount(amount: &str, expected: Option<u8>) -> Result<(BigUint, u8)> {
    let (whole, frac) = amount.split_once('.').unwrap_or((amount, ""));
    let precision = u8::try_from(frac.len()).map_err(|_| Failure::Invalid)?;
    let scale = expected.unwrap_or(precision);
    if whole.is_empty()
        || whole.len() > 78
        || (whole.len() > 1 && whole.starts_with('0'))
        || amount.ends_with('.')
        || precision > scale
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(Failure::Invalid);
    }
    let raw = format!("{whole}{frac:0<width$}", width = usize::from(scale))
        .parse::<BigUint>()
        .ok()
        .filter(|n| (1..=256).contains(&n.bits()))
        .ok_or(Failure::Invalid)?;
    Ok((raw, scale))
}

// Match unordered replies by ID. Missing, duplicate or failed calls invalidate the batch.
fn decode_batch(batch: &[Value], mut response: Value) -> Result<Vec<String>> {
    let rows = response
        .as_array_mut()
        .filter(|v| v.len() == batch.len())
        .ok_or(Failure::Provider)?;
    rows.sort_unstable_by_key(|row| row["id"].as_u64());
    rows.iter()
        .zip(batch)
        .map(|(row, req)| {
            if row["jsonrpc"] != "2.0" || row["id"] != req["id"] || row.get("error").is_some() {
                return Err(Failure::Provider);
            }
            row["result"]
                .as_str()
                .map(str::to_owned)
                .ok_or(Failure::Provider)
        })
        .collect()
}

impl Services {
    // At most five fixed read-only calls per batch.
    async fn transfer_reads(
        &self,
        start: u8,
        calls: &[(&'static str, Value)],
        limit: usize,
    ) -> Result<Vec<String>> {
        let batch: Vec<_> = calls
            .iter()
            .enumerate()
            .map(|(i, (method, params))| {
                let id = usize::from(start) + i;
                json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
            })
            .collect();
        let request = self.http.post(&self.avax_url).json(&batch);
        decode_batch(&batch, parse(&read(request, limit).await?)?)
    }

    pub(crate) async fn avalanche_send(
        &self,
        owner: &str,
        recipient: &str,
        amount: &str,
        token: &str,
    ) -> Result<Value> {
        address(owner)?;
        address(recipient)?;
        let (asset, token, expected) = asset(token)?;
        if owner.eq_ignore_ascii_case(recipient)
            || token
                .is_some_and(|t| t.eq_ignore_ascii_case(recipient) || t.eq_ignore_ascii_case(owner))
        {
            return Err(Failure::Invalid);
        }
        let (raw, scale) = parse_amount(amount, expected)?;
        let to = token.unwrap_or(recipient);
        if quantity(&self.avax_read(1, "eth_chainId", json!([])).await?)? != 43114 {
            return Err(Failure::Provider);
        }
        let block = self.avax_read(2, "eth_blockNumber", json!([])).await?;
        let height = u64::try_from(quantity(&block)?).map_err(|_| Failure::Provider)?;

        let mut calls = vec![
            ("eth_getBalance", json!([owner, block])),
            ("eth_gasPrice", json!([])),
            ("eth_getCode", json!([to, block])),
        ];
        if token.is_some() {
            let balance_of = format!("0x{BALANCE_OF}{:0>64}", owner[2..].to_ascii_lowercase());
            calls.push(("eth_call", json!([{"to":to,"data":"0x313ce567"}, block])));
            calls.push(("eth_call", json!([{"to":to,"data":balance_of}, block])));
        }
        let reads = self.transfer_reads(3, &calls, 65_536).await?;
        let native = quantity(&reads[0])?;
        let price = quantity(&reads[1])?;
        if price == 0 || price > u128::from(u64::MAX) {
            return Err(Failure::Provider);
        }
        let code = reads[2].strip_prefix("0x").ok_or(Failure::Provider)?;
        if code.len() % 2 != 0 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Failure::Provider);
        }
        let (decimals, balance) = if token.is_some() {
            if code.is_empty() {
                return Err(Failure::Invalid);
            }
            let decimals =
                u8::try_from(number(words::<1>(&reads[3])?[0])?).map_err(|_| Failure::Provider)?;
            if expected.is_some_and(|n| decimals != n) {
                return Err(Failure::Provider);
            }
            let word = words::<1>(&reads[4])?[0];
            let balance = BigUint::parse_bytes(word.as_bytes(), 16).ok_or(Failure::Provider)?;
            (decimals, balance)
        } else {
            if !code.is_empty() {
                return Err(Failure::Invalid);
            }
            (18, BigUint::from(native))
        };
        let shift = decimals.checked_sub(scale).ok_or(Failure::Invalid)?;
        let raw = raw * BigUint::from(10u8).pow(u32::from(shift));
        // A valid 32-byte balance also bounds the final scaled amount to uint256.
        if raw > balance {
            return Err(Failure::Invalid);
        }
        let (data, value) = if token.is_some() {
            // ERC-20 transfer(address,uint256), with no allowance or approval.
            let recipient = recipient[2..].to_ascii_lowercase();
            (
                format!("0xa9059cbb{recipient:0>64}{raw:064x}"),
                "0x0".into(),
            )
        } else {
            ("0x".to_owned(), format!("0x{raw:x}"))
        };
        let tx = json!({"from":owner,"to":to,"data":data,"value":value});
        let simulation = self
            .transfer_reads(
                8,
                &[
                    ("eth_estimateGas", json!([tx, block])),
                    ("eth_call", json!([tx, block])),
                ],
                2_048,
            )
            .await?;
        let gas = quantity(&simulation[0])?;
        if !(21_000..=1_500_000).contains(&gas) {
            return Err(Failure::Provider);
        }
        // https://eips.ethereum.org/EIPS/eip-20 — success requires ABI true.
        if token.is_some() {
            if number(words::<1>(&simulation[1])?[0])? != 1 {
                return Err(Failure::Provider);
            }
        } else if simulation[1] != "0x" {
            return Err(Failure::Provider);
        }
        let fee = gas * price; // Both factors bounded above.
        if quantity(&value)? > native.checked_sub(fee).ok_or(Failure::Invalid)? {
            return Err(Failure::Invalid);
        }
        Ok(json!({
            "kind":"avalanche-send","chainId":43114,"from":owner,"to":to,"data":data,"value":value,
            "asset":asset,"token":token,"recipient":recipient,"amount":raw.to_string(),"decimals":decimals,
            "block":height,"balance":balance.to_string(),"nativeBalance":native.to_string(),
            "gasPrice":reads[1],"gasEstimate":simulation[0],"feeWei":fee.to_string(),
            "preflight":{"status":"simulated","funded":true,"simulated":true}
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Profile, upstream::bounded};
    use axum::{routing::post, Json, Router};
    use std::sync::{Arc, Mutex};

    const OWNER: &str = "0x1111111111111111111111111111111111111111";
    const TO: &str = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";
    const CONTRACT: &str = "0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359";
    const MAX: &str =
        "115792089237316195423570985008687907853269984665640564039457584007913129639935";
    // Independently encoded with ethers.Interface.transfer(address,uint256).
    const TRANSFER: &str = concat!(
        "0xa9059cbb",
        "0000000000000000000000005aaeb6053f3e94c9b9a09f33669435e7ef1beaed",
        "00000000000000000000000000000000000000000000000000000000075bcd15"
    );

    fn word(n: u128) -> String {
        format!("0x{n:064x}")
    }

    fn replies(native: bool) -> [String; 9] {
        [
            "0xa86a".into(),
            "0x2a".into(),
            "0xde0b6b3a7640000".into(),
            "0x2".into(),
            if native { "0x" } else { "0x6000" }.into(),
            word(6),
            word(123_456_789),
            "0x5208".into(),
            if native { "0x".into() } else { word(1) },
        ]
    }

    async fn fixture(replies: [String; 9]) -> (Services, Arc<Mutex<Vec<Value>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let records = calls.clone();
        let body = replies
            .iter()
            .enumerate()
            .map(|(i, result)| json!({"jsonrpc":"2.0","id":i+1,"result":result}))
            .collect::<Vec<_>>();
        let router = Router::new().route(
            "/",
            post(move |Json(req): Json<Value>| {
                let reply = |item: &Value| body[item["id"].as_u64().unwrap() as usize - 1].clone();
                let response = match req.as_array() {
                    Some(batch) => Value::Array(batch.iter().rev().map(reply).collect()),
                    None => reply(&req),
                };
                records.lock().unwrap().push(req);
                async move { Json(response) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile = Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap();
        let mut service = Services::production(profile);
        service.avax_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (service, calls)
    }

    #[test]
    fn ambiguous_and_failed_batches_are_rejected() {
        let batch = [json!({"id":8}), json!({"id":9})];
        let first = json!({"jsonrpc":"2.0","id":8,"result":"0x5208"});
        let second = json!({"jsonrpc":"2.0","id":9,"result":"0x"});
        for bad in [
            json!(null),
            json!([first]),
            json!([first, second, second]),
            json!([first, first]),
            json!([first,{"jsonrpc":"2.0","id":9,"result":true}]),
            json!([first,{"jsonrpc":"2.0","id":9,"result":"0x","error":{}}]),
            json!([first,{"jsonrpc":"1.0","id":9,"result":"0x"}]),
            json!([first,{"jsonrpc":"2.0","id":"9","result":"0x"}]),
        ] {
            assert!(matches!(decode_batch(&batch, bad), Err(Failure::Provider)));
        }
    }

    #[tokio::test]
    async fn exact_pinned_transfers_decode_offline_without_approvals() {
        for (input, symbol, contract, decimals, amount) in [
            ("avAx", "AVAX", None, 18, "0.000000000123456789"),
            ("UsDc", "USDC", Some(USDC), 6, "123.456789"),
            ("WAVAX", "WAVAX", Some(WAVAX), 18, "0.000000000123456789"),
            (CONTRACT, "ERC20", Some(CONTRACT), 9, "0.123456789"),
        ] {
            let native = contract.is_none();
            let mut rows = replies(native);
            rows[5] = word(decimals);
            let (s, calls) = fixture(rows).await;
            let plan = bounded(s.avalanche_send(OWNER, TO, amount, input))
                .await
                .unwrap();
            let target = contract.unwrap_or(TO);
            let value = if native { "0x75bcd15" } else { "0x0" };
            let data = if native { "0x" } else { TRANSFER };
            let tx = json!({"from":OWNER,"to":target,"value":value,"data":data});
            let native_balance = "1000000000000000000";
            assert_eq!(
                plan,
                json!({
                    "kind":"avalanche-send","chainId":43114,"from":OWNER,"to":target,"value":value,"data":data,
                    "recipient":TO,"asset":symbol,"token":contract,"decimals":decimals,"amount":"123456789",
                    "block":42,"balance":if native {native_balance} else {"123456789"},"nativeBalance":native_balance,
                    "gasPrice":"0x2","gasEstimate":"0x5208","feeWei":"42000",
                    "preflight":{"status":"simulated","funded":true,"simulated":true}
                })
            );
            if !native {
                let data = plan["data"].as_str().unwrap();
                assert_eq!(&data[34..74], TO[2..].to_ascii_lowercase());
                assert_eq!(u128::from_str_radix(&data[74..], 16).unwrap(), 123_456_789);
            }
            let rpc = |id: u8, method: &str, params: Value| json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
            let mut metadata = vec![
                rpc(3, "eth_getBalance", json!([OWNER, "0x2a"])),
                rpc(4, "eth_gasPrice", json!([])),
                rpc(5, "eth_getCode", json!([target, "0x2a"])),
            ];
            if let Some(token) = contract {
                let balance_of =
                    "0x70a082310000000000000000000000001111111111111111111111111111111111111111";
                metadata.push(rpc(
                    6,
                    "eth_call",
                    json!([{"to":token,"data":"0x313ce567"},"0x2a"]),
                ));
                metadata.push(rpc(
                    7,
                    "eth_call",
                    json!([{"to":token,"data":balance_of},"0x2a"]),
                ));
            }
            assert_eq!(
                *calls.lock().unwrap(),
                vec![
                    rpc(1, "eth_chainId", json!([])),
                    rpc(2, "eth_blockNumber", json!([])),
                    Value::Array(metadata),
                    json!([
                        rpc(8, "eth_estimateGas", json!([tx, "0x2a"])),
                        rpc(9, "eth_call", json!([tx, "0x2a"]))
                    ]),
                ]
            );
        }
    }

    #[tokio::test]
    async fn full_width_balances_exact_scaling_and_opaque_tokens() {
        let mut rows = replies(false);
        rows[5] = word(0);
        rows[6] = format!("0x{}", "f".repeat(64));
        let (s, _) = fixture(rows.clone()).await;
        let plan = s.avalanche_send(OWNER, TO, MAX, CONTRACT).await.unwrap();
        assert_eq!(plan["amount"], MAX);
        assert_eq!(plan["balance"], MAX);
        assert_eq!(&plan["data"].as_str().unwrap()[74..], "f".repeat(64));
        assert!(s.avalanche_send(OWNER, TO, "1.1", CONTRACT).await.is_err());
        rows[5] = word(255);
        let (s, _) = fixture(rows).await;
        let tiny = format!("0.{}1", "0".repeat(254));
        let plan = s.avalanche_send(OWNER, TO, &tiny, CONTRACT).await.unwrap();
        assert_eq!(plan["amount"], "1");
        assert!(s.avalanche_send(OWNER, TO, "1", CONTRACT).await.is_err());
        let (s, _) = fixture(replies(false)).await;
        let plan = s.avalanche_send(OWNER, TO, "1.2", CONTRACT).await.unwrap();
        assert_eq!(plan["amount"], "1200000");
        for (alias, token) in [(USDC, "USDC"), (WAVAX, "WAVAX")] {
            assert_eq!(asset(&alias.to_lowercase()).unwrap().0, token);
        }
    }

    #[tokio::test]
    async fn invalid_addresses_and_amounts_stop_before_rpc() {
        let (s, calls) = fixture(replies(false)).await;
        for amt in [
            "",
            "0",
            "0.00",
            "1.",
            ".2",
            "01",
            "1e2",
            "1.2.3",
            "-1",
            "+1",
            "1_2",
            "0.0000001",
            MAX,
        ] {
            assert!(s.avalanche_send(OWNER, TO, amt, "USDC").await.is_err());
        }
        for bad in [
            "0x",
            "0x000000000000000000000000000000000000ffff",
            "0x0000000000000000000000000000000000000000",
            "0x11111111111111111111111111111111111111é",
            "0x5aAeb6053F3E94c9b9A09f33669435E7Ef1BeAed",
            "0xb97EF9Ef8734C71904D8002F8b6Bc66Dd9c48a6E",
            "USDC.e",
        ] {
            assert!(s.avalanche_send(bad, TO, "1", "AVAX").await.is_err());
            assert!(s.avalanche_send(OWNER, bad, "1", "AVAX").await.is_err());
            assert!(s.avalanche_send(OWNER, TO, "1", bad).await.is_err());
        }
        for (sender, recipient, token) in [
            (TO, TO, "AVAX"),
            (OWNER, USDC, "USDC"),
            (CONTRACT, TO, CONTRACT),
        ] {
            assert!(s
                .avalanche_send(sender, recipient, "1", token)
                .await
                .is_err());
        }
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn bad_metadata_simulation_or_funding_yield_no_plan() {
        for (id, value) in [
            (1, "0xa869".into()),
            (2, "0x01".into()),
            (2, "0x10000000000000000".into()),
            (3, "0xa40f".into()),
            (3, "0x00".into()),
            (4, "0x0".into()),
            (4, "0x10000000000000000".into()),
            (5, "0x".into()),
            (5, "0x0".into()),
            (5, "0xzz".into()),
            (5, "bad".into()),
            (5, "0".repeat(65_536)),
            (6, word(256)),
            (6, word(18)),
            (6, "0x".into()),
            (7, word(999_999)),
            (7, "0x1".into()),
            (8, "0x5207".into()),
            (8, "0x16e361".into()),
            (8, "0x01".into()),
            (9, word(0)),
            (9, word(2)),
            (9, "0x".into()),
            (9, "0".repeat(2048)),
        ] {
            let mut rows = replies(false);
            rows[id - 1] = value;
            let (s, calls) = fixture(rows).await;
            assert!(
                s.avalanche_send(OWNER, TO, "1", "USDC").await.is_err(),
                "id {id}"
            );
            if id == 1 {
                assert_eq!(calls.lock().unwrap().len(), 1);
            }
        }
        for (id, value) in [(3, "0xa410"), (3, "0x1"), (5, "0x01"), (9, "0xff")] {
            let mut rows = replies(true);
            rows[id - 1] = value.into();
            let (s, _) = fixture(rows).await;
            assert!(s
                .avalanche_send(OWNER, TO, "0.000000000000000002", "AVAX")
                .await
                .is_err());
        }
    }
}
