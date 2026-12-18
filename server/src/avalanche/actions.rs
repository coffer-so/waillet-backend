//! Wallet requests are compiled into typed reads and unsigned adapter calls.
//! The wallet independently matches the user's text and rebuilds the calldata.
mod intent;
mod planner;
use super::decimal;
use crate::{Failure, Result, Services};
use intent::{Intent, Size};
use serde_json::{json, Value};

pub(crate) struct Outcome {
    pub answer: String,
    pub plan: Option<Value>,
    pub dashboard: bool,
}

impl Outcome {
    fn text(answer: String, dashboard: bool) -> Self {
        Self {
            answer,
            plan: None,
            dashboard,
        }
    }
}

fn human(v: &Value, digits: usize) -> Option<String> {
    Some(decimal(v.as_str()?.parse().ok()?, digits))
}

fn deposits(data: &Value) -> Value {
    let mut out = json!({});
    for (symbol, digits) in [("USDC", 6), ("WAVAX", 18)] {
        let r = &data["aaveReserves"][symbol];
        out[symbol] = json!({"supplied":human(&r["supplied"],digits),"borrowed":human(&r["borrowed"],digits)});
    }
    out
}

pub(crate) fn for_model(context: &mut Value) {
    if let Some(d) = context.get_mut("avalanche").and_then(Value::as_object_mut) {
        let raw = d.remove("aaveReserves").unwrap_or(Value::Null);
        d.insert(
            "myAaveTokenUnits".into(),
            deposits(&json!({"aaveReserves":raw})),
        );
    }
}

fn positions(data: &Value, ru: bool) -> String {
    let d = deposits(data);
    let mut lines = vec![];
    for asset in ["USDC", "WAVAX"] {
        let row = &d[asset];
        let (Some(s), Some(b)) = (row["supplied"].as_str(), row["borrowed"].as_str()) else {
            lines.push(if ru {
                format!("{asset} · данные недоступны")
            } else {
                format!("{asset} · data unavailable")
            });
            continue;
        };
        let receipt = if s == "0" {
            String::new()
        } else {
            format!(" (aAva{asset})")
        };
        lines.push(if ru {
            format!("{asset} · внесено {s}{receipt}, долг {b}")
        } else {
            format!("{asset} · supplied {s}{receipt}, borrowed {b}")
        });
    }
    if let Some(hf) = data["aave"]["healthFactor"].as_str() {
        lines.push(if ru {
            format!("Коэффициент здоровья {hf}")
        } else {
            format!("Health factor {hf}")
        });
    }
    format!("Aave V3 · Avalanche\n{}", lines.join("\n"))
}

fn position_question(words: &[&str]) -> bool {
    words
        .iter()
        .any(|w| matches!(*w, "aave" | "ааве" | "aavausdc" | "aavawavax"))
        && words.iter().any(|w| {
            matches!(
                *w,
                "position"
                    | "positions"
                    | "balance"
                    | "balances"
                    | "deposit"
                    | "deposits"
                    | "debt"
                    | "supplied"
                    | "much"
                    | "баланс"
                    | "позиции"
                    | "позиция"
                    | "депозит"
                    | "депозиты"
                    | "внесено"
                    | "сколько"
                    | "долг"
                    | "вложено"
            )
        })
        && words.iter().all(|w| {
            matches!(
                *w,
                "aave"
                    | "ааве"
                    | "aavausdc"
                    | "aavawavax"
                    | "v3"
                    | "usdc"
                    | "wavax"
                    | "avalanche"
                    | "what"
                    | "whats"
                    | "what's"
                    | "what’s"
                    | "show"
                    | "me"
                    | "please"
                    | "is"
                    | "are"
                    | "my"
                    | "i"
                    | "on"
                    | "do"
                    | "have"
                    | "in"
                    | "at"
                    | "how"
                    | "much"
                    | "position"
                    | "positions"
                    | "balance"
                    | "balances"
                    | "deposit"
                    | "deposits"
                    | "debt"
                    | "supplied"
                    | "покажи"
                    | "какая"
                    | "какой"
                    | "моя"
                    | "мои"
                    | "мой"
                    | "у"
                    | "меня"
                    | "в"
                    | "на"
                    | "по"
                    | "баланс"
                    | "позиции"
                    | "позиция"
                    | "депозит"
                    | "депозиты"
                    | "внесено"
                    | "сколько"
                    | "долг"
                    | "вложено"
            )
        })
}

