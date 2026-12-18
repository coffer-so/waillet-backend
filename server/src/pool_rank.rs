//! Direct answer to "which Coffer pool has the highest APY". Local parsing only:
//! the user text is never forwarded to MCP. At most 2 upstream requests
//! (1 MCP list + 1 RPC existence check), within the hard budget of 3.
use crate::Services;
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::timeout;

const LIMIT: usize = 30;
const CHECK: usize = 5;
const MAX_APY: f64 = 1_000_000_000.0;
const MAX_USD: f64 = 1e12;
const SMALL_TVL: f64 = 50_000.0;
const WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Lang {
    Ru,
    En,
}

#[derive(Debug, PartialEq)]
struct Ask {
    lang: Lang,
    week: bool,
    ticker: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct Pool {
    address: String,
    name: String,
    apy: f64,
    tvl: f64,
}

pub(crate) async fn answer(s: &Services, text: &str) -> Option<String> {
    let ask = parse(text)?;
    let sort = if ask.week { "apy7d" } else { "apy24h" };
    let unavailable = || {
        Some(if ask.lang == Lang::Ru {
            "Coffer · Нет подтверждённых данных о доходности пулов.".to_string()
        } else {
            "Coffer · No verified pool yield data is available.".to_string()
        })
    };
    let Ok(Ok(list)) = timeout(
        WAIT,
        s.tool("coffer_list_pools", json!({"sortBy":sort,"limit":LIMIT})),
    )
    .await
    else {
        return unavailable();
    };
    let Some((pools, total, sample)) = rank(&list, ask.week, ask.ticker.as_deref()) else {
        return unavailable();
    };
    if pools.is_empty() {
        return Some(empty(&ask, sample));
    }
    let head: Vec<&Pool> = pools.iter().take(CHECK).collect();
    let keys: Vec<&str> = head.iter().map(|p| p.address.as_str()).collect();
    let checked = timeout(
        WAIT,
        s.rpc(
            "getMultipleAccounts",
            json!([keys, {"encoding":"base64","dataSlice":{"offset":0,"length":0},"commitment":"confirmed"}]),
        ),
    )
    .await
    .ok()
    .and_then(Result::ok);
    let Some((pool, verified)) = pick(&head, checked.as_ref()) else {
        return unavailable();
    };
    Some(render(&ask, pool, verified, sample, total, now()))
}

fn parse(text: &str) -> Option<Ask> {
    if text.chars().count() > 300 {
        return None;
    }
    let low = text.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|k| low.contains(k));
    let coffer = has(&["coffer", "коффер", "кофер", "коффэр"]);

    let apy = has(&["apy", "apr", "yield", "доходн", "апи", "процент"]);
    let top = has(&[
        "highest",
        "best",
        "top",
        "max",
        "biggest",
        "most",
        "наивысш",
        "высок",
        "максим",
        "лучш",
        "самый",
        "самым",
        "топ",
        "больш",
    ]);
    if !(coffer && apy && top)
        || has(&[
            "swap",
            "обмен",
            "send",
            "отправ",
            "купи",
            "buy",
            "sell",
            "прода",
        ])
    {
        return None;
    }
    let lang = if text.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)) {
        Lang::Ru
    } else {
        Lang::En
    };
    let week = has(&["7d", "7 d", "7д", "7 д", "week", "недел"]);
    Some(Ask {
        lang,
        week,
        ticker: ticker(text),
    })
}

/// An explicit uppercase ticker (2–10 chars) that is not a common word.
fn ticker(text: &str) -> Option<String> {
    const SKIP: &[&str] = &[
        "APY",
        "APR",
        "TVL",
        "UTC",
        "LP",
        "COFFER",
        "POOL",
        "POOLS",
        "TOP",
        "MAX",
        "THE",
        "WHAT",
        "WHICH",
        "SHOW",
        "BEST",
        "DEFI",
        "AMM",
        "ПУЛ",
        "КОФФЕР",
    ];
    text.split(|c: char| !(c.is_alphanumeric() || c == '$'))
        .map(|w| w.trim_start_matches('$'))
        .find(|w| {
            (2..=10).contains(&w.chars().count())
                && w.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                && w.chars().any(|c| c.is_ascii_uppercase())
                && !SKIP.contains(w)
        })
        .map(str::to_owned)
}

fn num(v: &Value, max: f64) -> Option<f64> {
    v.as_f64()
        .filter(|x| x.is_finite() && (0.0..=max).contains(x))
}

fn address(v: &Value) -> Option<&str> {
    v.as_str().filter(|a| {
        a.parse::<solana_pubkey::Pubkey>()
            .is_ok_and(|p| p != solana_pubkey::Pubkey::default())
    })
}

fn sanitize(name: &str) -> Option<String> {
    let low = name.to_lowercase();
    if low.contains("http") || low.contains("www") || low.contains("://") {
        return None;
    }
    let clean: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '/' | '_' | '.' | '$'))
        .take(40)
        .collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    (!clean.is_empty()).then_some(clean)
}

