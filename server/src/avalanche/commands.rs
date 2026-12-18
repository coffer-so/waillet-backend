//! Typed user input is the only source of an amount, asset and slippage.
//! Never parse past chat entries or model replies as spending instructions.
use super::{decimal, Services};
use crate::{Failure, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Intent<'a> {
    Swap {
        amount: u128,
        native: bool,
        bps: u16,
    },
    Lending {
        op: &'a str,
        asset: &'static str,
        amount: u128,
    },
    Help(&'static str),
    Wallet(&'static str),
    Question,
}

const SWAP: &str = "Use Swap 0.5 AVAX to native USDC with 1% slippage. AVAX and WAVAX are separate inputs. Slippage defaults to 0.5% and cannot exceed 5%.";
const ETH: &str = "ETH is not the native asset on Avalanche. This route accepts AVAX or WAVAX and outputs native USDC. Bridged ETH is unsupported. No transaction was built. To use AVAX, try Swap 0.5 AVAX to native USDC with 1% slippage.";
const LENDING: &str = "Try Aave supply 1 USDC. Supported operations are supply, borrow, repay and withdraw with USDC or WAVAX.";
const WALLET: &str =
    "This operation needs the wallet's local builder. No transaction has been prepared here.";

pub(super) fn fixed(text: &str, decimals: usize) -> Option<u128> {
    let (a, b) = text.split_once('.').unwrap_or((text, ""));
    if a.is_empty()
        || text.ends_with('.')
        || b.len() > decimals
        || text.len() > 40
        || !a.bytes().chain(b.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    format!("{a}{b:0<decimals$}").parse().ok()
}

fn parse<'a>(words: &[&'a str]) -> Intent<'a> {
    use Intent::*;
    let words = words
        .strip_prefix(&["please"])
        .or_else(|| words.strip_prefix(&["can", "you"]))
        .unwrap_or(words);
    let trailing_chain = words.strip_suffix(&["on", "avalanche"]);
    let words = trailing_chain.unwrap_or(words);
    let words = match words {
        ["uniswap", "swap" | "lp", ..] => &words[1..],
        ["uniswap", "aave" | "send" | "wrap" | "unwrap", ..] => return Help(SWAP),
        _ => words,
    };
    match words {
        ["swap"]
        | ["swap", "avax" | "wavax"]
        | ["swap", "avax" | "wavax", "to" | "for" | "into" | "->", "usdc"]
        | ["swap", "avax" | "wavax", "to" | "for" | "into" | "->", "native", "usdc"]
        | ["aave", "supply"]
        | ["aave", "supply", "usdc" | "wavax"] => Question,
        ["swap", _, "eth" | "weth" | "weth.e", ..] => Help(ETH),
        ["swap", amount, token @ ("avax" | "wavax"), "to" | "for" | "into" | "->", rest @ ..] => {
            let Some(amount) = fixed(amount, 18).filter(|n| *n > 0) else {
                return Help(SWAP);
            };
            let rest = rest.strip_prefix(&["native"]).unwrap_or(rest);
            let Some(rest) = rest.strip_prefix(&["usdc"]) else {
                return Help(SWAP);
            };
            let rest = match rest.strip_prefix(&["on", "avalanche"]) {
                Some(_) if trailing_chain.is_some() => return Help(SWAP),
                Some(rest) => rest,
                None => rest,
            };
            let bps = match rest {
                [] => 50,
                ["with", percent, "slippage"] => {
                    let Some(bps) = percent
                        .strip_suffix('%')
                        .and_then(|s| fixed(s, 2))
                        .filter(|n| *n <= 500)
                    else {
                        return Help(SWAP);
                    };
                    bps as u16
                }
                _ => return Help(SWAP),
            };
            Swap {
                amount,
                native: *token == "avax",
                bps,
            }
        }
        ["swap", ..] => Help(SWAP),
        ["aave", op @ ("supply" | "withdraw" | "borrow" | "repay"), amount, token] => {
            let (asset, decimals) = match *token {
                "usdc" => ("USDC", 6),
                "wavax" => ("WAVAX", 18),
                _ => return Help(LENDING),
            };
            match fixed(amount, decimals) {
                Some(n) if n > 0 => Lending {
                    op,
                    asset,
                    amount: n,
                },
                _ => Help(LENDING),
            }
        }
        ["aave", "supply" | "withdraw" | "borrow" | "repay", ..] => Help(LENDING),
        ["send", ..] => Wallet("send"),
        ["wrap", ..] => Wallet("wrap"),
        ["unwrap", ..] => Wallet("unwrap"),
        ["lp", ..] => Wallet("lp"),
        _ => Question,
    }
}

