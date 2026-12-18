//! Deterministic Coffer swap command recognition.
//!
//! Must stay equivalent to the extension parser
//! `src/pages/Home/components/Chat/lib/parseCommand.ts`:
//! - `coffer swap <amount> <SYM> to <SYM>` (amount uses `.` only)
//! - `<swap|обменяй|свапни> <amount> <SYM> <to|на> <SYM>
//!    <on|via|through|на|через> <coffer|кофер|коффер>` (amount `.` or `,`)
//!
//! Case-insensitive, whitespace-collapsed, whole-message only. No partial
//! matches. Amount must be positive; symbols are ASCII alphanumeric.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CofferSwap {
    pub amount: String,
    pub token_in: String,
    pub token_out: String,
}

const NL_VERBS: [&str; 3] = ["swap", "обменяй", "свапни"];
const NL_TO: [&str; 2] = ["to", "на"];
const NL_VIA: [&str; 5] = ["on", "via", "through", "на", "через"];
const NL_VENUE: [&str; 3] = ["coffer", "кофер", "коффер"];

fn is_amount(value: &str, allow_comma: bool) -> bool {
    let mut parts = value.splitn(2, |c| c == '.' || (allow_comma && c == ','));
    let int = parts.next().unwrap_or("");
    let frac = parts.next();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(int) && frac.is_none_or(digits) && value.bytes().any(|b| (b'1'..=b'9').contains(&b))
}

fn is_symbol(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn swap(amount: &str, token_in: &str, token_out: &str, allow_comma: bool) -> Option<CofferSwap> {
    (is_amount(amount, allow_comma) && is_symbol(token_in) && is_symbol(token_out)).then(|| {
        CofferSwap {
            amount: amount.replace(',', "."),
            token_in: token_in.to_ascii_uppercase(),
            token_out: token_out.to_ascii_uppercase(),
        }
    })
}

pub(crate) fn parse_coffer_swap(text: &str) -> Option<CofferSwap> {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    match words.as_slice() {
        ["coffer", "swap", amount, token_in, "to", token_out] => {
            swap(amount, token_in, token_out, false)
        }
        [verb, amount, token_in, to, token_out, via, venue]
            if NL_VERBS.contains(verb)
                && NL_TO.contains(to)
                && NL_VIA.contains(via)
                && NL_VENUE.contains(venue) =>
        {
            swap(amount, token_in, token_out, true)
        }
        _ => None,
    }
}

pub(crate) fn coffer_swap(text: &str) -> bool {
    parse_coffer_swap(text).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sol_usdc() -> Option<CofferSwap> {
        Some(CofferSwap {
            amount: "0.1".into(),
            token_in: "SOL".into(),
            token_out: "USDC".into(),
        })
    }

    #[test]
    fn parses_all_aliases() {
        for text in [
            "swap 0.1 SOL to USDC on Coffer",
            "обменяй 0,1 SOL на USDC на Coffer",
            "свапни 0.1 SOL на USDC через кофер",
            "Coffer swap 0.1 SOL to USDC",
            "  ОБМЕНЯЙ  0,1 sol на usdc на КОФЕР ",
        ] {
            assert_eq!(parse_coffer_swap(text), sol_usdc(), "{text}");
            assert!(coffer_swap(text), "{text}");
        }
    }

    #[test]
    fn parses_reverse() {
        assert_eq!(
            parse_coffer_swap("swap 2,5 USDC to SOL via coffer"),
            Some(CofferSwap {
                amount: "2.5".into(),
                token_in: "USDC".into(),
                token_out: "SOL".into(),
            })
        );
    }

    #[test]
    fn rejects_partial() {
        for text in [
            "",
            "swap 0.1 SOL to USDC",
            "swap 0.1 SOL to USDC on Jupiter",
            "please swap 0.1 SOL to USDC on Coffer",
            "swap 0.1 SOL to USDC on Coffer now",
            "swap 0 SOL to USDC on Coffer",
            "swap 0,1,2 SOL to USDC on Coffer",
            "swap all SOL to USDC on Coffer",
            "обменяй 0,1 SOL в USDC на Coffer",
            "coffer swap 0,1 SOL to USDC",
            "swap 0.1 SOL to USDC on Coffer.",
            "swap .1 SOL to USDC on Coffer",
            "swap 1. SOL to USDC on Coffer",
            "swap 0.1 СОЛ to USDC on Coffer",
        ] {
            assert!(!coffer_swap(text), "{text}");
        }
    }
}
