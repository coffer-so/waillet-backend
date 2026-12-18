use crate::{Failure, Result, Services};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use serde_json::{json, Value};
use solana_hash::Hash;
use solana_instruction::{AccountMeta, Instruction};
use solana_message::Message;
use solana_pubkey::{pubkey, Pubkey};
use spl_associated_token_account_client::address::get_associated_token_address;
use std::collections::BTreeMap;
use uuid::Uuid;

pub(crate) const MAINNET: &str = "5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d";
pub(crate) const SPL: Pubkey = pubkey!("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
pub(crate) const TOKEN_2022: Pubkey = pubkey!("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");

pub(super) fn address(text: &str) -> Result<Pubkey> {
    let owner: Pubkey = text.parse().map_err(|_| Failure::Invalid)?;
    if owner == Pubkey::default() || !owner.is_on_curve() {
        return Err(Failure::Invalid);
    }
    Ok(owner)
}

pub(super) fn units(amount: &str, decimals: u8) -> Result<u64> {
    let (a, b) = amount.split_once('.').unwrap_or((amount, ""));
    let d = usize::from(decimals);
    if a.is_empty()
        || amount.ends_with('.')
        || b.len() > d
        || d > 19
        || !a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit())
    {
        return Err(Failure::Invalid);
    }
    format!("{a}{b:0<d$}")
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or(Failure::Invalid)
}

#[derive(Serialize, Debug)]
pub(super) struct Asset {
    pub symbol: String,
    pub mint: Option<String>,
    pub amount: String,
    pub decimals: u8,
    pub program: &'static str,
}

