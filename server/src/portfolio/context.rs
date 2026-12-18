//! Wallet-scoped evidence for explanations. Keep upstream prose out of model requests.
use super::{defi::Scan, PRIMARY};
use crate::{
    agent::{overview, USDC},
    chain::{combine, Asset, MAINNET, SPL, TOKEN_2022},
    upstream::{pair_result as response, parse, read},
    Failure, Result, Services,
};
use serde_json::{json, Value};
use solana_pubkey::Pubkey;

fn positions(owner: &str, data: &Value) -> Result<Value> {
    if data["wallet"] != owner
        || data
            .get("network")
            .is_some_and(|network| network != "mainnet")
    {
        return Err(Failure::Provider);
    }
    let rows = data["positions"]
        .as_array()
        .filter(|rows| rows.iter().all(Value::is_object))
        .ok_or(Failure::Provider)?;
    let total = data["totalValueUsd"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .ok_or(Failure::Provider)?;
    Ok(json!({"count":rows.len(),"usd":total}))
}

fn obligations(owner: &str, data: &Value) -> Result<Value> {
    let rows = data.as_array().ok_or(Failure::Provider)?;
    let mut deposits = Some(0u128);
    let mut debt = Some(0u128);
    for row in rows {
        let state = row.get("state").unwrap_or(row);
        if state["owner"] != owner || state["lendingMarket"] != PRIMARY {
            return Err(Failure::Provider);
        }
        // Never treat a missing value on a reported position as zero.
        if state["lastUpdate"]
            .get("stale")
            .is_some_and(|v| v != false && v != 0 && v != "0")
        {
            deposits = None;
            debt = None;
        }
        let sum = |prior: Option<u128>, field: &str| -> Result<Option<u128>> {
            let Some(value) = state.get(field) else {
                return Ok(None);
            };
            let raw = value
                .as_str()
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u128>().ok())
                .ok_or(Failure::Provider)?;
            prior
                .map(|n| n.checked_add(raw).ok_or(Failure::Provider))
                .transpose()
        };
        deposits = sum(deposits, "depositedValueSf")?;
        debt = sum(debt, "borrowedAssetsMarketValueSf")?;
    }
    let usd = |n: u128| n as f64 / (1u128 << 60) as f64;
    Ok(json!({"count":rows.len(),"depositsUsd":deposits.map(usd),"debtUsd":debt.map(usd)}))
}

// The wallet spends from the canonical associated token account only.
// The aggregate can include frozen or unrelated secondary accounts.
fn available_usdc(rows: &Value, owner: &Pubkey) -> Option<u64> {
    let ata = spl_associated_token_account_client::address::get_associated_token_address(
        owner,
        &solana_pubkey::pubkey!("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"),
    )
    .to_string();
    let mut matching = rows["value"]
        .as_array()?
        .iter()
        .filter(|r| r["pubkey"] == ata);
    let account = &matching.next()?["account"];
    let info = &account["data"]["parsed"]["info"];
    if matching.next().is_some()
        || account["owner"] != SPL.to_string()
        || info["owner"] != owner.to_string()
        || info["mint"] != USDC
        || info["state"] != "initialized"
        || info["tokenAmount"]["decimals"] != 6
    {
        return None;
    }
    info["tokenAmount"]["amount"].as_str()?.parse().ok()
}

impl Services {
    async fn context_assets(&self, owner: &Pubkey) -> Result<(Vec<Asset>, Option<u64>)> {
        // Public mainnet RPC throttles two getTokenAccountsByOwner calls in one batch.
        // Pair each with a different required read to use two HTTP requests.
        let key = owner.to_string();
        let tokens = |id, program: Pubkey| {
            json!({
                "jsonrpc":"2.0","id":id,"method":"getTokenAccountsByOwner",
                "params":[key,{"programId":program.to_string()},{"encoding":"jsonParsed","commitment":"confirmed"}]
            })
        };
        let rpc = |batch: Value| read(self.http.post(&self.rpc_url).json(&batch), 2_097_152);
        let (first, second) = tokio::try_join!(
            rpc(
                json!([{"jsonrpc":"2.0","id":1,"method":"getGenesisHash","params":[]},tokens(3, SPL)])
            ),
            rpc(
                json!([{"jsonrpc":"2.0","id":2,"method":"getBalance","params":[key,{"commitment":"confirmed"}]},tokens(4, TOKEN_2022)])
            ),
        )?;
        let (first, second) = (parse(&first)?, parse(&second)?);
        if response(&first, 1)? != MAINNET {
            return Err(Failure::Provider);
        }
        let lamports = response(&second, 2)?["value"]
            .as_u64()
            .ok_or(Failure::Provider)?;
        let mut assets = vec![Asset {
            symbol: "SOL".into(),
            mint: None,
            amount: lamports.to_string(),
            decimals: 9,
            program: "native",
        }];
        assets.extend(combine(response(&first, 3)?, owner, SPL)?);
        // Only classic SPL with the canonical mint and decimals can be labeled USDC.
        if let Some(i) = assets.iter().position(|a| a.mint.as_deref() == Some(USDC)) {
            if assets[i].decimals != 6 {
                return Err(Failure::Provider);
            }
            assets[i].symbol = "USDC".into();
            assets[1..=i].rotate_right(1);
        }
        assets.extend(combine(response(&second, 4)?, owner, TOKEN_2022)?);
        Ok((assets, available_usdc(response(&first, 3)?, owner)))
    }

