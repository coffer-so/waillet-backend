//! Deterministic answers to Kamino Lend / Jupiter Lend / Aave lending APY
//! questions (English and Russian) from the validated, cached public yields
//! feed. No model, no wallet data, no side effects.
use crate::{yields, Services};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

const KAMINO: &str = "Kamino Lend";
const JUPITER: &str = "Jupiter Lend";
const AAVE: &str = "Aave V3";

const RATE_WORDS: &[&str] = &[
    "apy",
    "apr",
    "yield",
    "rate",
    "interest",
    "earn",
    "доходн",
    "ставк",
    "процент",
    "годов",
    "заработ",
    "апи",
];
const LENDING_WORDS: &[&str] = &["lend", "лендинг", "кредитован", "депозит", "supply"];
const TOKENS: &[(&str, &[&str])] = &[
    ("USDC", &["usdc"]),
    ("USDT", &["usdt", "tether"]),
    ("WSOL", &["sol", "сол"]),
    ("JitoSOL", &["jitosol"]),
    ("mSOL", &["msol"]),
    ("WAVAX", &["avax", "авакс"]),
    ("sAVAX", &["savax"]),
    ("BTC.b", &["btc", "биткоин"]),
    ("WETH.e", &["eth", "weth"]),
];

struct Query {
    protocols: Vec<&'static str>,
    symbol: Option<&'static str>,
    russian: bool,
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '.')
        .filter(|w| !w.is_empty())
        .map(|w| w.trim_matches('.').to_string())
        .collect()
}

fn parse(text: &str, evm: bool) -> Option<Query> {
    if text.len() > 500 {
        return None;
    }
    let lower = text.to_lowercase();
    let ws = words(text);
    let has = |stems: &[&str]| ws.iter().any(|w| stems.iter().any(|s| w.starts_with(s)));
    // The public feed only describes deposits. Never quote it as a borrowing rate.
    if !has(RATE_WORDS)
        || has(&[
            "borrow",
            "repay",
            "заем",
            "заём",
            "займ",
            "кредиту",
            "долг",
            "занять",
        ])
    {
        return None;
    }
    // Do not turn a request about an unknown ticker into an unrelated top market.
    for word in text.split(|c: char| !c.is_alphanumeric() && c != '.') {
        let word = word.trim_matches('.');
        if word.len() >= 2
            && word
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            && word.bytes().any(|c| c.is_ascii_uppercase())
            && !matches!(
                word,
                "APY"
                    | "APR"
                    | "TVL"
                    | "USD"
                    | "KAMINO"
                    | "AAVE"
                    | "JUP"
                    | "JUPITER"
                    | "LEND"
                    | "SOLANA"
                    | "AVALANCHE"
                    | "V3"
                    | "ON"
                    | "FOR"
                    | "IN"
                    | "AND"
                    | "VS"
                    | "TOP"
            )
            && !TOKENS
                .iter()
                .any(|(_, aliases)| aliases.iter().any(|a| a.eq_ignore_ascii_case(word)))
        {
            return None;
        }
    }
    let mut protocols = Vec::new();
    if has(&["kamino", "камино"]) {
        protocols.push(KAMINO);
    }
    if has(&["jupiter", "jup", "юпитер", "джупитер"]) {
        protocols.push(JUPITER);
    }
    if has(&["aave", "ааве", "аав"]) {
        protocols.push(AAVE);
    }
    if protocols.is_empty() {
        if !has(LENDING_WORDS) {
            return None;
        }
        protocols = if evm {
            vec![AAVE]
        } else {
            vec![KAMINO, JUPITER]
        };
    }
    // Exact word match: "sol" must not match "jitosol"/"msol", nor "solana".
    let mentioned: Vec<_> = TOKENS
        .iter()
        .filter(|(_, aliases)| ws.iter().any(|w| aliases.contains(&w.as_str())))
        .map(|(s, _)| *s)
        .collect();
    let symbol = match mentioned.as_slice() {
        [] => None,
        [one] => Some(*one),
        _ => return None,
    };
    let russian = lower.chars().any(|c| ('а'..='я').contains(&c) || c == 'ё');
    Some(Query {
        protocols,
        symbol,
        russian,
    })
}

fn usd(v: f64) -> String {
    if v >= 1e9 {
        format!("${:.1}B", v / 1e9)
    } else if v >= 1e6 {
        format!("${:.1}M", v / 1e6)
    } else {
        format!("${:.0}K", v / 1e3)
    }
}

fn age(as_of: u64, now: u64, russian: bool) -> String {
    let mins = now.saturating_sub(as_of) / 60;
    match (mins, russian) {
        (0, false) => "just now".into(),
        (0, true) => "только что".into(),
        (m, false) => format!("{m} min ago"),
        (m, true) => format!("{m} мин назад"),
    }
}