pub(crate) fn combine(rows: &Value, owner: &Pubkey, program: Pubkey) -> Result<Vec<Asset>> {
    let mut totals = BTreeMap::<String, (u64, u8)>::new();
    for row in rows["value"].as_array().ok_or(Failure::Provider)? {
        let account = &row["account"];
        let info = &account["data"]["parsed"]["info"];
        if account["owner"] != program.to_string() || info["owner"] != owner.to_string() {
            return Err(Failure::Provider);
        }
        let mint = info["mint"]
            .as_str()
            .and_then(|s| s.parse::<Pubkey>().ok())
            .ok_or(Failure::Provider)?
            .to_string();
        let token = &info["tokenAmount"];
        let amount = token["amount"]
            .as_str()
            .and_then(|v| v.parse().ok())
            .ok_or(Failure::Provider)?;
        let decimals = token["decimals"]
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .ok_or(Failure::Provider)?;
        let total = totals.entry(mint).or_insert((0, decimals));
        if total.1 != decimals {
            return Err(Failure::Provider);
        }
        total.0 = total.0.checked_add(amount).ok_or(Failure::Provider)?;
    }
    Ok(totals
        .into_iter()
        .map(|(mint, (amount, decimals))| Asset {
            symbol: format!("{}…{}", &mint[..4], &mint[mint.len() - 4..]),
            mint: Some(mint),
            amount: amount.to_string(),
            decimals,
            program: if program == SPL { "spl" } else { "token2022" },
        })
        .collect())
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct TransferPlan {
    id: Uuid,
    network: &'static str,
    sender: String,
    recipient: String,
    amount: String,
    decimals: u8,
    mint: Option<String>,
    source: Option<String>,
    destination: Option<String>,
    fee: String,
    pub message: String,
    last_valid_block_height: u64,
}

pub(super) struct Transfer {
    pub recipient: Pubkey,
    pub amount: String,
    pub mint: Option<Pubkey>,
}

fn build(sender: &Pubkey, transfer: &Transfer, decimals: u8, block: Hash) -> Result<TransferPlan> {
    let recipient = &transfer.recipient;
    if sender == recipient {
        return Err(Failure::Invalid);
    }
    let n = units(&transfer.amount, decimals)?;
    let mut source = None;
    let mut destination = None;
    let ix = if let Some(mint) = transfer.mint {
        let from = get_associated_token_address(sender, &mint);
        let to = get_associated_token_address(recipient, &mint);
        source = Some(from.to_string());
        destination = Some(to.to_string());
        // SPL Token TransferChecked. No extensions, extra signers or ancillary instructions.
        let mut data = vec![12];
        data.extend_from_slice(&n.to_le_bytes());
        data.push(decimals);
        Instruction {
            program_id: SPL,
            accounts: vec![
                AccountMeta::new(from, false),
                AccountMeta::new_readonly(mint, false),
                AccountMeta::new(to, false),
                AccountMeta::new_readonly(*sender, true),
            ],
            data,
        }
    } else {
        solana_system_interface::instruction::transfer(sender, recipient, n)
    };
    let msg = Message::new_with_blockhash(&[ix], Some(sender), &block);
    if msg.account_keys.len() != if transfer.mint.is_some() { 5 } else { 3 } {
        return Err(Failure::Invalid);
    }
    Ok(TransferPlan {
        id: Uuid::new_v4(),
        network: "mainnet",
        sender: sender.to_string(),
        recipient: recipient.to_string(),
        amount: n.to_string(),
        decimals,
        mint: transfer.mint.map(|m| m.to_string()),
        source,
        destination,
        message: STANDARD.encode(msg.serialize()),
        fee: String::new(),
        last_valid_block_height: 0,
    })
}

impl Services {
    async fn mainnet(&self) -> Result<()> {
        if self.rpc("getGenesisHash", json!([])).await? != MAINNET {
            return Err(Failure::Provider);
        }
        Ok(())
    }

    pub async fn balances(&self, owner: &Pubkey) -> Result<Vec<Asset>> {
        self.mainnet().await?;
        let config = json!({"encoding":"jsonParsed","commitment":"confirmed"});
        let key = owner.to_string();
        let (sol, legacy, extensions) = tokio::try_join!(
            self.rpc("getBalance", json!([key,{"commitment":"confirmed"}])),
            self.rpc(
                "getTokenAccountsByOwner",
                json!([key,{"programId":SPL.to_string()},config])
            ),
            self.rpc(
                "getTokenAccountsByOwner",
                json!([key,{"programId":TOKEN_2022.to_string()},config])
            )
        )?;
        let mut rows = vec![Asset {
            symbol: "SOL".into(),
            mint: None,
            amount: sol["value"].as_u64().ok_or(Failure::Provider)?.to_string(),
            decimals: 9,
            program: "native",
        }];
        rows.extend(combine(&legacy, owner, SPL)?);
        rows.extend(combine(&extensions, owner, TOKEN_2022)?);
        Ok(rows)
    }

    pub async fn transfer(&self, owner: &Pubkey, request: &Transfer) -> Result<TransferPlan> {
        self.mainnet().await?;
        let decimals = if let Some(mint) = request.mint {
            let from = get_associated_token_address(owner, &mint);
            let to = get_associated_token_address(&request.recipient, &mint);
            let data=self.rpc("getMultipleAccounts",json!([[from.to_string(),to.to_string()],{"encoding":"jsonParsed","commitment":"confirmed"}])).await?;
            let mut decimals = None;
            for (i, key) in [owner, &request.recipient].iter().enumerate() {
                let acc = &data["value"][i];
                let info = &acc["data"]["parsed"]["info"];
                if acc["owner"] != SPL.to_string()
                    || info["owner"] != key.to_string()
                    || info["mint"] != mint.to_string()
                    || info["state"] != "initialized"
                {
                    return Err(Failure::Invalid);
                }
                let d = info["tokenAmount"]["decimals"]
                    .as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or(Failure::Provider)?;
                if decimals.replace(d).is_some_and(|prior| prior != d) {
                    return Err(Failure::Provider);
                }
                if i == 0
                    && units(&request.amount, d)?
                        > info["tokenAmount"]["amount"]
                            .as_str()
                            .and_then(|v| v.parse::<u64>().ok())
                            .ok_or(Failure::Provider)?
                {
                    return Err(Failure::Invalid);
                }
            }
            decimals.ok_or(Failure::Provider)?
        } else {
            9
        };
        let latest = self
            .rpc("getLatestBlockhash", json!([{"commitment":"confirmed"}]))
            .await?;
        let block = latest["value"]["blockhash"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or(Failure::Provider)?;
        let mut plan = build(owner, request, decimals, block)?;
        plan.last_valid_block_height = latest["value"]["lastValidBlockHeight"]
            .as_u64()
            .ok_or(Failure::Provider)?;
        let fee = self
            .rpc(
                "getFeeForMessage",
                json!([plan.message,{"commitment":"confirmed"}]),
            )
            .await?;
        plan.fee = fee["value"].as_u64().ok_or(Failure::Provider)?.to_string();
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_wrong_owner_mint_overflow_and_account_collisions() {
        let owner = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let row = |decimals: u8, n: u64| {
            json!({"account":{"owner":SPL.to_string(),"data":{"parsed":{"info":{
                "owner":owner.to_string(),"mint":mint.to_string(),"tokenAmount":{"decimals":decimals,"amount":n.to_string()}
            }}}}})
        };
        assert!(combine(&json!({"value":[row(8,1)]}), &owner, TOKEN_2022).is_err());
        assert!(combine(&json!({"value":[row(8,1),row(9,1)]}), &owner, SPL).is_err());
        assert!(combine(&json!({"value":[row(9,1),row(9,u64::MAX)]}), &owner, SPL).is_err());
        let t = Transfer {
            mint: Some(owner),
            amount: "1".into(),
            recipient: mint,
        };
        assert!(build(&owner, &t, 0, Hash::default()).is_err());
    }
}
