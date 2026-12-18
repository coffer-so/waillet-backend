//! Trusted wallet subject only. Display evidence is never a spendable balance,
//! a transaction argument or a source of approval.
use super::{coffer_lp, earn_farms, klend, kvault, meteora, orca, raydium};
use crate::{chain::Asset, upstream, Result, Services};
use serde_json::{json, Value};
use solana_pubkey::Pubkey;
use std::{future::Future, time::Duration};
use tokio::time::timeout;

const NORMAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(crate) enum Scan {
    Standard,
    Portfolio,
}

impl Scan {
    pub(crate) fn for_chat(text: &str) -> Self {
        match position_query(text) {
            Some((focus, _)) if focus.is_empty() || focus.contains(&"meteora") => Self::Portfolio,
            _ => Self::Standard,
        }
    }

    fn meteora_budget(self) -> Duration {
        match self {
            Self::Portfolio => Duration::from_millis(7500),
            Self::Standard => NORMAL,
        }
    }
}

const SOURCES: [(&str, &str); 7] = [
    ("kamino", "Kamino Lend"),
    ("vaults", "Kamino Earn"),
    ("farms", "Kamino Farm"),
    ("coffer", "Coffer"),
    ("orca", "Orca"),
    ("meteora", "Meteora"),
    ("raydium", "Raydium"),
];

fn nft_mints(assets: &[Asset]) -> (Vec<Pubkey>, bool) {
    let mut mints: Vec<_> = assets
        .iter()
        .filter(|a| a.decimals == 0 && a.amount == "1" && matches!(a.program, "spl" | "token2022"))
        .filter_map(|a| a.mint.as_deref()?.parse::<Pubkey>().ok())
        .collect();
    mints.sort_unstable();
    mints.dedup();
    let partial = mints.len() > 48;
    mints.truncate(48);
    (mints, partial)
}

async fn read(future: impl Future<Output = Result<Value>>, partial: bool) -> Value {
    read_for(future, partial, NORMAL).await
}

async fn read_for(
    future: impl Future<Output = Result<Value>>,
    partial: bool,
    budget: Duration,
) -> Value {
    match timeout(budget, future).await {
        Ok(Ok(mut data)) => {
            if partial || data["scopeMarket"].is_string() {
                data["partial"] = json!(true);
            }
            data
        }
        _ => Value::Null,
    }
}

// A busy getProgramAccounts can take several seconds. Start discovery in
// parallel after the soft deadline, keeping the complete scan alive. Both
// paths are tied to the same parent task and share its HTTP allowance.
async fn prefer_complete(
    full: impl Future<Output = Result<Value>>,
    discovery: impl Future<Output = Result<Value>>,
    delay: Duration,
    deadline: Duration,
) -> Result<Value> {
    let scan = timeout(deadline, full);
    tokio::pin!(scan);
    if let Ok(result) = timeout(delay, &mut scan).await {
        return match result {
            Ok(Ok(report)) => Ok(report),
            _ => discovery.await,
        };
    }
    tokio::pin!(discovery);
    tokio::select! {
        result = &mut scan => match result {
            Ok(Ok(report)) => Ok(report),
            _ => discovery.await,
        },
        fallback = &mut discovery => match scan.await {
            Ok(Ok(report)) => Ok(report),
            _ => fallback,
        }
    }
}

async fn lending(s: &Services, owner: &Pubkey, index: Option<&Value>) -> Result<Value> {
    prefer_complete(
        Box::pin(klend::load(s, owner, None)),
        Box::pin(klend::load_discovered(s, owner, index)),
        Duration::from_secs(2),
        Duration::from_millis(4800),
    )
    .await
}

