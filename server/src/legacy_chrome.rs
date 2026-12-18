//! The unversioned Chrome client sends every non-null plan to its Solana
//! decoder. It can build Aave USDC supply/withdraw locally from the user's
//! exact command. Never use the presentation hint for identity or admission.
use super::cards::Turn;
use axum::http::{header, HeaderMap};

pub(super) fn requested(headers: &HeaderMap) -> bool {
    // The local API also accepts direct browser requests without Nginx.
    headers
        .get("x-waillet-client")
        .is_some_and(|v| v == "chrome")
        || headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("chrome-extension://"))
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|c| matches!(c, b'a'..=b'p')))
}

pub(super) fn adapt(text: &str, turn: &mut Turn) {
    let Some(plan) = turn.plan.take() else {
        return;
    };
    let command = text.to_ascii_lowercase();
    let words: Vec<_> = command.split_whitespace().collect();
    // The full parser already checked the exact amount, network and token.
    // The extension accepts only the following narrower form.
    if matches!(words.as_slice(), ["aave", "supply" | "withdraw", _, "usdc"])
        && plan["kind"] == "avalanche-aave"
        && plan["asset"] == "USDC"
        && plan["operation"] == words[1]
        && matches!(
            plan["preflight"].as_str(),
            Some(
                "balance-and-allowance-checked" | "approval-required" | "balance-and-risk-checked"
            )
        )
    {
        return;
    }
    turn.action = None;
    if text
        .chars()
        .any(|c| matches!(c, 'а'..='я'|'А'..='Я'|'ё'|'Ё'))
    {
        turn.answer
            .push_str(" В этой версии расширения доступен только просмотр.");
    } else {
        turn.answer
            .push_str(" Preview only in this version of the extension.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn direct_extension_origin_is_a_display_hint() {
        let mut headers = HeaderMap::new();
        assert!(!requested(&headers));
        let origin = format!("chrome-extension://{}", "a".repeat(32));
        headers.insert(
            header::ORIGIN,
            format!("{origin}.example.org").parse().unwrap(),
        );
        assert!(!requested(&headers));
        headers.insert(header::ORIGIN, origin.parse().unwrap());
        assert!(requested(&headers));
    }

    #[test]
    fn only_supported_funded_commands_keep_the_local_handoff() {
        for (text, preflight, handoff) in [
            ("AAVE  supply 1 USDC", "approval-required", true),
            ("Aave supply 1 USDC", "balance-and-allowance-checked", true),
            ("Aave supply 1 USDC", "insufficient-balance", false),
            ("Aave supply 1 USDC", "allowance-reset-required", false),
            ("Aave supply 1 WAVAX", "approval-required", false),
            ("Aave supply 1 USDC?", "approval-required", false),
            ("Aave borrow 1 USDC", "approval-required", false),
            ("Aave withdraw 1 USDC", "balance-and-risk-checked", true),
            ("Обменяй 1 AVAX на USDC", "gas-estimated", false),
        ] {
            let mut turn = Turn {
                answer: "Result.".into(),
                plan: Some(json!({"kind":"avalanche-aave", "preflight":preflight,
                    "asset":"USDC", "operation":if text.contains("withdraw") {"withdraw"} else {"supply"}})),
                action: Some("avalanche"),
                ui: None,
            };
            adapt(text, &mut turn);
            assert!(turn.plan.is_none());
            assert_eq!(turn.action.is_some(), handoff);
            assert_eq!(turn.answer == "Result.", handoff);
        }
    }
}