const RU_SWAP: &str = "Укажи сумму и направление обмена. Например, «Обменяй 0,5 AVAX на USDC с проскальзыванием 1%». Допустимый диапазон от 0 до 5%, по умолчанию 0,5%.";
const RU_ETH: &str = "В Avalanche этот маршрут поддерживает AVAX и WAVAX с получением нативного USDC. Для ETH и WETH.e маршрут недоступен. Транзакция не создана.";

fn russian_swap(words: &[&str]) -> Intent<'static> {
    let words = words
        .strip_suffix(&["в", "сети", "avalanche"])
        .or_else(|| words.strip_suffix(&["на", "avalanche"]))
        .unwrap_or(words);
    if matches!(
        words,
        [_] | [_, "avax" | "wavax"]
            | [_, "avax" | "wavax", "на", "usdc"]
            | [_, "avax" | "wavax", "на", "нативный", "usdc"]
    ) {
        return Intent::Question;
    }
    let [_, amount, token, "на", rest @ ..] = words else {
        return Intent::Help(RU_SWAP);
    };
    if matches!(*token, "eth" | "weth" | "weth.e") {
        return Intent::Help(RU_ETH);
    }
    let rest = rest.strip_prefix(&["нативный"]).unwrap_or(rest);
    let bps = match rest {
        ["usdc"] => 50,
        ["usdc", "с", "проскальзыванием", percent] => {
            let Some(bps) = percent
                .strip_suffix('%')
                .and_then(|v| fixed(&v.replace(',', "."), 2))
                .filter(|n| *n <= 500)
            else {
                return Intent::Help(RU_SWAP);
            };
            bps as u16
        }
        _ => return Intent::Help(RU_SWAP),
    };
    let Some(amount) = fixed(&amount.replace(',', "."), 18).filter(|n| *n > 0) else {
        return Intent::Help(RU_SWAP);
    };
    match *token {
        "avax" | "wavax" => Intent::Swap {
            amount,
            native: *token == "avax",
            bps,
        },
        _ => Intent::Help(RU_SWAP),
    }
}

// The extension constructs the reverse route locally. Match its complete
// six-word grammar before normalizing punctuation, prefixes or chain suffixes.
fn reverse_handoff(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let words: Vec<_> = lower.split_whitespace().collect();
    let ["uniswap", "swap", amount, "usdc", "to", "wavax"] = words.as_slice() else {
        return false;
    };
    let whole = amount.split('.').next().unwrap_or_default();
    whole.len() <= 27
        && (whole == "0" || !whole.starts_with('0'))
        && fixed(amount, 6).is_some_and(|n| n > 0)
}

// Use the same command grammar for the legacy action and its v1 builder.
fn classify<'a>(text: &str, lower: &'a str) -> (Intent<'a>, bool) {
    if reverse_handoff(text) {
        return (Intent::Wallet("swap"), false);
    }
    let lower = lower.strip_suffix(['?', '!', '.']).unwrap_or(lower);
    let words: Vec<_> = lower.split_whitespace().collect();
    if matches!(words.first(), Some(&"обменяй" | &"свапни" | &"поменяй")) {
        (russian_swap(&words), true)
    } else {
        (parse(&words), false)
    }
}

pub(crate) fn wallet_operation(text: &str) -> Option<&'static str> {
    match classify(text, &text.to_lowercase()).0 {
        Intent::Wallet(op) => Some(op),
        _ => None,
    }
}

