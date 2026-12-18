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
    Wallet,
    Question,
}

const SWAP: &str = "Use Swap 0.5 AVAX to native USDC with 1% slippage. AVAX and WAVAX are separate inputs. Slippage defaults to 0.5% and cannot exceed 5%.";
const ETH: &str = "ETH is not the native asset on Avalanche. This route accepts AVAX or WAVAX and outputs native USDC. Bridged ETH is unsupported. No transaction was built. To use AVAX, try Swap 0.5 AVAX to native USDC with 1% slippage.";
const LENDING: &str = "Try Aave supply 1 USDC. Supported operations are supply, borrow, repay and withdraw with USDC or WAVAX.";
const HELP: &str = "I can prepare an unsigned Avalanche transaction. Specify the amount and assets, for example Swap 0.5 AVAX to native USDC with 1% slippage. The playground can sign that swap locally with its temporary demo key. It never broadcasts.";
const WALLET: &str =
    "This operation needs the wallet's local builder. No transaction has been prepared here.";

fn fixed(text: &str, decimals: usize) -> Option<u128> {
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
    let words = words.strip_suffix(&["on", "avalanche"]).unwrap_or(words);
    let words = words.strip_prefix(&["uniswap"]).unwrap_or(words);
    match words {
        ["swap", _, "eth" | "weth" | "weth.e", ..] => Help(ETH),
        ["swap", amount, token @ ("avax" | "wavax"), "to" | "for" | "into" | "->", rest @ ..] => {
            let Some(amount) = fixed(amount, 18).filter(|n| *n > 0) else {
                return Help(SWAP);
            };
            let rest = rest.strip_prefix(&["native"]).unwrap_or(rest);
            let Some(rest) = rest.strip_prefix(&["usdc"]) else {
                return Help(SWAP);
            };
            let rest = rest.strip_prefix(&["on", "avalanche"]).unwrap_or(rest);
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
        ["send" | "wrap" | "unwrap" | "lp", ..] => Wallet,
        ["prepare" | "build" | "sign", ..]
            if words
                .iter()
                .any(|w| matches!(*w, "tx" | "transaction" | "transactions" | "swap")) =>
        {
            Help(HELP)
        }
        _ => Question,
    }
}

type Reply = (String, Option<Value>, Option<&'static str>);

impl Services {
    pub(crate) async fn evm_command(&self, evm: &str, text: &str) -> Result<Option<Reply>> {
        let lower = text
            .strip_suffix(['?', '!', '.'])
            .unwrap_or(text)
            .to_ascii_lowercase();
        let words: Vec<_> = lower.split_whitespace().collect();
        let intent = parse(&words);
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
            Intent::Wallet => (WALLET.to_owned(), None, Some("avalanche")),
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
                let mut answer=format!("Unsigned Uniswap V3 swap on Avalanche. {} {asset} to approximately {} native USDC. Minimum {} USDC at {}% slippage.",
                    decimal(amount,18), decimal(read_amount("expectedOut")?,6),decimal(read_amount("minOut")?,6),decimal(bps.into(),2));
                if read_amount("balance")? < amount {
                    answer.push_str(" Insufficient balance for a live trade.");
                }
                answer.push_str(" Nothing has been sent.");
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
        assert_eq!(
            parse(&["can", "you", "prepare", "tx", "and", "give", "me", "a", "btn", "to", "sign"]),
            Intent::Help(HELP)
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
