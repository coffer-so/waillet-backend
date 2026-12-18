use super::{ata, Failure, Pubkey, Result, Transfer, Value, SPL, TOKEN_2022};
use spl_associated_token_account_client::program::ID as ASSOCIATED;

pub(super) struct Accounts {
    pub program: Pubkey,
    pub decimals: u8,
    pub available: u64,
    pub destination_balance: u64,
    pub lamports: u64,
    pub rent_space: Option<usize>,
}

// Query both possible ATA pairs in the same bank as the mint and fee payer.
// Only the pair derived for the verified mint owner is eligible for spending.
pub(super) fn keys(sender: &Pubkey, transfer: &Transfer) -> Result<Vec<String>> {
    let recipient = &transfer.recipient;
    let reserved = [Pubkey::default(), SPL, TOKEN_2022, ASSOCIATED];
    if sender == recipient
        || [sender, recipient]
            .iter()
            .any(|k| !k.is_on_curve() || reserved.contains(k))
    {
        return Err(Failure::Invalid);
    }
    let mut keys = Vec::with_capacity(7);
    if let Some(mint) = transfer.mint {
        if mint == *sender || mint == *recipient || reserved.contains(&mint) {
            return Err(Failure::Invalid);
        }
        keys.extend([
            ata(sender, &mint, &SPL).to_string(),
            ata(recipient, &mint, &SPL).to_string(),
            mint.to_string(),
            ata(sender, &mint, &TOKEN_2022).to_string(),
            ata(recipient, &mint, &TOKEN_2022).to_string(),
        ]);
    }
    keys.extend([sender.to_string(), recipient.to_string()]);
    Ok(keys)
}

fn wallet(account: &Value) -> Result<u64> {
    if account["owner"] != Pubkey::default().to_string()
        || account["executable"] != false
        || account["space"] != 0
    {
        return Err(Failure::Invalid);
    }
    account["lamports"].as_u64().ok_or(Failure::Provider)
}

fn token_info<'a>(account: &'a Value, program: Pubkey, kind: &str) -> Result<&'a Value> {
    let parsed = &account["data"]["parsed"];
    if account["owner"] != program.to_string()
        || account["executable"] != false
        || parsed["type"] != kind
    {
        return Err(Failure::Invalid);
    }
    let info = &parsed["info"];
    let extensions = match info.get("extensions") {
        None => &[][..],
        Some(value) => value.as_array().ok_or(Failure::Provider)?.as_slice(),
    };
    for extension in extensions {
        if program != TOKEN_2022
            || !matches!(
                (kind, extension["extension"].as_str()),
                ("mint", Some("metadataPointer" | "tokenMetadata"))
                    | ("account", Some("immutableOwner"))
            )
        {
            return Err(Failure::Invalid);
        }
    }
    // A parser that drops an unsupported TLV list must not make an extended
    // Token-2022 account look like a bare mint or a standard account.
    if program == TOKEN_2022 {
        let size = account["space"].as_u64().ok_or(Failure::Provider)?;
        let valid = match (kind, extensions.len()) {
            ("mint", 0) => size == 82,
            ("mint", _) => size > 165,
            ("account", 0) => size == 165,
            ("account", 1) => size == 170,
            _ => false,
        };
        if !valid {
            return Err(Failure::Invalid);
        }
    }
    Ok(info)
}

fn balance(
    account: &Value,
    program: Pubkey,
    owner: &Pubkey,
    mint: Pubkey,
    decimals: u8,
) -> Result<u64> {
    let info = token_info(account, program, "account")?;
    if info["owner"] != owner.to_string()
        || info["mint"] != mint.to_string()
        || info["state"] != "initialized"
    {
        return Err(Failure::Invalid);
    }
    if info["tokenAmount"]["decimals"] != decimals {
        return Err(Failure::Provider);
    }
    info["tokenAmount"]["amount"]
        .as_str()
        .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .ok_or(Failure::Provider)
}

impl Accounts {
    pub fn parse(sender: &Pubkey, transfer: &Transfer, data: &Value) -> Result<Self> {
        let rows = data["value"].as_array().ok_or(Failure::Provider)?;
        // A truncated response must never be treated as an absent account.
        let [tokens @ .., payer, recipient] = rows.as_slice() else {
            return Err(Failure::Provider);
        };
        let lamports = wallet(payer)?;
        let recipient_balance = if recipient.is_null() {
            0
        } else {
            wallet(recipient)?
        };
        let Some(mint) = transfer.mint else {
            if !tokens.is_empty() {
                return Err(Failure::Provider);
            }
            return Ok(Self {
                program: Pubkey::default(),
                decimals: 9,
                available: lamports,
                destination_balance: recipient_balance,
                lamports,
                rent_space: recipient.is_null().then_some(0),
            });
        };
        let [legacy_src, legacy_dst, mint_account, extended_src, extended_dst] = tokens else {
            return Err(Failure::Provider);
        };
        let (program, src, dst) = if mint_account["owner"] == SPL.to_string() {
            (SPL, legacy_src, legacy_dst)
        } else {
            (TOKEN_2022, extended_src, extended_dst)
        };
        let info = token_info(mint_account, program, "mint")?;
        if info["isInitialized"] != true {
            return Err(Failure::Invalid);
        }
        let decimals = info["decimals"]
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .ok_or(Failure::Provider)?;
        let available = balance(src, program, sender, mint, decimals)?;
        let destination_balance = if dst.is_null() {
            0
        } else {
            balance(dst, program, &transfer.recipient, mint, decimals)?
        };
        // Token-2022 ATAs also allocate a type byte and ImmutableOwner TLV.
        let space = if program == SPL { 165 } else { 165 + 1 + 4 };
        Ok(Self {
            program,
            decimals,
            available,
            destination_balance,
            lamports,
            rent_space: dst.is_null().then_some(space),
        })
    }
}
