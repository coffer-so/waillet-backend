use super::*;
use crate::{model::Profile, upstream::bounded};
use axum::{routing::post, Json, Router};
use ed25519_dalek::SigningKey;
use spl_associated_token_account_client::program::ID as ASSOCIATED;

fn key(seed: u8) -> Pubkey {
    Pubkey::new_from_array(
        SigningKey::from_bytes(&[seed; 32])
            .verifying_key()
            .to_bytes(),
    )
}

fn request(mint: Option<Pubkey>) -> Transfer {
    Transfer {
        recipient: key(2),
        amount: "1.25".into(),
        mint,
    }
}

fn mint() -> Pubkey {
    Pubkey::find_program_address(&[b"test-mint"], &key(3)).0
}

fn wallet() -> Value {
    json!({"executable":false,"space":0,"owner":Pubkey::default().to_string(),"lamports":2_000_000_000})
}

fn snapshot(program: Pubkey, create: bool) -> Value {
    if program == Pubkey::default() {
        let recipient = if create { Value::Null } else { wallet() };
        return json!({"value":[wallet(),recipient]});
    }
    let extended = program == TOKEN_2022;
    let token = |owner: Pubkey| {
        let mut info = json!({"owner":owner.to_string(),"state":"initialized","mint":mint().to_string(),
                             "tokenAmount":{"decimals":6,"amount":"1250000"}});
        if extended {
            info["extensions"] = json!([{"extension":"immutableOwner"}]);
        }
        json!({"executable":false,"owner":program.to_string(),"space":if extended { 170 } else { 165 },
               "data":{"parsed":{"type":"account","info":info}}})
    };
    let mint = json!({"executable":false,"owner":program.to_string(),"space":82,
                     "data":{"parsed":{"type":"mint","info":{"decimals":6,"isInitialized":true}}}});
    let src = token(key(1));
    let dst = if create { Value::Null } else { token(key(2)) };
    if extended {
        json!({"value":[null,null,mint,src,dst,wallet(),wallet()]})
    } else {
        json!({"value":[src,dst,mint,null,null,wallet(),wallet()]})
    }
}

// Decode the actual RPC fee request as well as the final unsigned message.
async fn mock_transfer(program: Pubkey, create: bool, rent: u64) -> Result<TransferPlan> {
    let accounts = snapshot(program, create);
    let native = program == Pubkey::default();
    let transfer = request((!native).then(mint));
    let keys = accounts::keys(&key(1), &transfer).unwrap();
    let space = if native {
        0
    } else if program == SPL {
        165
    } else {
        170
    };
    let router = Router::new().route(
        "/",
        post(move |Json(v): Json<Value>| {
            let response = if v.is_array() {
                assert!(create && !native);
                for (i, bytes) in [0, space].into_iter().enumerate() {
                    assert_eq!(v[i]["method"], "getMinimumBalanceForRentExemption");
                    assert_eq!(v[i]["params"][0], bytes);
                }
                json!([{"jsonrpc":"2.0","id":2,"result":rent},{"jsonrpc":"2.0","id":1,"result":890880}])
            } else {
                let result = match v["method"].as_str().unwrap() {
                    "getGenesisHash" => json!(MAINNET),
                    "getMultipleAccounts" => {
                        assert_eq!(v["params"][0], json!(keys));
                        assert_eq!(v["params"][1]["encoding"], "jsonParsed");
                        accounts.clone()
                    }
                    "getLatestBlockhash" => {
                        json!({"value":{"blockhash":key(7).to_string(),"lastValidBlockHeight":250}})
                    }
                    "getBlockHeight" => json!(100),
                    "getFeeForMessage" => {
                        let message = decode(v["params"][0].as_str().unwrap());
                        assert_eq!(message.account_keys[0], key(1));
                        json!({"value":5000})
                    }
                    "getMinimumBalanceForRentExemption" => {
                        assert_eq!(v["params"][0], 0);
                        json!(890880)
                    }
                    _ => panic!("unexpected RPC"),
                };
                json!({"jsonrpc":"2.0","id":v["id"],"result":result})
            };
            async move { Json(response) }
        }),
    );
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut services =
        Services::production(Profile::load(include_str!("../../agent.toml")).unwrap());
    services.rpc_url = format!("http://{}", tcp.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(tcp, router).await.unwrap() });
    let result = bounded(services.transfer(&key(1), &transfer)).await;
    server.abort();
    result
}

fn decode(message: &str) -> Message {
    bincode::deserialize(&STANDARD.decode(message).unwrap()).unwrap()
}