fn summary(plan: &Value, ru: bool) -> Result<String> {
    let field = |key: &str| plan[key].as_str().ok_or(Failure::Provider);
    if plan["kind"] == "avalanche-swap" {
        let output = field("tokenOut")?;
        let digits = match output {
            "USDC" | "USDT" => 6,
            "WETH.e" => 18,
            "BTC.b" => 8,
            _ => return Err(Failure::Provider),
        };
        let val = |k: &str, d| human(&plan[k], d).ok_or(Failure::Provider);
        let input = val("amountIn", 18)?;
        let expected = val("expectedOut", digits)?;
        let minimum = val("minOut", digits)?;
        let note = match (field("preflight")?, ru) {
            ("gas-estimated", _) => "",
            ("insufficient-balance", true) => " Недостаточно средств.",
            ("insufficient-balance", false) => " Insufficient balance.",
            ("insufficient-avax-for-gas", true) => " Не хватает AVAX на газ.",
            ("insufficient-avax-for-gas", false) => " Insufficient AVAX for gas.",
            (_, true) => " Только котировка. Не удалось оценить газ.",
            (_, false) => " Quote only. Gas estimate unavailable.",
        };
        let min = if ru { "минимум" } else { "minimum" };
        return Ok(format!(
            "Uniswap V3 · {input} {} → ≈{expected} {output}, {min} {minimum} {output}.{note}",
            field("tokenIn")?
        ));
    }
    let asset = field("asset")?;
    let amount =
        human(&plan["amount"], if asset == "USDC" { 6 } else { 18 }).ok_or(Failure::Provider)?;
    let op = match (field("operation")?, plan["withdrawAll"] == true, ru) {
        ("withdraw", true, true) => "Вывести весь депозит",
        ("withdraw", true, false) => "Withdraw all",
        ("withdraw", _, true) => "Вывести",
        ("supply", _, true) => "Внести",
        ("borrow", _, true) => "Занять",
        ("repay", _, true) => "Погасить",
        ("withdraw", _, false) => "Withdraw",
        ("supply", _, false) => "Supply",
        ("borrow", _, false) => "Borrow",
        ("repay", _, false) => "Repay",
        _ => return Err(Failure::Provider),
    };
    let note = match (field("preflight")?, ru) {
        ("insufficient-balance", true) => " Недостаточно средств.",
        ("insufficient-balance", false) => " Insufficient balance.",
        ("approval-required" | "allowance-reset-required", true) => {
            " Потребуется отдельное разрешение."
        }
        ("approval-required" | "allowance-reset-required", false) => " Separate approval required.",
        _ => "",
    };
    Ok(format!("Aave V3 · {op} · {amount} {asset}.{note}"))
}

impl Services {
    async fn execute_action(&self, evm: &str, command: Intent) -> Result<Value> {
        match command {
            Intent::Lending { op, asset, raw } => {
                self.lending_plan(evm, op, asset, raw, true).await
            }
            Intent::Swap {
                native,
                output,
                size: Size::Exact(raw),
                bps,
            } => self.avax_route(evm, raw, bps, native, output).await,
            Intent::Swap {
                native,
                output,
                size: Size::Share(share),
                bps,
            } => self.avax_share_route(evm, share, bps, native, output).await,
        }
    }

    pub(crate) async fn avax_action(
        &self,
        text: &str,
        history: &crate::auth::History,
        evm: Option<&str>,
        fresh: &mut Value,
    ) -> Result<Option<Outcome>> {
        let Some(evm) = evm else { return Ok(None) };
        let lower = text.trim_end_matches(['.', '!', '?']).to_lowercase();
        let ru = lower.chars().any(|c| ('а'..='я').contains(&c) || c == 'ё');
        let words = lower.split_whitespace().collect::<Vec<_>>();
        let command = intent::parse(text);
        let position = command.is_none() && position_question(&words);
        if command.is_some() || position {
            fresh["suggestions"] = json!([]);
        }
        let data = &fresh["avalanche"];
        if position {
            return Ok(Some(Outcome::text(positions(data, ru), true)));
        }
        if fresh["avalancheActions"] != 1 {
            if matches!(command, Some(Intent::Lending { raw: None, .. })) {
                let update = if ru {
                    "Для вывода всей суммы обнови расширение Waillet."
                } else {
                    "Update the Waillet extension to review a full withdrawal."
                };
                return Ok(Some(Outcome::text(
                    format!("{}\n{update}", positions(data, ru)),
                    true,
                )));
            }
            return Ok(None);
        }
        let Some(command) = command else {
            return self.avax_guidance(text, history, &words, fresh, ru).await;
        };
        let out = match self.execute_action(evm, command).await {
            Ok(plan) => Outcome {
                answer: summary(&plan, ru)?,
                plan: Some(plan),
                dashboard: false,
            },
            Err(Failure::Invalid) => {
                let answer = match command {
                    Intent::Lending {
                        op: "withdraw",
                        asset,
                        ..
                    } if data["aaveReserves"][asset]["supplied"] == "0" => {
                        if ru {
                            format!("На Aave нет депозита в {asset}.")
                        } else {
                            format!("No {asset} supplied on Aave.")
                        }
                    }
                    Intent::Lending { .. } => if ru {
                        "Проверь сумму, доступный депозит и запас обеспечения."
                    } else {
                        "Check the amount, deposit and collateral headroom."
                    }
                    .into(),
                    _ => if ru {
                        "Недостаточно доступных средств для обмена с учётом газа."
                    } else {
                        "Insufficient spendable balance after the gas reserve."
                    }
                    .into(),
                };
                Outcome::text(answer, true)
            }
            Err(Failure::Provider | Failure::Timeout) => {
                let reason = match (command, ru) {
                    (Intent::Lending { .. }, true) => {
                        "Не удалось подтвердить данные Aave. Попробуй ещё раз."
                    }
                    (Intent::Lending { .. }, false) => {
                        "Aave verification unavailable. Please retry."
                    }
                    (_, true) => "Для этой пары нет проверенной котировки. Попробуй ещё раз.",
                    (_, false) => "No verified quote for this pair right now. Please retry.",
                };
                Outcome::text(reason.into(), false)
            }
            Err(e) => return Err(e),
        };
        Ok(Some(out))
    }
}
