//! Parse only the complete current command. Preserve case of all public keys.
use crate::{
    agent::USDC,
    chain::{address, Transfer},
    Failure, Result, Services,
};
use serde_json::{json, Value};
use solana_pubkey::Pubkey;

pub(super) struct Command<'a> {
    amount: String,
    asset: &'a str,
    beneficiary: &'a str,
    russian: bool,
}

pub(super) fn parse(text: &str) -> Option<Option<Command<'_>>> {
    let words: Vec<_> = text.split_whitespace().collect();
    let (verb, rest) = words.split_first()?;
    let russian = match verb.to_lowercase().as_str() {
        "send" | "transfer" => false,
        "отправь" | "переведи" | "отправить" | "перевести" | "скинь" => {
            true
        }
        _ => return None,
    };
    let (amount, asset, beneficiary) = match rest {
        [a, b, c] => (*a, *b, *c),
        [a, b, join, c]
            if (!russian && join.eq_ignore_ascii_case("to"))
                || (russian && matches!(join.to_lowercase().as_str(), "на" | "для" | "по")) =>
        {
            (*a, *b, *c)
        }
        [a, b, join, noun, c]
            if russian
                && join.to_lowercase() == "на"
                && matches!(
                    noun.to_lowercase().as_str(),
                    "кошелек" | "кошелёк" | "адрес"
                ) =>
        {
            (*a, *b, *c)
        }
        _ => return Some(None),
    };
    let amount = if russian {
        amount.replace(',', ".")
    } else {
        amount.to_owned()
    };
    let whole = amount.split('.').next()?;
    if whole.len() > 1 && whole.starts_with('0') {
        return Some(None);
    }
    Some(Some(Command {
        amount,
        asset,
        beneficiary,
        russian,
    }))
}

impl Command<'_> {
    pub(super) async fn build(
        self,
        s: &Services,
        owner: &Pubkey,
        evm: Option<&str>,
    ) -> Result<(String, Value)> {
        let plan = if let Some(from) = evm {
            s.avalanche_send(from, self.beneficiary, &self.amount, self.asset)
                .await?
        } else {
            let mint = if self.asset.eq_ignore_ascii_case("SOL") {
                None
            } else if self.asset.eq_ignore_ascii_case("USDC") {
                Some(USDC.parse().unwrap())
            } else {
                Some(self.asset.parse().map_err(|_| Failure::Invalid)?)
            };
            let request = Transfer {
                mint,
                amount: self.amount,
                recipient: address(self.beneficiary)?,
            };
            json!(s.transfer(owner, &request).await?)
        };
        let answer = if self.russian {
            "Перевод подготовлен. Проверь сеть, адрес получателя, токен, сумму и комиссию. Ничего не отправлено."
        } else {
            "Transfer prepared. Review the network, recipient, asset, amount and fee. Nothing has been sent."
        };
        Ok((answer.to_owned(), plan))
    }
}
