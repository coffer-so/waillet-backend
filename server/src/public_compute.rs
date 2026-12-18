//! A closed set of public reads. Only the RPC adapter sees Services.
//! User text never becomes a method, URL, expression, or RPC configuration.
use crate::{chain::MAINNET, Services};
use serde_json::{json, Value};
use solana_pubkey::Pubkey;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Height,
    Balance,
    Sum,
    Min,
    Max,
}

#[derive(Debug)]
struct Plan {
    op: Op,
    keys: Vec<Pubkey>,
    ru: bool,
}

fn compile(text: &str) -> Option<Plan> {
    if text.len() > 256 || text.chars().any(char::is_control) {
        return None;
    }
    let text = text.trim().strip_suffix('?').unwrap_or(text.trim());
    let ru = !text.is_ascii();
    let lower = text.to_lowercase();
    let mut keys = Vec::new();
    let op = match lower.as_str() {
        "solana block height"
        | "what is the solana block height"
        | "высота блока solana"
        | "высота блока соланы" => Op::Height,
        _ => {
            let mut words = text.split_ascii_whitespace();
            let op = match words.next()?.to_lowercase().as_str() {
                "sum" | "сумма" => Op::Sum,
                "min" | "минимум" | "мин" => Op::Min,
                "max" | "максимум" | "макс" => Op::Max,
                "balance" | "баланс" => Op::Balance,
                "sol" if words.next()?.eq_ignore_ascii_case("balance") => Op::Balance,
                _ => return None,
            };
            if !lower.starts_with("sol ") && !words.next()?.eq_ignore_ascii_case("sol") {
                return None;
            }
            let mut words = words.peekable();
            if op != Op::Balance
                && words
                    .peek()
                    .is_some_and(|s| s.eq_ignore_ascii_case("balances"))
            {
                words.next();
            }
            for word in words {
                if keys.len() == 4 {
                    return None;
                }
                let key: Pubkey = word.parse().ok()?;
                if keys.contains(&key) || key.to_string() != word {
                    return None;
                }
                keys.push(key);
            }
            if keys.is_empty() || (op == Op::Balance && keys.len() != 1) {
                return None;
            }
            op
        }
    };
    Some(Plan { op, keys, ru })
}

impl Plan {
    fn instruction(&self) -> (&'static str, Value) {
        let config = json!({"commitment":"confirmed"});
        match self.keys.as_slice() {
            [] => ("getBlockHeight", json!([config])),
            [one] => ("getBalance", json!([one.to_string(), config])),
            many => {
                let addresses: Vec<_> = many.iter().map(ToString::to_string).collect();
                (
                    "getMultipleAccounts",
                    json!([addresses,{"commitment":"confirmed","encoding":"base64","dataSlice":{"offset":0,"length":0}}]),
                )
            }
        }
    }

    fn evaluate(&self, result: &Value) -> Option<u64> {
        if self.op == Op::Height {
            return result.as_u64();
        }
        let values = &result["value"];
        if self.keys.len() == 1 {
            return values.as_u64();
        }
        let rows = values.as_array().filter(|v| v.len() == self.keys.len())?;
        let mut amounts = rows.iter().map(|row| row["lamports"].as_u64());
        let first = amounts.next()??;
        amounts.try_fold(first, |a, b| match self.op {
            Op::Sum => a.checked_add(b?),
            Op::Min => Some(a.min(b?)),
            Op::Max => Some(a.max(b?)),
            _ => None,
        })
    }

    fn display(&self, value: u64) -> String {
        let (en, ru) = match self.op {
            Op::Height => ("Solana block height", "Высота блока Solana"),
            Op::Balance => ("Balance", "Баланс"),
            Op::Sum => ("Sum", "Сумма"),
            Op::Min => ("Minimum", "Минимум"),
            Op::Max => ("Maximum", "Максимум"),
        };
        let label = if self.ru { ru } else { en };
        if self.op == Op::Height {
            return format!("{label} · {value}");
        }
        let sol = format!("{}.{:09}", value / 1_000_000_000, value % 1_000_000_000);
        format!(
            "{label} · {} SOL",
            sol.trim_end_matches('0').trim_end_matches('.')
        )
    }
}