    #[cfg(test)]
    pub(crate) async fn sol_context(&self, owner: &Pubkey) -> Value {
        self.collect_wallet(owner, false, None).await
    }

    pub(crate) async fn sol_snapshot(&self, owner: &Pubkey, rich: bool, scan: Scan) -> Value {
        self.collect_wallet(owner, rich, Some(scan)).await
    }

    async fn collect_wallet(&self, owner: &Pubkey, rich: bool, protocols: Option<Scan>) -> Value {
        let key = owner.to_string();
        let kamino = async {
            let req = self.http.get(format!(
                "{}/kamino-market/{PRIMARY}/users/{key}/obligations",
                self.kamino_url
            ));
            parse(&read(req, 524_288).await?)
        };
        let (assets, wallet, market, stats) = tokio::join!(
            self.context_assets(owner),
            self.tool("coffer_get_wallet_positions", json!({"wallet":key})),
            kamino,
            self.tool("coffer_get_overview", json!({})),
        );
        let stats = stats.and_then(|data| {
            let metrics = overview(&data);
            if data["network"] != "mainnet"
                || metrics["pools"].is_null()
                    && metrics["tvlUSD"].is_null()
                    && metrics["volume24hUSD"].is_null()
            {
                return Err(Failure::Provider);
            }
            Ok(metrics)
        });
        let assets = assets.inspect_err(|_| self.monitor.fault("rpc")).ok();
        let usable =
            |source, result: Result<Value>| result.inspect_err(|_| self.monitor.fault(source)).ok();
        let mut context = json!({
            "assetCount":assets.as_ref().map(|(rows,_)|rows.len()),
            "usdcAtaRaw":assets.as_ref().and_then(|(_,amount)|amount.map(|n|n.to_string())),
            "assets":assets.as_ref().map(|(rows,_)| &rows[..rows.len().min(24)]),
            "coffer":usable("mcp",stats),
            "cofferPositions":usable("mcp",wallet.as_ref().map_err(|_| Failure::Provider).and_then(|v| positions(&key,v))),
            "kamino":usable("kamino",market.as_ref().map_err(|_| Failure::Provider).and_then(|v| obligations(&key,v)))
        });
        if let Some(scan) = protocols {
            let rows = assets.as_ref().map(|(r, _)| r.as_slice());
            super::defi::enrich(
                self,
                owner,
                scan,
                rows,
                wallet
                    .as_ref()
                    .ok()
                    .filter(|_| context["cofferPositions"].is_object()),
                market.as_ref().ok(),
                &mut context,
            )
            .await;
        }
        if rich {
            // Extracted before inference. No provider names or other untrusted text
            // from the detailed portfolio enter the prompt or chat history.
            let verified = &context["defi"]["coffer"];
            let pools = if let Some(rows) = verified["rows"]
                .as_array()
                .filter(|rows| !rows.is_empty() && verified["partial"] != true)
            {
                Some(rows.iter().take(64).map(|p|{
                    let id = p["pool"].as_str().unwrap_or_default();
                    json!({"pool":id,"label":format!("Coffer LP {}",id.chars().take(6).collect::<String>()),"valueUsd":p["usd"]})
                }).collect::<Vec<_>>())
            } else if !context["cofferPositions"].is_null() {
                wallet.ok().map(|w| {
                    w["positions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(64)
                        .map(|p| {
                            let id = p["pool"].as_str().filter(|x| x.parse::<Pubkey>().is_ok());
                            let name = p.get("poolName").unwrap_or(&p["name"]);
                            json!({"pool":id,"label":super::label(name),
                        "valueUsd":p["valueUsd"].as_f64().filter(|n| n.is_finite() && *n>=0.)})
                        })
                        .collect::<Vec<_>>()
                })
            } else {
                None
            };
            context["details"] = json!({"assets":assets.map(|(rows,_)| rows.into_iter().take(512).collect::<Vec<_>>()),"pools":pools});
        }
        context
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Profile, upstream::bounded};
    use axum::{
        routing::{get, post},
        Json, Router,
    };

    const OWNER: &str = "9hSR6S7WPtxmTojgo6GG3k4yDPecgJY292j7xrsUGWBu";
    const MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

    async fn fixture(fault: &'static str) -> Services {
        let rpc = move |Json(batch): Json<Value>| async move {
            let pair = batch.as_array().unwrap();
            assert_eq!(pair.len(), 2);
            let legacy = pair[0]["id"] == 1;
            let (id, program, method, params, result) = if legacy {
                let hash = if fault == "fork" { "wrong" } else { MAINNET };
                (1, SPL, "getGenesisHash", json!([]), json!(hash))
            } else {
                (
                    2,
                    TOKEN_2022,
                    "getBalance",
                    json!([OWNER,{"commitment":"confirmed"}]),
                    json!({"value":123}),
                )
            };
            assert_eq!(
                pair[0],
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            );
            assert_eq!(
                pair[1],
                json!({"jsonrpc":"2.0","id":id+2,"method":"getTokenAccountsByOwner",
                "params":[OWNER,{"programId":program.to_string()},{"encoding":"jsonParsed","commitment":"confirmed"}]})
            );
            let holder = if fault == "owner" { "wrong" } else { OWNER };
            let account = json!({"owner":program.to_string(),"data":{"parsed":{"info":{
                "owner":holder,"mint":MINT,"symbol":"untrusted","tokenAmount":{"amount":"42","decimals":6}
            }}}});
            let mut rows = vec![json!({"account":account})];
            if legacy && fault == "decimals" {
                rows[0]["account"]["data"]["parsed"]["info"]["tokenAmount"]["decimals"] = json!(9);
            }
            if legacy && fault == "large" {
                for i in 1..=30 {
                    let mut row = rows[0].clone();
                    let mut key = [0; 32];
                    key[31] = i;
                    row["account"]["data"]["parsed"]["info"]["mint"] =
                        json!(Pubkey::new_from_array(key).to_string());
                    rows.push(row);
                }
            }
            let token_id = if fault == "duplicate" { id } else { id + 2 };
            Json(json!([
                {"jsonrpc":"2.0","id":token_id,"result":{"value":rows}},
                {"jsonrpc":"2.0","id":id,"result":result}
            ]))
        };
        let mcp = move |Json(req): Json<Value>| async move {
            let item = match req["params"]["name"].as_str().unwrap() {
                "coffer_get_wallet_positions" => {
                    assert_eq!(req["params"]["arguments"], json!({"wallet":OWNER}));
                    let key = if fault == "wallet" { "wrong" } else { OWNER };
                    json!({"wallet":key,"totalValueUsd":5.5,"positions":[{"name":"untrusted"}]})
                }
                "coffer_get_overview" => {
                    assert_eq!(req["params"]["arguments"], json!({}));
                    let network = if fault == "network" {
                        "devnet"
                    } else {
                        "mainnet"
                    };
                    json!({"network":network,"poolCount":7,"volume24hUsd":50.5,"tvlUsd":"untrusted"})
                }
                _ => panic!("unexpected tool"),
            };
            Json(json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"text":item.to_string()}]}}))
        };
        let path = format!("/kamino-market/{PRIMARY}/users/{OWNER}/obligations");
        let kamino = move || async move {
            let market = if fault == "market" { "other" } else { PRIMARY };
            let state = json!({"owner":OWNER,"lendingMarket":market,"name":"untrusted",
                "depositedValueSf":(2u128<<60).to_string(),"borrowedAssetsMarketValueSf":(1u128<<59).to_string()});
            Json(json!([{"state":state},state]))
        };
        let router = Router::new()
            .route("/rpc", post(rpc))
            .route("/mcp", post(mcp))
            .route(&path, get(kamino))
            .route("/ping", get(|| async { "ok" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let profile = Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap();
        let mut service = Services::production(profile);
        service.rpc_url = format!("{base}/rpc");
        service.mcp_url = format!("{base}/mcp");
        service.kamino_url = base;
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        service
    }

    #[test]
    fn only_a_single_unfrozen_canonical_usdc_account_can_supply() {
        let owner: Pubkey = OWNER.parse().unwrap();
        let ata = spl_associated_token_account_client::address::get_associated_token_address(
            &owner,
            &MINT.parse().unwrap(),
        );
        let mut row = json!({"pubkey":ata.to_string(),"account":{"owner":SPL.to_string(),"data":{"parsed":{"info":{
            "owner":OWNER,"mint":MINT,"state":"initialized","tokenAmount":{"decimals":6,"amount":"5000000"}
        }}}}});
        assert_eq!(
            available_usdc(&json!({"value":[row]}), &owner),
            Some(5_000_000)
        );
        assert_eq!(available_usdc(&json!({"value":[row,row]}), &owner), None);
        row["account"]["data"]["parsed"]["info"]["state"] = json!("frozen");
        assert_eq!(available_usdc(&json!({"value":[row]}), &owner), None);
        row["account"]["data"]["parsed"]["info"]["state"] = json!("initialized");
        row["pubkey"] = json!(MINT);
        assert_eq!(available_usdc(&json!({"value":[row]}), &owner), None);
    }

    #[tokio::test]
    async fn five_requests_leave_one_for_inference_and_sanitize_every_source() {
        let service = fixture("").await;
        let owner = OWNER.parse().unwrap();
        let context = bounded(async {
            let data = service.sol_context(&owner).await;
            let probe = || read(service.http.get(format!("{}/ping", service.kamino_url)), 2);
            assert_eq!(probe().await?, "ok");
            assert!(matches!(probe().await, Err(Failure::Busy)));
            Ok(data)
        })
        .await
        .unwrap();
        assert_eq!(context.as_object().unwrap().len(), 6);
        assert_eq!(context["assetCount"], 3);
        assert_eq!(context["assets"].as_array().unwrap().len(), 3);
        assert_eq!(context["assets"][0]["amount"], "123");
        assert_eq!(context["assets"][1]["program"], "spl");
        assert_eq!(context["assets"][1]["symbol"], "USDC");
        assert_eq!(context["assets"][2]["program"], "token2022");
        assert_ne!(context["assets"][2]["symbol"], "USDC");
        assert_eq!(context["assets"][2]["mint"], MINT);
        assert_eq!(
            context["coffer"],
            json!({"pools":7,"volume24hUSD":50.5,"tvlUSD":null})
        );
        assert_eq!(context["cofferPositions"], json!({"count":1,"usd":5.5}));
        assert_eq!(
            context["kamino"],
            json!({"count":2,"depositsUsd":4.0,"debtUsd":1.0})
        );
        assert!(!context.to_string().contains("untrusted"));
    }

    #[tokio::test]
    async fn sol_and_canonical_usdc_survive_truncation_with_full_count() {
        let service = fixture("large").await;
        let context = service.sol_context(&OWNER.parse().unwrap()).await;
        let assets = context["assets"].as_array().unwrap();
        assert_eq!(context["assetCount"], 33);
        assert_eq!(assets.len(), 24);
        assert_eq!(assets[0]["symbol"], "SOL");
        assert_eq!(assets[1]["symbol"], "USDC");
        assert_eq!(assets[1]["mint"], MINT);
        assert_eq!(assets[1]["program"], "spl");
    }

    #[tokio::test]
    async fn reject_mixed_wallets_or_networks_without_discarding_other_sources() {
        for (fault, missing) in [
            ("owner", "assets"),
            ("fork", "assets"),
            ("duplicate", "assets"),
            ("decimals", "assets"),
            ("wallet", "cofferPositions"),
            ("network", "coffer"),
            ("market", "kamino"),
        ] {
            let service = fixture(fault).await;
            let data = service.sol_context(&OWNER.parse().unwrap()).await;
            assert_eq!(data["assetCount"].is_null(), missing == "assets");
            for key in ["assets", "coffer", "cofferPositions", "kamino"] {
                assert_eq!(data[key].is_null(), key == missing, "{fault} {key}");
            }
        }
    }

    #[test]
    fn reject_invalid_or_overflowing_metrics_and_distinguish_unknown_from_empty() {
        let valid = json!({"jsonrpc":"2.0","id":1,"result":MAINNET});
        for batch in [
            json!([valid]),
            json!([valid, valid, valid]),
            json!([{},{"id":1,"jsonrpc":"1.0","result":MAINNET}]),
            json!([{},{"id":1,"jsonrpc":"2.0","error":{},"result":MAINNET}]),
            json!([{},{"id":1,"jsonrpc":"2.0","result":null}]),
        ] {
            assert!(response(&batch, 1).is_err());
        }
        let mut row = json!({"owner":OWNER,"lendingMarket":PRIMARY,"depositedValueSf":"1"});
        let mut stale = row.clone();
        stale["lastUpdate"] = json!({"stale":1});
        stale["borrowedAssetsMarketValueSf"] = json!("0");
        assert_eq!(
            obligations(OWNER, &json!([stale])).unwrap(),
            json!({"count":1,"depositsUsd":null,"debtUsd":null})
        );
        assert_eq!(obligations(OWNER, &json!([])).unwrap()["debtUsd"], 0.0);
        assert!(obligations(OWNER, &json!([row])).unwrap()["debtUsd"].is_null());
        for v in [
            json!("-1"),
            json!(1),
            json!("invalid"),
            json!(u128::MAX.to_string()),
        ] {
            row["depositedValueSf"] = v;
            assert!(obligations(OWNER, &json!([row, row])).is_err());
        }
        for v in [json!(-1), json!("untrusted"), Value::Null] {
            assert!(positions(
                OWNER,
                &json!({"wallet":OWNER,"positions":[],"totalValueUsd":v})
            )
            .is_err());
        }
    }
}