pub(super) async fn enrich(
    s: &Services,
    owner: &Pubkey,
    scan: Scan,
    assets: Option<&[Asset]>,
    wallet: Option<&Value>,
    index: Option<&Value>,
    fresh: &mut Value,
) {
    // The primary index is an independent source. An empty index cannot rule
    // out loans elsewhere, especially after a successful supply.
    let mut credit = fresh["kamino"].clone();
    if credit.is_object() {
        credit["partial"] = json!(true);
        credit["scopeMarket"] = json!(super::PRIMARY);
    }
    let mut data = json!({"kamino":credit, "coffer":fresh["cofferPositions"]});
    if let Some(assets) = assets {
        // Only assets produced by the genesis/owner-checked, untruncated RPC scan.
        let (mints, limited) = nft_mints(assets);
        // GetBlock can spend nearly five seconds just filtering DLMM positions.
        // Admit this scan early without increasing the budget for action turns.
        let budget = scan.meteora_budget();
        let (loans, met, lp, vaults, whirl, ray, farms) = upstream::protocols(async {
            tokio::join!(
                Box::pin(read(lending(s, owner, index), false)),
                Box::pin(read_for(
                    meteora::load(s, owner, &mints, budget),
                    limited,
                    budget
                )),
                Box::pin(read(coffer_lp::load(s, owner, assets, wallet), false)),
                Box::pin(read(kvault::load(s, owner, assets), false)),
                Box::pin(read(orca::load(s, &mints), limited)),
                Box::pin(read(raydium::load(s, &mints), limited)),
                Box::pin(read(earn_farms::load(s, owner), false))
            )
        })
        .await;
        if let Some(count) = loans["count"].as_u64() {
            fresh["kamino"] = json!({"count":count,"depositsUsd":loans["depositsUsd"],"debtUsd":loans["debtUsd"]});
            data["kamino"] = loans;
        }
        if lp.is_object()
            && (lp["count"] != 0 || data["coffer"]["count"].as_u64().unwrap_or(0) == 0)
        {
            if lp["usd"].is_number() && lp["partial"] != true && lp["count"] != 0 {
                fresh["cofferPositions"] = json!({"count":lp["count"], "usd":lp["usd"]});
            }
            data["coffer"] = lp;
        }
        data["vaults"] = vaults;
        data["farms"] = farms;
        data["orca"] = whirl;
        data["meteora"] = met;
        data["raydium"] = ray;
    }
    if data["kamino"]["partial"] == true && data["kamino"]["count"] == 0 {
        fresh["kamino"] = Value::Null;
    }
    fresh["defi"] = data;
}

// Preserve the strict v1 shape. Only add protocol rows with a verified position.
// Missing amounts are null. The text view carries the full underlying units.
pub(crate) fn indexed(fresh: &Value, original: Value) -> Value {
    let mut items = original["items"].as_array().cloned().unwrap_or_default();
    let hidden = original["count"]
        .as_u64()
        .unwrap_or(0)
        .saturating_sub(items.len() as u64);
    let mut changed = false;
    for (key, name) in [
        ("vaults", "Kamino"),
        ("farms", "Kamino"),
        ("orca", "Orca"),
        ("meteora", "Meteora"),
        ("raydium", "Raydium"),
        ("coffer", "Coffer"),
    ] {
        // A dedicated Coffer summary requires a numeric total. Preserve
        // verified LP ownership in indexed when no complete price is known.
        if key == "coffer" && fresh["cofferPositions"]["count"].as_u64().unwrap_or(0) > 0 {
            continue;
        }
        let scan = &fresh["defi"][key];
        let Some(rows) = scan["rows"].as_array().filter(|v| !v.is_empty()) else {
            continue;
        };
        let (kind, aliases) = match key {
            "vaults" => ("Earn", &["Earn", "Vault", "KVault"][..]),
            "farms" => ("Farm", &["Farm", "StakedShares"][..]),
            _ => ("LP", &["LP", "liquidity"][..]),
        };
        let same = |r: &Value| {
            r["platformId"]
                .as_str()
                .is_some_and(|p| name.eq_ignore_ascii_case(p))
                && r["type"]
                    .as_str()
                    .is_some_and(|k| aliases.iter().any(|a| a.eq_ignore_ascii_case(k)))
        };
        // V1 has no position ID. Never attribute a portfolio-level USD quote to
        // a particular NFT. Keep a single source per product as a group.
        let existing: Vec<_> = items.iter().filter(|r| same(r)).collect();
        if !existing.is_empty()
            && (scan["partial"] == true
                || existing.len() > rows.len()
                || rows.iter().any(|row| row["usd"].is_null())
                    && existing
                        .iter()
                        .any(|r| r["valueUsd"].as_f64().is_some_and(|v| v > 0.0)))
        {
            continue;
        }
        changed = true;
        items.retain(|r| !same(r));
        for row in rows {
            items.push(json!({"platformId":name,"type":kind,"valueUsd":row["usd"]}));
        }
    }
    if !changed {
        return original;
    }
    let count = items.len() as u64 + hidden;
    items.truncate(64);
    json!({"count":count,"items":items})
}

fn short(id: &Value) -> String {
    let Some(s) = id.as_str().filter(|s| s.parse::<Pubkey>().is_ok()) else {
        return "?".into();
    };
    format!("{}…{}", &s[..5], &s[s.len() - 4..])
}

