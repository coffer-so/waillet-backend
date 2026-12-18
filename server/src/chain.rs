use crate::{Failure, Result, Services};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use serde_json::{json, Value};
use solana_hash::Hash;
use solana_instruction::{AccountMeta, Instruction};
use solana_message::Message;
use solana_pubkey::{pubkey, Pubkey};
use spl_associated_token_account_client::{
    address::get_associated_token_address_with_program_id as ata,
    instruction::create_associated_token_account_idempotent,
};
use std::collections::BTreeMap;
use uuid::Uuid;

mod accounts;
use accounts::Accounts;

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
    program: &'static str,
    create_destination: bool,
    rent: String,
    pub message: String,
    last_valid_block_height: u64,
}

pub(super) struct Transfer {
    pub recipient: Pubkey,
    pub amount: String,
    pub mint: Option<Pubkey>,
}

fn build(
    sender: &Pubkey,
    transfer: &Transfer,
    accounts: &Accounts,
    block: Hash,
) -> Result<(TransferPlan, u64)> {
    let recipient = &transfer.recipient;
    let decimals = accounts.decimals;
    let n = units(&transfer.amount, decimals)?;
    if n > accounts.available || accounts.destination_balance.checked_add(n).is_none() {
        return Err(Failure::Invalid);
    }
    let mut source = None;
    let mut destination = None;
    let mut instructions = Vec::with_capacity(2);
    let program = accounts.program;
    let create_destination = transfer.mint.is_some() && accounts.rent_space.is_some();
    let expected_keys;
    if let Some(mint) = transfer.mint {
        let from = ata(sender, &mint, &program);
        let to = ata(recipient, &mint, &program);
        source = Some(from.to_string());
        destination = Some(to.to_string());
        if create_destination {
            instructions.push(create_associated_token_account_idempotent(
                sender, recipient, &mint, &program,
            ));
        }
        expected_keys = if create_destination { 8 } else { 5 };
        // Both supported token programs share the TransferChecked wire format.
        let mut data = vec![12];
        data.extend_from_slice(&n.to_le_bytes());
        data.push(decimals);
        instructions.push(Instruction {
            program_id: program,
            accounts: vec![
                AccountMeta::new(from, false),
                AccountMeta::new_readonly(mint, false),
                AccountMeta::new(to, false),
                AccountMeta::new_readonly(*sender, true),
            ],
            data,
        });
    } else {
        expected_keys = 3;
        instructions.push(solana_system_interface::instruction::transfer(
            sender, recipient, n,
        ));
    }
    let msg = Message::new_with_blockhash(&instructions, Some(sender), &block);
    if msg.account_keys.len() != expected_keys
        || msg.header.num_required_signatures != 1
        || msg.account_keys[0] != *sender
    {
        return Err(Failure::Invalid);
    }
    let plan = TransferPlan {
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
        program: if program == SPL {
            "spl"
        } else if program == TOKEN_2022 {
            "token2022"
        } else {
            "native"
        },
        create_destination,
        rent: "0".into(),
        fee: String::new(),
        last_valid_block_height: 0,
    };
    Ok((plan, if transfer.mint.is_none() { n } else { 0 }))
}

struct Rent {
    wallet: u64,
    ata: u64,
}

fn finish(
    mut plan: TransferPlan,
    accounts: &Accounts,
    principal: u64,
    fee: &Value,
    rent: Rent,
    latest: &Value,
    height: &Value,
) -> Result<TransferPlan> {
    let last = latest["value"]["lastValidBlockHeight"]
        .as_u64()
        .ok_or(Failure::Provider)?;
    let current = height.as_u64().ok_or(Failure::Provider)?;
    if !matches!(last.checked_sub(current), Some(1..=150)) {
        return Err(Failure::Provider);
    }
    let fee = fee["value"]
        .as_u64()
        .filter(|n| (1..=100_000).contains(n))
        .ok_or(Failure::Provider)?;
    if accounts.rent_space == Some(0) && principal < rent.wallet {
        return Err(Failure::Invalid);
    }
    // A native transfer funds a new recipient directly. Only ATA creation is
    // an extra deposit paid by the sender, independently of the network fee.
    let deposit = if plan.create_destination { rent.ata } else { 0 };
    // Fee collection and instruction execution have distinct rent checks.
    // A transfer that empties the account still needs a valid post-fee state.
    let after_fee = accounts.lamports.checked_sub(fee).ok_or(Failure::Invalid)?;
    let remaining = after_fee
        .checked_sub(principal)
        .and_then(|n| n.checked_sub(deposit))
        .ok_or(Failure::Invalid)?;
    if [after_fee, remaining]
        .into_iter()
        .any(|n| n != 0 && n < rent.wallet)
    {
        return Err(Failure::Invalid);
    }
    plan.fee = fee.to_string();
    plan.rent = deposit.to_string();
    plan.last_valid_block_height = last;
    Ok(plan)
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

    // Keep a single bounded HTTP request even if a new ATA needs its own deposit.
    async fn transfer_rent(&self, space: Option<usize>) -> Result<Rent> {
        use crate::upstream::{pair_result, parse, read};
        const METHOD: &str = "getMinimumBalanceForRentExemption";
        let minimum = |value: &Value| {
            value
                .as_u64()
                .filter(|n| (1..=10_000_000).contains(n))
                .ok_or(Failure::Provider)
        };
        let params = |bytes: usize| json!([bytes,{"commitment":"confirmed"}]);
        let Some(size) = space.filter(|s| *s != 0) else {
            let wallet = minimum(&self.rpc(METHOD, params(0)).await?)?;
            return Ok(Rent { wallet, ata: 0 });
        };
        let request = json!([
            {"jsonrpc":"2.0","id":1,"method":METHOD,"params":params(0)},
            {"jsonrpc":"2.0","id":2,"method":METHOD,"params":params(size)}
        ]);
        let data = parse(&read(self.http.post(&self.rpc_url).json(&request), 4096).await?)?;
        let wallet = minimum(pair_result(&data, 1)?)?;
        let ata = minimum(pair_result(&data, 2)?)?;
        if ata <= wallet {
            return Err(Failure::Provider);
        }
        Ok(Rent { wallet, ata })
    }

    pub async fn transfer(&self, owner: &Pubkey, request: &Transfer) -> Result<TransferPlan> {
        let keys = accounts::keys(owner, request)?;
        self.mainnet().await?;
        let data = self
            .rpc(
                "getMultipleAccounts",
                json!([keys,{"encoding":"jsonParsed","commitment":"confirmed"}]),
            )
            .await?;
        let accounts = Accounts::parse(owner, request, &data)?;
        let confirmed = json!({"commitment":"confirmed"});
        let latest = self.rpc("getLatestBlockhash", json!([confirmed])).await?;
        let block = latest["value"]["blockhash"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .filter(|b| *b != Hash::default())
            .ok_or(Failure::Provider)?;
        let (plan, principal) = build(owner, request, &accounts, block)?;
        let (fee, height, rent) = tokio::try_join!(
            self.rpc("getFeeForMessage", json!([plan.message, confirmed])),
            self.rpc("getBlockHeight", json!([confirmed])),
            self.transfer_rent(accounts.rent_space)
        )?;
        finish(plan, &accounts, principal, &fee, rent, &latest, &height)
    }
}

#[cfg(test)]
mod transfer_tests;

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
        assert!(accounts::keys(&owner, &t).is_err());
    }
}
