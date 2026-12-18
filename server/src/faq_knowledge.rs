//! Map common FAQ terms to public SDK names. Only the embedded IDL can supply
//! evidence. User text and translations never become retrieved passages.
use crate::agent::knowledge;

// Ordered from specialized to broad topics. General explanations and language
// choice are in the guide, so retrieval need not guess a locale for each user.
const TOPICS: &[(&str, &[&str])] = &[
    (
        "deposit_single_token_planned",
        &[
            "single token",
            "single asset",
            "zap",
            "одним токен",
            "одного токен",
            "un solo token",
            "un seul jeton",
            "单币",
            "単一トークン",
        ],
    ),
    (
        "remove_liquidity",
        &[
            "remove liquidity",
            "withdraw liquidity",
            "redeem lp",
            "вывести ликвид",
            "вывод ликвид",
            "убрать ликвид",
            "снять ликвид",
            "retirar liquidez",
            "quitar liquidez",
            "retirer la liquidité",
            "移除流动性",
            "流動性を引き出",
        ],
    ),
    (
        "add_liquidity",
        &[
            "add liquidity",
            "provide liquidity",
            "добавить ликвид",
            "добавление ликвид",
            "внести ликвид",
            "añadir liquidez",
            "agregar liquidez",
            "aportar liquidez",
            "ajouter de la liquidité",
            "添加流动性",
            "流動性を追加",
        ],
    ),
    (
        "initialize_pool",
        &[
            "create pool",
            "create a pool",
            "pool creation",
            "создать пул",
            "создание пул",
            "создания пул",
            "crear un pool",
            "créer un pool",
            "创建池",
            "プール作成",
        ],
    ),
    (
        "seed_liquidity",
        &[
            "initial deposit",
            "first deposit",
            "seed liquidity",
            "первый депозит",
            "начальная ликвид",
            "начальную ликвид",
            "depósito inicial",
            "premier dépôt",
            "首次存入",
            "初回入金",
        ],
    ),
    (
        "range_manager_update",
        &[
            "range manager",
            "менеджер диапазон",
            "управление диапазон",
            "gestor de rango",
            "gestionnaire de plage",
            "区间管理",
            "レンジ管理",
        ],
    ),
    (
        "propose_pool_action",
        &[
            "timelock",
            "governance",
            "таймлок",
            "задержка админ",
            "gobernanza",
            "gouvernance",
            "时间锁",
            "タイムロック",
        ],
    ),
    (
        "claim_creator_fees",
        &[
            "creator fee",
            "creator commission",
            "комиссия создател",
            "comisión del creador",
            "frais du créateur",
            "创建者费用",
        ],
    ),
    (
        "set_max_selloff",
        &[
            "surge fee",
            "sell off",
            "selloff",
            "динамическая комис",
            "динамические комис",
            "comisión dinámica",
            "frais dynamiques",
            "动态费用",
        ],
    ),
    (
        "set_liquidity_fees",
        &[
            "entry fee",
            "exit fee",
            "комиссия за вход",
            "комиссия за выход",
            "comisión de entrada",
            "frais de retrait",
            "退出费",
        ],
    ),
    (
        "claim_token",
        &[
            "reward",
            "наград",
            "вознагражд",
            "recompensa",
            "récompense",
            "奖励",
            "報酬",
        ],
    ),
    (
        "swap",
        &[
            "slippage",
            "swaps",
            "обмен",
            "своп",
            "свап",
            "проскальзыв",
            "intercambio",
            "deslizamiento",
            "échange",
            "兑换",
            "滑点",
            "スワップ",
        ],
    ),
];

// An SDK name can appear next to punctuation or CJK text. Do not match
// "swap" inside the name of a different protocol.
pub(super) fn identifier(text: &str, name: &str) -> bool {
    let ascii = |c: char| c.is_ascii_alphanumeric();
    text.match_indices(name)
        .any(|(i, _)| !text[..i].ends_with(ascii) && !text[i + name.len()..].starts_with(ascii))
}

pub(crate) fn references(question: &str) -> Vec<&'static str> {
    let mut query = String::new();
    let mut lower = false;
    for c in question.chars() {
        if lower && c.is_ascii_uppercase() {
            query.push(' ');
        }
        lower = c.is_ascii_lowercase();
        if c.is_alphanumeric() {
            query.extend(c.to_lowercase());
        } else {
            query.push(' ');
        }
    }

    // Preserve exact snake_case instruction names, SDK camelCase spellings,
    // error names and events before expanding natural language aliases.
    let mut result = Vec::new();
    let original = question.to_ascii_lowercase();
    for row in knowledge(question).into_iter().chain(knowledge(&query)) {
        // A long IDL type may be clipped by the shared search. Its name is at
        // the front. Never parse a truncated document as a complete schema.
        if let Some((_, tail)) = row.split_once("\"name\":\"") {
            let name = tail
                .split('"')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if (identifier(&original, &name) || identifier(&query, &name.replace('_', " ")))
                && !result.contains(&row)
            {
                result.push(row);
            }
        }
        if result.len() == 3 {
            return result;
        }
    }

    for &(method, phrases) in TOPICS {
        if phrases.iter().any(|term| query.contains(term)) {
            let name = format!("\"name\":\"{method}\"");
            if let Some(row) = knowledge(method)
                .into_iter()
                .find(|row| row.contains(&name))
            {
                if !result.contains(&row) {
                    result.push(row);
                }
            }
        }
        if result.len() == 3 {
            break;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multilingual_faq_finds_contracts_without_echoing_input() {
        for (q, expected) in [
            ("Как добавить ликвидность?", "add_liquidity"),
            ("¿Cómo retirar liquidez?", "remove_liquidity"),
            ("Comment créer un pool ?", "initialize_pool"),
            ("单币存入如何工作？", "deposit_single_token_planned"),
            ("スワップの仕組み", "swap"),
            ("What is the range manager?", "range_manager_update"),
            ("Как работают награды?", "claim_token"),
            ("Explain addLiquidity.", "add_liquidity"),
            ("Coffer SlippageExceeded", "SlippageExceeded"),
            ("How does propose_action work?", "propose_action"),
        ] {
            let refs = references(q);
            assert!(
                refs[0].contains(&format!("\"name\":\"{expected}\"")),
                "{q}: {refs:?}"
            );
        }
        assert!(references("Weather in Madrid?").is_empty());
        assert!(references("What is Uniswap?").is_empty());
        assert!(references("What is a swap?")[0].contains("\"name\":\"swap\""));
    }

    #[test]
    fn topics_are_real_public_records_and_context_is_bounded() {
        for &(name, phrases) in TOPICS {
            let result = references(phrases[0]);
            assert!(
                result
                    .iter()
                    .any(|row| row.contains(&format!("\"name\":\"{name}\""))),
                "{name}"
            );
        }
        let query = "add_liquidity remove_liquidity swap timelock rewards USER_MARKER";
        let result = references(query);
        assert_eq!(result.len(), 3);
        for (i, row) in result.iter().enumerate() {
            assert!(row.len() <= 1600 && !row.contains("USER_MARKER"));
            assert!(!result[..i].contains(row));
            assert!(include_str!("../knowledge/coffer.jsonl")
                .lines()
                .any(|s| s.starts_with(row)));
        }
        let guide = include_str!("../knowledge/faq.txt");
        assert!(guide.len() <= 3300 && guide.contains("exact Latin word Coffer"));
    }
}