#[tokio::test]
async fn solana_token_messages_use_canonical_program_and_order() {
    for (program, label) in [(SPL, "spl"), (TOKEN_2022, "token2022")] {
        for create in [false, true] {
            let plan = mock_transfer(program, create, 2_074_080).await.unwrap();
            let message = decode(&plan.message);
            assert_eq!(message.header.num_required_signatures, 1);
            assert_eq!(message.header.num_readonly_signed_accounts, 0);
            assert_eq!(
                message.header.num_readonly_unsigned_accounts,
                if create { 5 } else { 2 }
            );
            assert_eq!(message.account_keys[0], key(1));
            assert_eq!(message.account_keys.len(), if create { 8 } else { 5 });
            assert_eq!(message.instructions.len(), if create { 2 } else { 1 });
            assert_eq!(message.recent_blockhash.to_string(), key(7).to_string());
            let derive = |wallet: Pubkey| {
                Pubkey::find_program_address(
                    &[wallet.as_ref(), program.as_ref(), mint().as_ref()],
                    &ASSOCIATED,
                )
                .0
            };
            let src = derive(key(1));
            let dst = derive(key(2));
            let accounts = |i: usize| {
                message.instructions[i]
                    .accounts
                    .iter()
                    .map(|n| message.account_keys[*n as usize])
                    .collect::<Vec<_>>()
            };
            if create {
                let ix = &message.instructions[0];
                assert_eq!(
                    message.account_keys[ix.program_id_index as usize],
                    ASSOCIATED
                );
                assert_eq!(ix.data, [1]);
                assert_eq!(
                    accounts(0),
                    [key(1), dst, key(2), mint(), Pubkey::default(), program]
                );
            }
            let ix = message.instructions.last().unwrap();
            assert_eq!(message.account_keys[ix.program_id_index as usize], program);
            assert_eq!(accounts(usize::from(create)), [src, mint(), dst, key(1)]);
            assert_eq!(ix.data.len(), 10);
            assert_eq!((ix.data[0], ix.data[9]), (12, 6));
            assert_eq!(&ix.data[1..9], 1_250_000u64.to_le_bytes());
            let p = json!(plan);
            assert_eq!(p["program"], label);
            assert_eq!(p["source"], src.to_string());
            assert_eq!(p["destination"], dst.to_string());
            assert_eq!(p["amount"], "1250000");
            assert_eq!(p["fee"], "5000");
            assert_eq!(p["createDestination"], create);
            assert_eq!(p["rent"], if create { "2074080" } else { "0" });
            assert_eq!(p["lastValidBlockHeight"], 250);
        }
    }
}

#[tokio::test]
async fn solana_native_message_and_rent_bounds() {
    for create in [false, true] {
        let plan = mock_transfer(Pubkey::default(), create, 890880)
            .await
            .unwrap();
        assert_eq!(plan.program, "native");
        assert_eq!(plan.rent, "0");
        assert!(!plan.create_destination);
        assert!(plan.source.is_none() && plan.destination.is_none() && plan.mint.is_none());
        let message = decode(&plan.message);
        assert_eq!(message.account_keys, [key(1), key(2), Pubkey::default()]);
        assert_eq!(message.instructions.len(), 1);
        let ix = &message.instructions[0];
        assert_eq!(ix.program_id_index, 2);
        assert_eq!(ix.accounts, [0, 1]);
        assert_eq!(&ix.data[..4], 2u32.to_le_bytes());
        assert_eq!(&ix.data[4..], 1_250_000_000u64.to_le_bytes());
    }
    for rent in [0, 890_880, 10_000_001] {
        assert!(matches!(
            mock_transfer(TOKEN_2022, true, rent).await,
            Err(Failure::Provider)
        ));
    }
}

#[test]
fn solana_token_extensions_fail_closed() {
    let transfer = request(Some(mint()));
    let mut data = snapshot(TOKEN_2022, false);
    let parse = |v: &Value| Accounts::parse(&key(1), &transfer, v);
    data["value"][2]["space"] = json!(354);
    assert!(parse(&data).is_err());
    let ext = "/value/2/data/parsed/info";
    for name in [
        "transferFeeConfig",
        "transferHook",
        "permanentDelegate",
        "defaultAccountState",
        "confidentialTransferMint",
        "nonTransferable",
        "scaledUiAmountConfig",
        "pausableConfig",
        "unknown",
    ] {
        data.pointer_mut(ext).unwrap()["extensions"] = json!([{"extension":name}]);
        assert!(parse(&data).is_err(), "{name}");
    }
    data.pointer_mut(ext).unwrap()["extensions"] =
        json!([{"extension":"metadataPointer"},{"extension":"tokenMetadata"}]);
    assert!(parse(&data).is_ok());
    for name in [
        "memoTransfer",
        "transferFeeAmount",
        "confidentialTransferAccount",
        "transferHookAccount",
        "tokenMetadata",
    ] {
        data["value"][4]["data"]["parsed"]["info"]["extensions"] = json!([{"extension":name}]);
        assert!(parse(&data).is_err(), "{name}");
    }
    data["value"][4]["data"]["parsed"]["info"]["extensions"] = json!([]);
    assert!(parse(&data).is_err());
    data["value"][4]["space"] = json!(165);
    assert!(parse(&data).is_ok());
}

