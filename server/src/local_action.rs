//! An operation hint, never a transaction or consent. Clients must independently
//! parse the original user message, verify its network and simulate locally.
use solana_pubkey::Pubkey;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Action {
    pub family: &'static str,
    pub operation: &'static str,
}

fn positive(s: &str, decimals: usize) -> bool {
    let (a, b) = s.split_once(['.', ',']).unwrap_or((s, ""));
    !a.is_empty()
        && s.len() <= 40
        && !s.ends_with(['.', ','])
        && b.len() <= decimals
        && a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit())
        && s.bytes().any(|c| matches!(c, b'1'..=b'9'))
}

pub(crate) fn parse(text: &str, evm: bool) -> Option<Action> {
    let lower = text.to_lowercase();
    let w: Vec<_> = lower.split_whitespace().collect();
    if evm {
        return match w.as_slice() {
            ["uniswap", "lp", x, "wavax", y, "usdc"] if positive(x, 18) && positive(y, 6) => {
                Some(Action {
                    family: "avalanche",
                    operation: "lp",
                })
            }
            _ => None,
        };
    }
    if crate::swap_intent::coffer_swap(text) {
        return Some(Action {
            family: "coffer",
            operation: "swap",
        });
    }
    let amount = |a: &str, token: &str| positive(a, if token == "usdc" { 6 } else { 9 });
    let valid_pool = || {
        text.split_whitespace()
            .next_back()
            .and_then(|s| s.parse::<Pubkey>().ok())
            .is_some_and(|p| p != Pubkey::default())
    };
    let (family, operation) = match w.as_slice() {
        ["jupiter", "swap", n, input @ ("sol" | "usdc"), "to", out @ ("sol" | "usdc")]
        | ["swap" | "обменяй" | "свапни", n, input @ ("sol" | "usdc"), "to" | "на", out @ ("sol" | "usdc"), "on" | "via" | "through" | "на" | "через", "jupiter" | "юпитер"]
            if input != out && amount(n, input) =>
        {
            ("jupiter", "swap")
        }
        ["kamino", op, n, asset @ ("sol" | "usdc")]
        | [op, n, asset @ ("sol" | "usdc"), "on" | "to" | "from" | "на" | "в" | "из", "kamino" | "камино"]
            if amount(n, asset) =>
        {
            (
                "kamino",
                match *op {
                    "supply" | "внеси" => "supply",
                    "borrow" | "займи" => "borrow",
                    "repay" | "погаси" => "repay",
                    "withdraw" | "выведи" => "withdraw",
                    _ => return None,
                },
            )
        }
        ["coffer", "add", n, token @ ("sol" | "wsol" | "usdc"), "to", _]
            if amount(n, token) && valid_pool() =>
        {
            ("coffer", "add")
        }
        ["coffer", "remove", n, "lp", "from", _] if positive(n, 9) && valid_pool() => {
            ("coffer", "remove")
        }
        ["coffer", "create", sol, "sol", usdc, "usdc"] if positive(sol, 9) && positive(usdc, 6) => {
            ("coffer", "create")
        }
        _ => return None,
    };
    Some(Action { family, operation })
}

impl Action {
    pub fn explanation(self, text: &str) -> String {
        let ru = text
            .chars()
            .any(|c| ('а'..='я').contains(&c.to_lowercase().next().unwrap_or(c)));
        let message = match (self.operation, ru) {
            ("borrow", true) => "Заём создаёт долг. Проверь ставку и риск ликвидации в Kamino.",
            ("borrow", false) => {
                "Borrowing creates debt. Check the Kamino rate and liquidation risk."
            }
            ("withdraw", true) => "Проверь сумму вывода и запас обеспечения в Kamino.",
            ("withdraw", false) => "Check the Kamino withdrawal and remaining collateral.",
            ("add" | "remove" | "lp", true) => {
                "Проверь пул, суммы и минимальный результат в кошельке."
            }
            ("add" | "remove" | "lp", false) => {
                "Check the pool, amounts and minimums in your wallet."
            }
            ("create", _) => "Review the pool configuration and costs before signing.",
            ("swap", true) => "Проверь маршрут обмена и минимум к получению в кошельке.",
            ("swap", false) => "Review the swap route and minimum output in your wallet.",
            (_, true) => "Проверь сумму и рынок Kamino в кошельке.",
            _ => "Review the amount and Kamino market in your wallet.",
        };
        message.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_complete_commands_for_the_active_chain() {
        for (text, family, operation) in [
            ("внеси 0,1 SOL в Kamino", "kamino", "supply"),
            ("займи 1 USDC на Камино", "kamino", "borrow"),
            ("repay 1 USDC on Kamino", "kamino", "repay"),
            ("Kamino withdraw 1 SOL", "kamino", "withdraw"),
            ("свапни 0,2 SOL на USDC через юпитер", "jupiter", "swap"),
            ("Jupiter swap 5 usdc to Sol", "jupiter", "swap"),
            (
                "Coffer add 1 USDC to 6NjpZAqu5BHnNf9xMKgesVS6WBGE4ZLT8DvrdsGCjLg5",
                "coffer",
                "add",
            ),
            (
                "Coffer remove 1 LP from 6NjpZAqu5BHnNf9xMKgesVS6WBGE4ZLT8DvrdsGCjLg5",
                "coffer",
                "remove",
            ),
            ("Coffer create 1 SOL 50 USDC", "coffer", "create"),
            ("Uniswap LP 2 WAVAX 1 USDC", "avalanche", "lp"),
        ] {
            let evm = family == "avalanche";
            assert_eq!(
                parse(text, evm),
                Some(Action { family, operation }),
                "{text}"
            );
            assert!(parse(text, !evm).is_none());
            assert!(parse(&format!("{text} please"), evm).is_none());
        }
        for text in [
            "Kamino borrow 1e4 SOL",
            "Kamino borrow 0 USDC",
            "Kamino supply 0.0000001 USDC",
            "Coffer add 1 SOL to unknown",
            "Jupiter swap 1 SOL to SOL",
            "Swap 1 USDC to SOL on Jupiter?",
            "supply 1 USDC on Kamino and borrow 5 SOL",
        ] {
            assert!(parse(text, false).is_none(), "{text}");
        }
    }
}
