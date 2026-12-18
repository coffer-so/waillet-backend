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

fn percentage(n: f64, apy: bool) -> String {
    let (precision, minimum) = if apy { (2, 0.01) } else { (6, 0.000001) };
    if n > 0.0 && n < minimum {
        return format!("<{minimum}%");
    }
    let text = format!("{n:.precision$}");
    format!("{}%", text.trim_end_matches('0').trim_end_matches('.'))
}

fn row(title: &str, v: &Value, ru: bool, compact: bool) -> Option<String> {
    let id = v["address"].as_str()?;
    let assets = v["assets"].as_array().filter(|a| a.len() >= 2)?;
    // Pool-level yield for a basket is never the yield of its two queried assets.
    let scope = match (ru, assets.len()) {
        (true, 2) => "пара".to_owned(),
        (false, 2) => "pair".to_owned(),
        (true, n) => format!("вся корзина из {n} активов"),
        (false, n) => format!("whole basket of {n} assets"),
    };
    let names = assets
        .iter()
        .filter_map(|r| r["symbol"].as_str())
        .collect::<Vec<_>>();
    let mut label = names.join("/");
    let missing = assets.len() - names.len();
    if missing > 0 && !label.is_empty() {
        label.push_str(&format!(" + {missing}"));
    }
    let mut parts = vec![if compact || label.is_empty() {
        format!("{title} ({id}), {scope}")
    } else {
        format!("{title} {label} ({id}), {scope}")
    }];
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
        if let Some(n) = v[field].as_f64().filter(|n| *n >= 0.0) {
            if n > 0.0 && n < 0.01 {
                parts.push(format!("{key} <$0.01"));
            } else {
                parts.push(format!("{key} ${n:.2}"));
            }
        }
    }
    let base = if ru {
        "базовая комиссия"
    } else {
        "base fee"
    };
    let swap = if ru {
        "комиссия за своп"
    } else {
        "swap fee"
    };
    let dynamic = if ru {
        "динамическая комиссия"
    } else {
        "dynamic fee"
    };
    for (field, key) in [
        ("swapFeePct", swap),
        ("baseFeePct", base),
        ("dynamicFeePct", dynamic),
        ("apy24hPct", if ru { "APY 24ч" } else { "APY 24h" }),
        ("apy7dPct", if ru { "APY 7д" } else { "APY 7d" }),
    ] {
        let apy = field.starts_with("apy");
        if apy && v["apyReliable"] == false {
            continue;
        }
        if let Some(n) = v[field].as_f64().filter(|n| *n >= 0.0) {
            parts.push(format!("{key} {}", percentage(n, apy)));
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
    let lower = question.to_lowercase();
    let asked_coffer = ["coffer", "кофер", "коффер"]
        .iter()
        .any(|word| lower.contains(word));
    let answer = answer.trim();
    let report = |compact| {
        let mut parts = vec![];
        if asked_coffer && facts["coffer"].is_null() {
            parts.push(
                if ru {
                    "Данные Coffer недоступны"
                } else {
                    "Coffer data unavailable"
                }
                .to_owned(),
            );
        }
        parts.push(stamp.to_owned());
        if facts["example"] == true {
            parts.push(if ru { "Пример" } else { "Example" }.into());
        }
        for (title, v) in [
            ("Coffer", &facts["coffer"]),
            ("Meteora DLMM", &facts["meteoraDlmm"]),
        ] {
            if let Some(data) = row(title, v, ru, compact) {
                parts.push(data);
            }
        }
        parts.join(" · ")
    };
    // Omit prose first, then optional token labels. Never cut a number or pool ID.
    let mut data = report(false);
    let unlike_pools = facts["meteoraDlmm"].is_object()
        && facts["coffer"]["assets"]
            .as_array()
            .is_some_and(|a| a.len() > 2);
    // Never rank unlike APYs. Only use trusted explanatory copy for this
    // case and retain all complete figures and pool IDs ahead of the copy.
    let answer = if unlike_pools {
        if ru {
            "В Coffer одна LP-позиция охватывает несколько пар. В Meteora DLMM можно выбрать ценовой диапазон для пары. Риски разные, поэтому APY напрямую несопоставимы."
        } else {
            "One Coffer LP position covers multiple pairs. Meteora DLMM lets LPs choose a price range for a pair. The risks differ, so the APYs are not directly comparable."
        }
    } else {
        answer
    };
    if !answer.is_empty()
        && !answer
            .chars()
            .any(|c| c.is_ascii_digit() || matches!(c, '%' | '$'))
        && answer.chars().count() + 1 + data.chars().count() <= max
    {
        return format!("{answer} {data}");
    }
    if data.chars().count() > max {
        data = report(true);
    }
    if data.chars().count() <= max {
        data
    } else {
        String::new()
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

    #[test]
    fn rounded_yields_keep_tiny_values_visible() {
        for (n, result) in [
            (0.0, "0%"),
            (0.00001, "<0.01%"),
            (0.0099, "<0.01%"),
            (0.01, "0.01%"),
            (0.1234, "0.12%"),
            (71.15716114, "71.16%"),
            (1.2, "1.2%"),
            (100.0, "100%"),
        ] {
            assert_eq!(percentage(n, true), result);
        }
        let facts = json!({"sampledAtUtc":"23:30 GMT","meteoraDlmm":{
            "address":"test","assets":[{"symbol":"SOL"},{"symbol":"USDC"}],
            "tvlUsd":100.0,"fees24hUsd":0.001,"baseFeePct":0.04,"dynamicFeePct":0.00000008,
            "apy24hPct":0.00012,"volume24hUsd":-1
        }});
        let text = with_metrics("Meteora fees", "", &facts, 800);
        assert!(text.contains("APY 24h <0.01%"));
        assert!(text.contains("dynamic fee <0.000001%"));
        assert!(text.contains("base fee 0.04%"));
        assert!(text.contains("fees 24h <$0.01"));
        assert!(!text.contains("Coffer") && !text.contains("vol 24h"));
    }

    #[test]
    fn basket_and_pair_scopes_survive_in_both_languages_without_model_claims() {
        let facts = json!({"sampledAtUtc":"Fri, 18 Dec 2026 15:47:06 GMT","example":true,
            "coffer":{"address":"basket-id","assets":[{"symbol":"SOL"},{"symbol":"USDC"},{"symbol":"cbBTC"}],
                "tvlUsd":123.456,"apyReliable":false,"apy7dPct":99.12},
            "meteoraDlmm":{"address":"pair-id","assets":[{"symbol":"SOL"},{"symbol":"USDC"}],
                "apy24hPct":71.1526014793773}
        });
        for (q, scope, pair, apy) in [
            (
                "Сравни",
                "вся корзина из 3 активов",
                "пара",
                "APY 24ч 71.15%",
            ),
            (
                "Compare",
                "whole basket of 3 assets",
                "pair",
                "APY 24h 71.15%",
            ),
        ] {
            for claim in ["", "Coffer is always better.", "APY 999%"] {
                let text = with_metrics(q, claim, &facts, 800);
                assert!(text.contains(&format!("Coffer SOL/USDC/cbBTC (basket-id), {scope}")));
                assert!(text.contains(&format!("Meteora DLMM SOL/USDC (pair-id), {pair}")));
                assert!(text.contains(apy) && text.contains("$123.46"));
                if q == "Сравни" {
                    assert!(text.starts_with("В Coffer одна LP-позиция"));
                    assert!(text.contains("напрямую несопоставимы"));
                } else {
                    assert!(text.starts_with("One Coffer LP position"));
                    assert!(text.contains("not directly comparable"));
                }
                assert!(
                    !text.contains("99.12") && !text.contains("999%") && !text.contains("always")
                );
            }
        }
        let mut pair = facts.clone();
        pair["coffer"]["assets"].as_array_mut().unwrap().pop();
        assert!(
            with_metrics("Сравни", "", &pair, 800).contains("Coffer SOL/USDC (basket-id), пара")
        );
    }

    #[test]
    fn compact_report_preserves_complete_ids_and_skips_oversized_labels() {
        let a = "6NjpZAqu5BHnNf9xMKgesVS6WBGE4ZLT8DvrdsGCjLg5";
        let b = "5rCf1DM8LjKTw4YqhnoLcngyZYeNnQqztScTogYHAS6";
        let assets: Vec<_> = (0..10)
            .map(|i| json!({"symbol":format!("token{i}{}","x".repeat(75))}))
            .collect();
        let facts = json!({"sampledAtUtc":"Fri, 18 Dec 2026 15:47:06 GMT","example":true,
            "coffer":{"address":a,"assets":assets,"tvlUsd":1e15,"apy24hPct":1e6,"apy7dPct":123.4567},
            "meteoraDlmm":{"address":b,"assets":[{"symbol":"SOL"},{"symbol":"USDC"}],"tvlUsd":1e15,
                "fees24hUsd":1e15,"volume24hUsd":1e15,"apy24hPct":1e6,"dynamicFeePct":0.0000001}
        });
        let text = with_metrics("Сравни", &"Большое сообщение ".repeat(100), &facts, 800);
        assert!(text.chars().count() <= 800);
        assert!(text.contains(a) && text.contains(b) && text.contains("вся корзина из 10 активов"));
        assert!(text.contains("APY 7д 123.46%") && !text.contains("token0"));
        assert!(with_metrics("Compare", "", &facts, 20).is_empty());
    }
}