fn render(q: &Query, feed: &Value, now: u64) -> Option<String> {
    let items = feed["items"].as_array()?;
    let as_of = feed["asOf"].as_u64();
    let names = q.protocols.join(" / ");
    let (Some(as_of), false) = (as_of, items.is_empty()) else {
        return Some(if q.russian {
            format!("Нет проверенных данных по ставкам {names} сейчас.")
        } else {
            format!("No validated {names} lending rates available right now.")
        });
    };
    let mut lines: Vec<String> = items
        .iter()
        .filter(|i| {
            i["protocol"]
                .as_str()
                .is_some_and(|p| q.protocols.contains(&p))
                && q.symbol.is_none_or(|s| i["symbol"] == s)
        })
        .take(3)
        .filter_map(|i| {
            let tvl = usd(i["tvlUsd"].as_f64()?);
            Some(format!(
                "{} {}: {:.2}% APY, TVL {}",
                i["protocol"].as_str()?,
                i["symbol"].as_str()?,
                i["apyPct"].as_f64()?,
                tvl
            ))
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    let src = if q.russian {
        format!(
            "Источник: DefiLlama, {}; ставки плавающие.",
            age(as_of, now, true)
        )
    } else {
        format!(
            "Source: DefiLlama, {}; rates are variable.",
            age(as_of, now, false)
        )
    };
    lines.push(src);
    Some(lines.join("\n"))
}

pub(crate) async fn answer(s: &Services, text: &str, evm: bool) -> Option<String> {
    let q = parse(text, evm)?;
    let feed = yields::lending(s, &q.protocols, q.symbol).await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    render(&q, &feed, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feed() -> Value {
        json!({"type":"lending","source":"defillama","asOf":1_000,"items":[
            {"protocol":"Kamino Lend","symbol":"USDC","apyPct":5.123,"tvlUsd":12_300_000.0},
            {"protocol":"Jupiter Lend","symbol":"USDC","apyPct":6.0,"tvlUsd":800_000.0},
            {"protocol":"Raydium","symbol":"USDC","apyPct":90.0,"tvlUsd":1e9},
        ]})
    }

    #[test]
    fn parses_english_and_russian_protocol_questions() {
        let q = parse("What's the Kamino USDC APY vs Jupiter?", false).unwrap();
        assert_eq!(q.protocols, [KAMINO, JUPITER]);
        assert_eq!(q.symbol, Some("USDC"));
        assert!(!q.russian);
        let q = parse("Какая ставка на Ааве для USDT?", true).unwrap();
        assert_eq!(
            (q.protocols, q.symbol, q.russian),
            (vec![AAVE], Some("USDT"), true)
        );
        let q = parse("best lending yield?", true).unwrap();
        assert_eq!(q.protocols, [AAVE]);
        assert_eq!(
            parse("jitosol apy on kamino", false).unwrap().symbol,
            Some("JitoSOL")
        );
    }

    #[test]
    fn ignores_unrelated_or_ambiguous_questions() {
        assert!(parse("What is Kamino?", false).is_none());
        assert!(parse("swap SOL to USDC", false).is_none());
        assert!(parse("raydium pool apy", false).is_none());
        assert!(parse("kamino apy for usdc and usdt", false).is_none());
        assert!(parse(&"kamino apy ".repeat(100), false).is_none());
    }

    #[test]
    fn renders_only_requested_protocol_and_token_with_source_age() {
        let q = parse("kamino vs jupiter usdc apy", false).unwrap();
        let out = render(&q, &feed(), 1_000 + 300).unwrap();
        assert_eq!(
            out,
            "Kamino Lend USDC: 5.12% APY, TVL $12.3M\n\
             Jupiter Lend USDC: 6.00% APY, TVL $800K\n\
             Source: DefiLlama, 5 min ago; rates are variable."
        );
        assert!(!out.contains("Raydium"));
        let q = parse("ставка kamino usdt", false).unwrap();
        assert!(render(&q, &feed(), 1_000).is_none());
        let q = parse("доходность камино", false).unwrap();
        assert!(render(&q, &feed(), 1_010).unwrap().contains("только что"));
    }

    #[test]
    fn unavailable_feed_says_so_without_numbers() {
        let q = parse("aave apy", true).unwrap();
        let out = render(&q, &json!({"asOf":null,"items":[]}), 0).unwrap();
        assert_eq!(
            out,
            "No validated Aave V3 lending rates available right now."
        );
    }

    #[tokio::test]
    async fn answer_uses_feed_without_network_in_tests() {
        use crate::model::Profile;
        let s = Services::production(Profile::load(include_str!("../agent.toml")).unwrap());
        let out = answer(&s, "Kamino APY?", false).await.unwrap();
        assert!(out.starts_with("No validated Kamino Lend"));
        assert!(answer(&s, "hello", false).await.is_none());
    }
}