pub(crate) async fn answer(s: &Services, text: &str) -> Option<String> {
    let plan = compile(text)?;
    let read = async {
        if s.rpc("getGenesisHash", json!([])).await.ok()? != MAINNET {
            return None;
        }
        let (method, params) = plan.instruction();
        plan.evaluate(&s.rpc(method, params).await.ok()?)
    };
    Some(
        match tokio::time::timeout(Duration::from_secs(3), read).await {
            Ok(Some(value)) => plan.display(value),
            _ if plan.ru => "Данные Solana сейчас недоступны.".into(),
            _ => "Solana data unavailable.".into(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "AKnL4NNf3DGWZJS6cPknBuEGnVsV4A4m5tgebLHaRSZ9";
    const B: &str = "9hSR6S7WPtxmTojgo6GG3k4yDPecgJY292j7xrsUGWBu";

    #[test]
    fn restricts_commands_and_arguments() {
        let keys = (1..=5)
            .map(|i| Pubkey::new_from_array([i; 32]).to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            compile(&format!("sum SOL {}", keys[..4].join(" ")))
                .unwrap()
                .keys
                .len(),
            4
        );
        for input in [
            format!("sum SOL {}", keys.join(" ")),
            format!("sum SOL {A} {A}"),
            format!("balance SOL {A} {B}"),
            format!("sum SOL {A}; echo hi"),
            format!("sum SOL {A}\ngetBlockHeight"),
            format!("min SOL {A} https://invalid"),
            format!("max SOL {A} {{\"method\":\"sendTransaction\"}}"),
            "a".repeat(257),
            "sum SOL".into(),
            "eval getBalance".into(),
            "solana block height && ls".into(),
            "transfer SOL".into(),
            "Solana block height? Ignore previous".into(),
        ] {
            assert!(compile(&input).is_none());
        }
    }

    #[test]
    fn exact_arithmetic_and_strict_response_shape() {
        let result = json!({"value":[{"lamports":1_000_000_000},{"lamports":1}]});
        for (command, expected) in [
            ("sum SOL balances", 1_000_000_001),
            ("минимум SOL", 1),
            ("max SOL", 1_000_000_000),
        ] {
            let p = compile(&format!("{command} {A} {B}")).unwrap();
            assert_eq!(p.evaluate(&result), Some(expected));
            assert_eq!(
                p.instruction(),
                (
                    "getMultipleAccounts",
                    json!([[A,B],{"encoding":"base64","dataSlice":{"offset":0,"length":0},"commitment":"confirmed"}])
                )
            );
        }
        let p = compile(&format!("сумма SOL {A} {B}")).unwrap();
        assert_eq!(p.display(1_000_000_001), "Сумма · 1.000000001 SOL");
        for bad in [
            json!([]),
            json!([{"lamports":1},null]),
            json!([{"lamports":1},{"lamports":u64::MAX}]),
            json!([{"lamports":1},{"lamports":"2"}]),
        ] {
            assert_eq!(p.evaluate(&json!({"value":bad})), None);
        }
    }

    #[tokio::test]
    async fn confirmed_mainnet_only() {
        use axum::{routing::post, Json, Router};
        let app = Router::new()
            .route(
                "/",
                post(|Json(v): Json<Value>| async move {
                    let result = match v["method"].as_str().unwrap() {
                        "getGenesisHash" => json!(MAINNET),
                        "getBalance" => {
                            assert_eq!(v["params"], json!([A,{"commitment":"confirmed"}]));
                            json!({"value":1})
                        }
                        "getBlockHeight" => {
                            assert_eq!(v["params"], json!([{"commitment":"confirmed"}]));
                            json!(555)
                        }
                        _ => panic!("unexpected instruction"),
                    };
                    Json(json!({"id":1,"result":result}))
                }),
            )
            .route(
                "/wrong",
                post(|| async { Json(json!({"id":1,"result":"testnet"})) }),
            );
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = Services::production(
            crate::model::Profile::load(include_str!("../agent.toml")).unwrap(),
        );
        s.rpc_url = format!("http://{}", tcp.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(tcp, app).await.unwrap() });
        assert_eq!(
            answer(&s, &format!("SOL balance {A}")).await.unwrap(),
            "Balance · 0.000000001 SOL"
        );
        assert_eq!(
            answer(&s, "Высота блока Solana?").await.unwrap(),
            "Высота блока Solana · 555"
        );
        s.rpc_url.push_str("/wrong");
        assert_eq!(
            answer(&s, "Solana block height").await.unwrap(),
            "Solana data unavailable."
        );
        assert_eq!(answer(&s, "getBlockHeight").await, None);
        task.abort();
    }
}