fn row(r: &Value, week: bool, ticker: Option<&str>) -> Option<Pool> {
    if r["status"] != "active" || r["apyReliable"] != true {
        return None;
    }
    let tokens = r["tokens"]
        .as_array()
        .filter(|t| (2..=10).contains(&t.len()))?;
    let symbols: Vec<&str> = tokens
        .iter()
        .map(|t| t["symbol"].as_str())
        .collect::<Option<_>>()?;
    if let Some(t) = ticker {
        if !symbols.iter().any(|s| s.eq_ignore_ascii_case(t)) {
            return None;
        }
    }
    let apy = num(&r[if week { "apy7dPct" } else { "apy24hPct" }], MAX_APY)?;
    let tvl = num(&r["tvlUsd"], MAX_USD).filter(|t| *t > 0.0)?;
    let name = r["name"]
        .as_str()
        .and_then(sanitize)
        .or_else(|| sanitize(&symbols.join("/")))?;
    Some(Pool {
        address: address(&r["address"])?.to_owned(),
        name,
        apy,
        tvl,
    })
}

/// Returns valid pools sorted by APY desc, provider total, and sample size.
fn rank(list: &Value, week: bool, ticker: Option<&str>) -> Option<(Vec<Pool>, Option<u64>, usize)> {
    let rows = list["pools"].as_array().filter(|a| a.len() <= LIMIT)?;
    let total = list["totalMatches"].as_u64();
    let mut seen = std::collections::HashSet::new();
    let mut pools: Vec<Pool> = rows
        .iter()
        .filter_map(|r| row(r, week, ticker))
        .filter(|p| seen.insert(p.address.clone()))
        .collect();
    pools.sort_by(|a, b| b.apy.total_cmp(&a.apy).then(b.tvl.total_cmp(&a.tvl)));
    Some((pools, total, rows.len()))
}

