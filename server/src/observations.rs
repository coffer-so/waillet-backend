//! Render observations from validated fields. A language model does not format
//! pool IDs, prices, fees, dates or yields and cannot add a transaction control.
use crate::{market_facts, Services};
use serde_json::{json, Value};

pub(crate) async fn pools(s: &Services, text: &str, public: bool) -> Value {
    let q = text.to_lowercase();
    if public
        && ["meteora", "метеор", "dlmm"]
            .iter()
            .any(|name| q.contains(name))
        && !["coffer", "кофер", "коффер"]
            .iter()
            .any(|name| q.contains(name))
    {
        return Value::Null;
    }
    market_facts::metrics(s, text).await
}

pub(crate) fn scope(data: &Value) -> Value {
    if data.is_null() {
        return Value::Null;
    }
    json!({"example":data["example"],"cofferScope":data["coffer"]["scope"],
        "meteoraDlmm":data["meteoraDlmm"].is_object(),"source":"Coffer MCP / Meteora DLMM API"})
}

fn row(title: &str, v: &Value, ru: bool) -> Option<String> {
    let id = v["address"].as_str()?;
    let assets = v["assets"].as_array()?;
    let pair = assets
        .iter()
        .map(|r| r["symbol"].as_str().unwrap_or("?"))
        .collect::<Vec<_>>()
        .join("/");
    let mut parts = vec![format!("{title} {pair} ({id})")];
    let volume = if ru { "объём 24ч" } else { "vol 24h" };
    let fees = if ru {
        "комиссии 24ч"
    } else {
        "fees 24h"
    };
    for (field, key) in [
        ("tvlUsd", "TVL"),
        ("volume24hUsd", volume),
        ("fees24hUsd", fees),
    ] {
        if let Some(n) = v[field].as_f64() {
            parts.push(format!("{key} ${n:.2}"));
        }
    }
    let base = if ru {
        "базовая комиссия"
    } else {
        "base fee"
    };
    let swap = if ru { "своп" } else { "swap fee" };
    let dynamic = if ru {
        "динамическая комиссия"
    } else {
        "dynamic fee"
    };
    for (field, key) in [
        ("swapFeePct", swap),
        ("baseFeePct", base),
        ("dynamicFeePct", dynamic),
        ("apy24hPct", "APY 24h"),
        ("apy7dPct", "APY 7d"),
    ] {
        if let Some(n) = v[field].as_f64() {
            parts.push(format!("{key} {n}%"));
        }
    }
    Some(parts.join(", "))
}

pub(crate) fn with_metrics(question: &str, answer: &str, facts: &Value, max: usize) -> String {
    let Some(stamp) = facts["sampledAtUtc"].as_str() else {
        return answer.to_owned();
    };
    let ru = question
        .chars()
        .any(|c| matches!(c,'а'..='я'|'А'..='Я'|'ё'|'Ё'));
    let mut parts = vec![stamp.to_owned()];
    if facts["example"] == true {
        parts.push(if ru { "Пример" } else { "Example" }.into());
    }
    for (title, v) in [
        ("Coffer", &facts["coffer"]),
        ("Meteora DLMM", &facts["meteoraDlmm"]),
    ] {
        if let Some(data) = row(title, v, ru) {
            parts.push(data);
        }
    }
    let data = parts.join(" · ");
    let answer = answer.trim();
    // Never combine invented market numbers with a verified set of measurements.
    if !answer
        .chars()
        .any(|c| c.is_ascii_digit() || matches!(c, '%' | '$'))
        && answer.chars().count() + 1 + data.chars().count() <= max
    {
        return format!("{answer} {data}");
    }
    if data.contains("Coffer") {
        data
    } else if ru {
        format!("Данные Coffer недоступны. {data}")
    } else {
        format!("Coffer data unavailable. {data}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sample_is_pinned_and_numeric_model_claims_never_replace_it() {
        let pool = json!({"address":"example","tvlUsd":777.25,"volume24hUsd":30,"assets":[{"symbol":"SOL"},{"symbol":"USDC"}],"swapFeePct":0.1});
        let facts = json!({"sampledAtUtc":"23:30 GMT","example":true,"coffer":pool});
        let text = with_metrics("Сравни", "Coffer APY 890%", &facts, 800);
        assert!(
            text.contains("Coffer SOL/USDC (example)")
                && text.contains("объём 24ч")
                && text.contains("777.25")
                && !text.contains("890")
        );
        assert!(with_metrics("Compare", "Risk varies.", &facts, 800).starts_with("Risk varies."));
        assert_eq!(with_metrics("Hi", "Message", &Value::Null, 800), "Message");
        assert!(scope(&Value::Null).is_null());
        assert_eq!(scope(&facts)["example"], true);
        let facts = json!({"sampledAtUtc":"23:30 GMT","meteoraDlmm":pool});
        assert!(with_metrics("Coffer", "80%", &facts, 800).starts_with("Coffer data unavailable"));
    }
}