#[test]
fn solana_account_state_and_wallet_identity_are_mandatory() {
    let owner = key(1);
    let mut transfer = request(Some(mint()));
    for invalid in [
        owner,
        key(2),
        SPL,
        TOKEN_2022,
        Pubkey::default(),
        ASSOCIATED,
    ] {
        transfer.mint = Some(invalid);
        assert!(accounts::keys(&owner, &transfer).is_err());
    }
    transfer.mint = Some(mint());
    for invalid in [owner, mint(), Pubkey::default(), SPL, ASSOCIATED] {
        transfer.recipient = invalid;
        assert!(accounts::keys(&owner, &transfer).is_err());
    }
    transfer.recipient = key(2);
    for (path, bad) in [
        ("/value/0", Value::Null),
        ("/value/0/data/parsed/info/owner", json!(key(9).to_string())),
        (
            "/value/0/data/parsed/info/tokenAmount/amount",
            json!("+10000000"),
        ),
        ("/value/1/data/parsed/info/state", json!("frozen")),
        ("/value/1/data/parsed/info/mint", json!(key(8).to_string())),
        ("/value/1/data/parsed/info/tokenAmount/decimals", json!(7)),
        ("/value/1/owner", json!(TOKEN_2022.to_string())),
        ("/value/1/executable", json!(true)),
        ("/value/2/owner", json!(key(5).to_string())),
        ("/value/2/data/parsed/type", json!("account")),
        ("/value/2/data/parsed/info/isInitialized", json!(false)),
        ("/value/2/data/parsed/info/decimals", json!(256)),
        ("/value/5", Value::Null),
        ("/value/5/space", json!(80)),
        ("/value/6/owner", json!(SPL.to_string())),
        ("/value/6/executable", json!(true)),
    ] {
        let mut data = snapshot(SPL, false);
        *data.pointer_mut(path).unwrap() = bad;
        assert!(Accounts::parse(&owner, &transfer, &data).is_err(), "{path}");
    }
    for malformed in [
        json!({"value":[]}),
        json!({"value":[wallet(),wallet()]}),
        json!({}),
    ] {
        assert!(Accounts::parse(&owner, &transfer, &malformed).is_err());
    }
}

#[test]
fn solana_rejects_stale_blocks_unreasonable_fees_and_underfunding() {
    let owner = key(1);
    let token = request(Some(mint()));
    let mut accounts = Accounts::parse(&owner, &token, &snapshot(SPL, true)).unwrap();
    let check = |transfer: &Transfer, a: &Accounts, fee: Value, rent, height| {
        let (plan, principal) = build(&owner, transfer, a, Hash::new_unique())?;
        finish(
            plan,
            a,
            principal,
            &json!({"value":fee}),
            Rent {
                wallet: 890_880,
                ata: rent,
            },
            &json!({"value":{"lastValidBlockHeight":250}}),
            &json!(height),
        )
    };
    for bad in [Value::Null, json!(0), json!(100001)] {
        assert!(matches!(
            check(&token, &accounts, bad, 2_039_280, 150),
            Err(Failure::Provider)
        ));
    }
    for height in [99, 250, 251] {
        assert!(matches!(
            check(&token, &accounts, json!(5000), 2_039_280, height),
            Err(Failure::Provider)
        ));
    }
    accounts.lamports = 2_044_279;
    assert!(check(&token, &accounts, json!(5000), 2_039_280, 150).is_err());
    accounts.lamports += 1;
    assert!(check(&token, &accounts, json!(5000), 2_039_280, 150).is_ok());
    for remaining in [1, 890_879, 890_880] {
        accounts.lamports = 2_044_280 + remaining;
        assert_eq!(
            check(&token, &accounts, json!(5000), 2_039_280, 150).is_ok(),
            remaining == 890_880
        );
    }
    accounts.destination_balance = u64::MAX;
    assert!(check(&token, &accounts, json!(5000), 2_039_280, 150).is_err());
    accounts.destination_balance = 0;
    accounts.available -= 1;
    assert!(check(&token, &accounts, json!(5000), 2_039_280, 150).is_err());
    let mut native = request(None);
    let mut accounts =
        Accounts::parse(&owner, &native, &snapshot(Pubkey::default(), true)).unwrap();
    accounts.lamports = 1_250_004_999;
    assert!(check(&native, &accounts, json!(5000), 890880, 150).is_err());
    for remaining in [0, 1, 890_879, 890_880] {
        accounts.lamports = 1_250_005_000 + remaining;
        assert_eq!(
            check(&native, &accounts, json!(5000), 890880, 150).is_ok(),
            matches!(remaining, 0 | 890_880)
        );
    }
    let mut existing =
        Accounts::parse(&owner, &native, &snapshot(Pubkey::default(), false)).unwrap();
    existing.lamports = 890_881;
    native.amount = "0.000885881".into();
    assert!(check(&native, &existing, json!(5000), 0, 150).is_err());
    native.amount = "0.000890879".into();
    assert!(check(&native, &accounts, json!(5000), 890880, 150).is_err());
    native.amount = "0.000890880".into();
    assert!(check(&native, &accounts, json!(5000), 890880, 150).is_ok());
}