// Coffer SDK mainnet factory and standalone v6 pool programs.
const FACTORY: &str = "8iQtGj9mcUfFUGaiCpPy89swC3s8YTC8FhVZWfgeZhwu";
const STANDALONE: &str = "6DhW1Ek5WLJSnFSpBBGYeVRbRiWtCXHbqyGJ6LcVZgH9";
fn pick<'a>(head: &[&'a Pool], rpc: Option<&Value>) -> Option<(&'a Pool, Option<bool>)> {
    let accounts = rpc
        .and_then(|v| v["value"].as_array())
        .filter(|a| a.len() == head.len());
    match accounts {
        None => head.first().map(|p| (*p, None)),
        Some(a) => head
            .iter()
            .zip(a)
            .find(|(_, acc)| {
                matches!(acc["owner"].as_str(), Some(FACTORY | STANDALONE))
                    && acc["executable"] == false
                    && acc["lamports"].as_u64().is_some_and(|l| l > 0)
            })
            .map(|(p, _)| (*p, Some(true))),
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn hhmm(secs: u64) -> String {
    let d = secs % 86_400;
    format!("{:02}:{:02}", d / 3600, d % 3600 / 60)
}

fn usd(v: f64) -> String {
    if v >= 1e6 {
        format!("${:.1}M", v / 1e6)
    } else if v >= 1e3 {
        format!("${:.0}K", v / 1e3)
    } else {
        format!("${:.0}", v)
    }
}

fn empty(ask: &Ask, sample: usize) -> String {
    let t = ask.ticker.as_deref().unwrap_or("");
    match (ask.lang, t.is_empty()) {
        (Lang::Ru, false) => format!(
            "Среди {sample} пулов Coffer в выборке нет активного пула с {t} и надёжным APY."
        ),
        (Lang::Ru, true) => {
            format!("Среди {sample} пулов Coffer в выборке нет активного пула с надёжным APY.")
        }
        (Lang::En, false) => {
            format!("No active Coffer pool with {t} and reliable APY in the {sample}-pool sample.")
        }
        (Lang::En, true) => {
            format!("No active Coffer pool with reliable APY in the {sample}-pool sample.")
        }
    }
}

fn render(
    ask: &Ask,
    p: &Pool,
    verified: Option<bool>,
    sample: usize,
    total: Option<u64>,
    secs: u64,
) -> String {
    let time = hhmm(secs);
    let apy = format!("{:.2}%", p.apy);
    let tvl = usd(p.tvl);
    let small = p.tvl < SMALL_TVL;
    let more = total.filter(|t| *t as usize > sample);
    match ask.lang {
        Lang::Ru => {
            let period = if ask.week { "7д" } else { "24ч" };
            let scope = match more {
                Some(t) => format!("среди {sample} из {t} пулов в выборке"),
                None => format!("среди {sample} пулов в выборке"),
            };
            let chain = match verified {
                Some(true) => "",
                _ => " On-chain не проверено.",
            };
            let risk = if small {
                " Малый TVL — APY нестабилен, риск проскальзывания."
            } else {
                ""
            };
            format!("Наивысший APY ({period}) в Coffer {scope}: {} — {apy}, TVL {tvl}, на {time} UTC.\n{}{}", p.name, chain.trim_start(), risk)
        }
        Lang::En => {
            let period = if ask.week { "7d" } else { "24h" };
            let scope = match more {
                Some(t) => format!("among {sample} of {t} pools sampled"),
                None => format!("among {sample} pools sampled"),
            };
            let chain = match verified {
                Some(true) => "",
                _ => "Not checked on-chain.",
            };
            let risk = if small {
                " Small TVL — APY is volatile, slippage risk."
            } else {
                ""
            };
            format!("Highest {period} APY on Coffer {scope}: {} — {apy}, TVL {tvl}, as of {time} UTC.\n{chain}{risk}", p.name)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "613qKehcLaiyTyQj1rN3yeVHhsuM35JntVNocRJ3P8Yf";
    const B: &str = "HwDbGNHpBRGaESDFKXYTKWrP1Yq7p9mGPgSsk61xW2jX";

    fn pool(addr: &str, name: &str, apy: f64, tvl: f64, syms: &[&str]) -> Value {
        json!({"address":addr,"name":name,"tvlUsd":tvl,"apy24hPct":apy,"apy7dPct":apy/2.0,
            "apyReliable":true,"status":"active","boostAprPct":0,
            "tokens":syms.iter().map(|s| json!({"symbol":s,"weightPct":50})).collect::<Vec<_>>()})
    }

    #[test]
    fn parses_russian_question() {
        let a = parse("покажи пул в коффере с наивысшим apy").unwrap();
        assert_eq!(
            a,
            Ask {
                lang: Lang::Ru,
                week: false,
                ticker: None
            }
        );
        let e = parse("Which Coffer pool has the highest 7d APY for SOL?").unwrap();
        assert_eq!(
            (e.lang, e.week, e.ticker.as_deref()),
            (Lang::En, true, Some("SOL"))
        );
        assert!(parse("what is apy").is_none());
        assert!(parse("swap to the highest apy coffer pool").is_none());
    }

    #[test]
    fn ranks_and_filters_strictly() {
        let mut bad = pool(B, "x", 999.0, 10.0, &["A", "B"]);
        bad["apyReliable"] = json!(false);
        let list = json!({"totalMatches":40,"pools":[
            pool(A, "SOL/USDC", 12.0, 1e6, &["SOL","USDC"]),
            pool(B, "JUP/USDC", 30.0, 2e4, &["JUP","USDC"]),
            bad,
            pool("bad", "z", 50.0, 1e6, &["X","Y"]),
            json!({"address":A,"status":"paused"}),
        ]});
        let (p, total, n) = rank(&list, false, None).unwrap();
        assert_eq!((p.len(), total, n), (2, Some(40), 5));
        assert_eq!(p[0].address, B);
        assert!(rank(&list, false, Some("BONK")).unwrap().0.is_empty());
        assert_eq!(rank(&list, false, Some("SOL")).unwrap().0[0].address, A);
        let nan = json!({"pools":[pool(A,"a",-1.0,1.0,&["A","B"])]});
        assert!(rank(&nan, false, None).unwrap().0.is_empty());
    }

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize("SOL/USDC <b>").as_deref(), Some("SOL/USDC b"));
        assert!(sanitize("visit https://x.io").is_none());
    }

    #[test]
    fn pick_skips_missing_accounts() {
        let a = Pool {
            address: A.into(),
            name: "a".into(),
            apy: 2.0,
            tvl: 1.0,
        };
        let b = Pool {
            address: B.into(),
            name: "b".into(),
            apy: 1.0,
            tvl: 1.0,
        };
        let head = [&a, &b];
        let rpc = json!({"value":[null,{"lamports":5,"owner":FACTORY,"executable":false}]});
        assert_eq!(pick(&head, Some(&rpc)).unwrap(), (&b, Some(true)));
        assert_eq!(pick(&head, None).unwrap(), (&a, None));
        assert!(pick(&head, Some(&json!({"value":[null,null]}))).is_none());
    }

    #[test]
    fn renders_compact() {
        let ask = parse("покажи пул в коффере с наивысшим apy").unwrap();
        let p = Pool {
            address: A.into(),
            name: "JUP/USDC".into(),
            apy: 30.0,
            tvl: 2e4,
        };
        let out = render(&ask, &p, Some(true), 30, Some(40), 3600 * 13 + 60 * 5);
        assert!(out.contains("30.00%") && out.contains("24ч") && out.contains("13:05 UTC"));
        assert!(out.contains("30 из 40") && out.contains("Малый TVL"));
        assert!(!out.contains("http") && out.lines().count() <= 2);
    }
}