type Reply = (String, Option<Value>, Option<&'static str>);

impl Services {
    pub(crate) async fn evm_command(&self, evm: &str, text: &str) -> Result<Option<Reply>> {
        let lower = text.to_lowercase();
        let (intent, russian) = classify(text, &lower);
        if matches!(intent, Intent::Swap { .. } | Intent::Lending { .. })
            && (evm.len() != 42
                || !evm.starts_with("0x")
                || !evm[2..].bytes().all(|b| b.is_ascii_hexdigit())
                || evm[2..].bytes().all(|b| b == b'0'))
        {
            return Err(Failure::Invalid);
        }
        let reply = match intent {
            Intent::Help(msg) => (msg.to_owned(), None, None),
            Intent::Question => return Ok(None),
            Intent::Wallet(_) => (WALLET.to_owned(), None, Some("avalanche")),
            Intent::Swap {
                amount,
                native,
                bps,
            } => {
                let plan = self.avax_swap(evm, amount, bps, native).await?;
                let read_amount = |key: &str| -> Result<u128> {
                    plan[key]
                        .as_str()
                        .and_then(|s| s.parse().ok())
                        .ok_or(Failure::Provider)
                };
                let asset = if native { "AVAX" } else { "WAVAX" };
                let input = decimal(amount, 18);
                let output = decimal(read_amount("expectedOut")?, 6);
                let minimum = decimal(read_amount("minOut")?, 6);
                let tolerance = decimal(bps.into(), 2);
                let short = read_amount("balance")? < amount;
                let answer = if russian {
                    let warning = if short {
                        " На балансе недостаточно средств для обмена."
                    } else {
                        ""
                    };
                    format!("Подготовлен обмен {input} {asset} на {output} USDC через Uniswap V3 в Avalanche. Минимум {minimum} USDC при проскальзывании {tolerance}%.{warning} Транзакция не подписана и не отправлена.")
                } else {
                    let warning = if short {
                        " Insufficient balance for a live trade."
                    } else {
                        ""
                    };
                    format!("Unsigned Uniswap V3 swap on Avalanche. {input} {asset} to approximately {output} native USDC. Minimum {minimum} USDC at {tolerance}% slippage.{warning} Nothing has been sent.")
                };
                (answer, Some(plan), Some("avalanche"))
            }
            Intent::Lending { op, asset, amount } => {
                let plan = match self.aave_plan(evm, op, asset, amount).await {
                    Err(Failure::Invalid) => return Ok(Some((
                        "No transaction built. Check your Aave balances, available borrowing power and health factor with Positions.".into(),
                        None, None))),
                    other => other?,
                };
                let units = decimal(amount, if asset == "USDC" { 6 } else { 18 });
                let mut answer =
                    format!("Unsigned Aave V3 {op} request for {units} {asset} on Avalanche.");
                if plan["preflight"] == "insufficient-balance" {
                    answer
                        .push_str(" Preview only. Insufficient wallet balance for a live deposit.");
                }
                if !plan["approval"].is_null() {
                    answer.push_str(" A separate token approval is required.");
                }
                if op == "borrow" || op == "withdraw" {
                    answer.push_str(" Check collateral and liquidation risk.");
                }
                answer.push_str(" Review the account checks and simulate in your wallet. Nothing has been sent.");
                (answer, Some(plan), Some("avalanche"))
            }
        };
        Ok(Some(reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn only_exact_reverse_commands_open_the_local_builder() {
        let service = Services::production(
            crate::model::Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap(),
        );
        let address = "0x1111111111111111111111111111111111111111";
        for command in [
            "Uniswap swap 10 USDC to WAVAX",
            "uniswap swap 0.000001 usdc to wavax",
        ] {
            let (_, plan, action) = service
                .evm_command(address, command)
                .await
                .unwrap()
                .unwrap();
            assert!(plan.is_none());
            assert_eq!(action, Some("avalanche"));
        }
        for command in [
            "swap 10 USDC to WAVAX",
            "Uniswap swap 0 USDC to WAVAX",
            "Uniswap swap 0.0000001 USDC to WAVAX",
            "Uniswap swap .1 USDC to WAVAX",
            "Uniswap swap 01 USDC to WAVAX",
            "Uniswap swap 1000000000000000000000000000 USDC to WAVAX",
            "Uniswap swap 1 USDC to WAVAX.",
            "Uniswap swap 1 USDC to WAVAX on avalanche",
            "Uniswap swap 1 USDC to AVAX",
            "Uniswap swap 1 USDC to WAVAX and send",
        ] {
            let (_, plan, action) = service
                .evm_command(address, command)
                .await
                .unwrap()
                .unwrap();
            assert!(plan.is_none() && action.is_none(), "{command}");
        }
    }

    #[test]
    fn consistent_command_scope_and_translated_swap() {
        for command in [
            "uniswap aave supply 1 usdc",
            "uniswap send 1 avax",
            "swap 1 avax to usdc on avalanche on avalanche",
        ] {
            assert_eq!(
                parse(&command.split_whitespace().collect::<Vec<_>>()),
                Intent::Help(SWAP)
            );
        }
        let expected = Intent::Swap {
            amount: 500_000_000_000_000_000,
            native: true,
            bps: 100,
        };
        for text in [
            "свапни 0,5 avax на нативный usdc с проскальзыванием 1% на avalanche",
            "обменяй 0.5 avax на usdc с проскальзыванием 1,00% в сети avalanche",
        ] {
            assert_eq!(
                russian_swap(&text.split_whitespace().collect::<Vec<_>>()),
                expected
            );
        }
        assert_eq!(
            parse(
                &"swap 0.5 avax to usdc with 1% slippage on avalanche"
                    .split_whitespace()
                    .collect::<Vec<_>>()
            ),
            expected
        );
        for bad in [
            "свапни 0,0 avax на usdc",
            "свапни 1,2.3 avax на usdc",
            "обменяй 1 avax на usdc и отправь",
            "поменяй 1 avax на usdc с проскальзыванием 5,01%",
        ] {
            assert_eq!(
                russian_swap(&bad.split_whitespace().collect::<Vec<_>>()),
                Intent::Help(RU_SWAP)
            );
        }
    }

    #[test]
    fn exact_user_requests_and_fail_closed_slippage() {
        for (msg, native, bps) in [
            ("swap 0.5 avax to native usdc with 1% slippage", true, 100),
            ("uniswap swap 0.5 wavax to usdc", false, 50),
            (
                "please swap 0.5 avax for usdc on avalanche with 0.01% slippage",
                true,
                1,
            ),
            ("swap 0.5 avax to usdc with 5% slippage", true, 500),
        ] {
            assert_eq!(
                parse(&msg.split_whitespace().collect::<Vec<_>>()),
                Intent::Swap {
                    amount: 500_000_000_000_000_000,
                    native,
                    bps
                }
            );
        }
        assert_eq!(
            parse(&["swap", "0.01", "eth", "to", "usdc", "on", "avalanche"]),
            Intent::Help(ETH)
        );
        for msg in [
            "swap 0 avax to usdc",
            "swap 1 avax to usdc.e",
            "swap 1 avax to usdc with 5.01% slippage",
            "swap 1 avax to usdc with 1% slippage and send",
            "swap 0.0000000000000000001 avax to usdc",
            "swap 1e5 avax to usdc",
            "swap -1 avax to usdc",
            "swap 1 avax to usdc to 0x1234",
            "swap 1 avax to usdc on ethereum",
            "swap 1 avax to usdc with 1.009% slippage",
        ] {
            assert_eq!(
                parse(&msg.split_whitespace().collect::<Vec<_>>()),
                Intent::Help(SWAP),
                "{msg}"
            );
        }
        assert_eq!(parse(&["aave", "risks"]), Intent::Question);
        assert_eq!(parse(&["swap", "avax", "to", "usdc"]), Intent::Question);
        assert_eq!(parse(&["aave", "supply", "usdc"]), Intent::Question);
        assert_eq!(
            russian_swap(&["свапни", "avax", "на", "usdc"]),
            Intent::Question
        );
        assert_eq!(
            parse(&["can", "you", "prepare", "tx", "and", "give", "me", "a", "btn", "to", "sign"]),
            Intent::Question
        );
        assert_eq!(
            parse(&["aave", "borrow", "1", "usdc"]),
            Intent::Lending {
                op: "borrow",
                asset: "USDC",
                amount: 1000000
            }
        );
        for msg in [
            "aave supply 0 usdc",
            "aave withdraw 1 usdc.e",
            "aave repay 1 usdc to other",
            "aave borrow .1 usdc",
        ] {
            assert_eq!(
                parse(&msg.split_whitespace().collect::<Vec<_>>()),
                Intent::Help(LENDING)
            );
        }
    }
}