fn asset(mint: &Value) -> String {
    match mint.as_str() {
        Some(crate::agent::USDC) => "USDC".into(),
        Some("So11111111111111111111111111111111111111112") => "SOL".into(),
        Some("Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB") => "USDT".into(),
        _ => short(mint),
    }
}

fn report(data: &Value, focus: &[&str], ru: bool, max: usize) -> String {
    let tr = |en, ru_text| if ru { ru_text } else { en };
    let mut lines = Vec::new();
    let mut blanks = Vec::new();
    let mut absent = Vec::new();
    let mut incomplete = Vec::new();
    for (key, title) in SOURCES {
        if !focus.is_empty() && !focus.contains(&key) {
            continue;
        }
        let info = &data[key];
        let Some(count) = info["count"].as_u64() else {
            absent.push(title);
            continue;
        };
        if info["partial"] == true {
            incomplete.push(title);
        }
        if count == 0 {
            if info["partial"] != true {
                blanks.push(title);
            }
            continue;
        }
        let rows = info["rows"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if rows.is_empty() {
            let val = |v: &Value| {
                v.as_f64()
                    .map(|n| format!("${n:.2}"))
                    .unwrap_or_else(|| "—".into())
            };
            let total = if key == "kamino" {
                format!(
                    "{} {} · {} {}",
                    tr("supplied", "внесено"),
                    val(&info["depositsUsd"]),
                    tr("debt", "долг"),
                    val(&info["debtUsd"])
                )
            } else {
                val(&info["usd"])
            };
            lines.push(format!("{title} · {count} · {total}"));
            continue;
        }
        let limit = if focus.is_empty() { 4 } else { 12 };
        for r in rows.iter().take(limit) {
            let am = |v: &Value| v.as_str().unwrap_or("—").to_owned();
            let amounts = match key {
                "kamino" | "vaults" => {
                    let kind = match r["kind"].as_str() {
                        Some("borrow") => tr("debt", "долг"),
                        _ => tr("supplied", "внесено"),
                    };
                    let sym = r["symbol"]
                        .as_str()
                        .filter(|s| {
                            !s.is_empty()
                                && s.len() <= 16
                                && s.bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                        })
                        .map(str::to_owned)
                        .unwrap_or_else(|| asset(&r["mint"]));
                    format!("{kind} {} {sym}", am(&r["amount"]))
                }
                "coffer" => format!("{} LP · {}", am(&r["amount"]), short(&r["pool"])),
                "farms" => format!(
                    "{} {} · {}",
                    am(&r["amount"]),
                    tr("staked shares", "долей в стейкинге"),
                    short(&r["vault"])
                ),
                _ => format!(
                    "{} {} + {} {}",
                    am(&r["amountA"]),
                    asset(&r["mintA"]),
                    am(&r["amountB"]),
                    asset(&r["mintB"])
                ),
            };
            let usd = r["usd"]
                .as_f64()
                .map(|value| format!(" ≈ ${value:.2}"))
                .unwrap_or_default();
            lines.push(format!("{title} · {amounts}{usd}"));
        }
        if rows.len() > limit {
            lines.push(format!("{title} · +{}", rows.len() - limit));
        }
    }
    for (label, list) in [
        (tr("No positions", "Нет позиций"), blanks),
        (tr("Partial data", "Неполные данные"), incomplete),
        (tr("Unavailable", "Нет данных"), absent),
    ] {
        if !list.is_empty() {
            lines.push(format!("{label} · {}", list.join(", ")))
        }
    }
    let mut out = String::new();
    for line in lines {
        if out.len() + line.len() + 5 > max {
            out.push_str("\n…");
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out
}

fn focus(text: &str) -> Vec<&'static str> {
    let lower = text.to_lowercase();
    [
        ("kamino", &["kamino", "камино", "камина"][..]),
        (
            "farms",
            &["kamino", "камино", "камина", "farm", "vault", "фарм"][..],
        ),
        (
            "vaults",
            &["kamino", "камино", "камина", "vault", "kvault"][..],
        ),
        ("coffer", &["coffer", "кофер", "коффер"][..]),
        ("orca", &["orca", "орка", "орке", "орки"][..]),
        ("meteora", &["meteora", "метеор"][..]),
        ("raydium", &["raydium", "рейдиум", "рэйдиум"][..]),
    ]
    .into_iter()
    .filter_map(|(key, names)| names.iter().any(|n| lower.contains(n)).then_some(key))
    .collect()
}

pub(crate) fn for_model(context: &mut Value, text: &str) {
    if context["defi"].is_object() {
        let selected = focus(text);
        context["defi"] = json!(report(&context["defi"], &selected, false, 1350));
    }
}

pub(crate) fn answer(text: &str, fresh: &Value) -> Option<String> {
    if fresh["network"] != "solana" || !fresh["defi"].is_object() {
        return None;
    }
    let (selected, ru) = position_query(text)?;
    Some(report(&fresh["defi"], &selected, ru, 2000))
}

fn position_query(text: &str) -> Option<(Vec<&'static str>, bool)> {
    let query = text.trim_end_matches(['?', '.', '!']).to_lowercase();
    let selected = focus(&query);
    let general = matches!(
        query.as_str(),
        "позиции"
            | "мои позиции"
            | "покажи позиции"
            | "покажи мои позиции"
            | "где я застейкал"
            | "мои defi позиции"
            | "positions"
            | "my positions"
            | "show my positions"
            | "show positions"
            | "what are my defi positions"
            | "where am i providing liquidity"
            | "defi positions"
    );
    let holdings = [
        "balance",
        "позици",
        "баланс",
        "мои вклад",
        "застейкан",
        "я застейкал",
        "застейкал ли",
        "внесено",
        "сколько у меня",
        "сколько я",
        "что у меня",
        "где у меня",
        "сколько лежит",
        "мои депозит",
        "мой депозит",
        "my deposits",
        "my loans",
        "my debt",
        "positions",
        "how much do i",
        "what do i have",
        "my holdings",
        "my liquidity",
    ]
    .iter()
    .any(|w| query.contains(w));
    let other = [
        "swap",
        "add ",
        "create ",
        "deposit ",
        "supply ",
        "borrow ",
        "repay ",
        "stake ",
        "добав",
        "внеси",
        "положи",
        "застейкай",
        "погаси",
        "займи",
        "withdraw",
        "send ",
        "remove ",
        "свап",
        "сними",
        "вывед",
        "отправ",
        "перевед",
        "yield",
        "apy",
        "apr",
        "доходност",
        "ставк",
        "риск",
        "почему",
        "why ",
        "как ",
        "how to",
        "что такое",
    ]
    .iter()
    .any(|w| query.contains(w));
    if !general
        && (other
            || !holdings
            || selected.is_empty() && !query.contains("defi") && !query.contains("дефи"))
    {
        return None;
    }
    if text.split_whitespace().any(|v| v.parse::<Pubkey>().is_ok()) {
        return None;
    }
    let ru = query.chars().any(|c| matches!(c, 'А'..='я' | 'ё' | 'Ё'));
    Some((selected, ru))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Failure;

    #[test]
    fn additional_time_is_only_for_views_including_meteora() {
        for text in ["Мои позиции", "позиции в Метеоре", "Meteora positions"]
        {
            assert_eq!(
                Scan::for_chat(text).meteora_budget(),
                Duration::from_millis(7500)
            );
        }
        for text in [
            "Kamino positions",
            "swap 1 SOL to USDC",
            "отправь 1 сол",
            "делай",
            "what is Meteora?",
        ] {
            assert_eq!(Scan::for_chat(text).meteora_budget(), NORMAL);
        }
    }

    fn examples() -> Value {
        let sol = "So11111111111111111111111111111111111111112";
        let usdc = crate::agent::USDC;
        json!({"network":"solana","defi":{
            "kamino":{"count":1,"rows":[{"symbol":"SOL","kind":"supply","amount":"0.123","usd":6.85},
                {"symbol":"USDC","kind":"borrow","amount":"1","usd":null}]},
            "vaults":{"count":0,"partial":true,"rows":[]},
            "farms":{"count":1,"rows":[{"vault":sol,"amount":"4.22"}]},
            "coffer":{"count":1,"rows":[{"amount":"11.233","pool":usdc,"usd":null}]},
            "orca":{"count":1,"rows":[{"mintA":sol,"mintB":usdc,"amountA":"0.1","amountB":"6.2"}]},
            "meteora":null,"raydium":{"count":0,"rows":[]}}})
    }

    #[test]
    fn market_readouts_preserve_partial_principal_and_debt() {
        let mut data = examples();
        let reply = answer("покажи мои позиции в камина", &data).unwrap();
        assert!(
            reply.contains("внесено 0.123 SOL")
                && reply.contains("долг 1 USDC")
                && reply.contains("Неполные данные")
        );
        assert!(!reply.contains("нет позиций") && !reply.contains("Orca"));
        let all = answer("Positions", &data).unwrap();
        for part in [
            "0.1 SOL + 6.2 USDC",
            "11.233 LP",
            "4.22 staked shares",
            "Unavailable · Meteora",
            "No positions · Raydium",
        ] {
            assert!(all.contains(part), "{all}");
        }
        for query in [
            "Coffer remove 1 LP",
            "Coffer add 1 SOL to my liquidity",
            "Добавь 1 SOL в мои позиции на Кофере",
            "застейкай 1 SOL в камина",
            "каминo",
            "how to withdraw Kamino positions",
            "Kamino APY",
            "Kamino positions 7u3HeHxYDLhnCoErrtycNokbQYbWGzLs6JSDqGAv5PfF",
        ] {
            assert!(answer(query, &data).is_none(), "{query}");
        }
        for_model(&mut data, "Was habe ich bei Orca?");
        assert!(data["defi"].as_str().unwrap().contains("0.1 SOL"));
        assert!(!data["defi"].as_str().unwrap().contains("Kamino"));
        data["network"] = json!("avalanche");
        assert!(answer("positions", &data).is_none());
    }

    #[test]
    fn dashboard_avoids_dupes_and_synthetic_zero_valuations() {
        let a = json!({"count":2,"items":[{"platformId":"orca","type":"liquidity","valueUsd":1},
            {"platformId":"other","type":"staking","valueUsd":3}]});
        let mut data = examples();
        data["cofferPositions"] = json!({"count":1,"usd":43});
        let rows = indexed(&data, a.clone());
        assert_eq!(rows["count"], 3);
        assert_eq!(rows["items"][2]["type"], "Farm");
        assert!(rows["items"][2]["valueUsd"].is_null());
        assert_eq!(rows["items"][0]["valueUsd"], 1);
        assert_eq!(rows["items"][1]["valueUsd"], 3);
        data["defi"]["orca"]["rows"][0]["usd"] = json!(4);
        data["defi"]["orca"]["partial"] = json!(true);
        data["defi"]["vaults"] = json!({"rows":[{"usd":42}]});
        let mut b = a.clone();
        b["items"][1] = json!({"platformId":"Kamino","type":"vault","valueUsd":41});
        let enriched = indexed(&data, b);
        assert_eq!(enriched["count"], 3);
        assert_eq!(enriched["items"][0]["valueUsd"], 1);
        assert_eq!(enriched["items"][1]["valueUsd"], 42);
        assert_eq!(indexed(&Value::Null, a.clone()), a);
    }

    #[test]
    fn dashboard_keeps_unpriced_lp_even_without_mcp_total() {
        let data = examples();
        let stale = json!({"count":1,"items":[{"platformId":"Orca","type":"LP","valueUsd":0}]});
        let view = indexed(&data, stale);
        for protocol in ["Coffer", "Orca"] {
            let rows = view["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["platformId"] == protocol)
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), 1);
            assert!(rows[0]["valueUsd"].is_null());
        }
    }

    #[tokio::test]
    async fn slow_full_scan_can_win_after_discovery_has_started() {
        let short = Duration::from_millis(2);
        let limit = Duration::from_secs(1);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let full = async {
            rx.await.unwrap();
            Ok(json!(5))
        };
        let fallback = async {
            tx.send(()).unwrap();
            Ok(json!(1))
        };
        assert_eq!(
            prefer_complete(full, fallback, short, limit).await.unwrap(),
            5
        );
        let ready = || async { Ok(json!(1)) };
        assert_eq!(
            prefer_complete(
                std::future::pending(),
                ready(),
                short,
                Duration::from_millis(12)
            )
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            prefer_complete(async { Err(Failure::Provider) }, ready(), short, limit)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            prefer_complete(ready(), std::future::pending(), short, limit)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn capped_sources_are_partial_and_errors_are_unknown() {
        let mut assets = (1..=49)
            .map(|id| Asset {
                amount: "1".into(),
                decimals: 0,
                program: "token2022",
                symbol: "x".into(),
                mint: Some(Pubkey::new_from_array([id; 32]).to_string()),
            })
            .collect::<Vec<_>>();
        assert_eq!(nft_mints(&assets).0.len(), 48);
        assert!(nft_mints(&assets).1);
        assets[0].decimals = 6;
        assets[1].amount = "0".into();
        assert_eq!(nft_mints(&assets).0.len(), 47);
        assert!(!nft_mints(&assets).1);
        assert!(read(async { Err(Failure::Provider) }, false)
            .await
            .is_null());
        assert_eq!(
            read(async { Ok(json!({"count":0})) }, true).await["partial"],
            true
        );
        assert_eq!(
            read(async { Ok(json!({"scopeMarket":"primary"})) }, false).await["partial"],
            true
        );
    }
}
