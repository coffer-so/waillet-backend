//! Compile only a single, complete user instruction. Unrecognised words,
//! duplicate quantities, conflicting assets and partial matches fail closed.
use super::super::commands::fixed;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Size {
    Exact(u128),
    Share(u16),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Intent {
    Lending {
        op: &'static str,
        asset: &'static str,
        raw: Option<u128>,
    },
    Swap {
        native: bool,
        output: &'static str,
        size: Size,
        bps: u16,
    },
}

pub(super) fn amount(s: &str, digits: usize) -> Option<u128> {
    let n = s.replace(',', ".");
    let (a, b) = n.split_once('.').unwrap_or((&n, ""));
    if (a.len() > 1 && a.starts_with('0')) || (a != "0" && b.len() == 3) {
        return None;
    }
    fixed(&n, digits).filter(|n| *n > 0)
}

fn rate(s: &str) -> Option<u16> {
    let n = s.strip_suffix('%')?.replace(',', ".");
    let whole = n.split('.').next()?;
    if whole.len() > 3 || (whole.len() > 1 && whole.starts_with('0')) {
        return None;
    }
    u16::try_from(fixed(&n, 2)?).ok()
}

pub(super) fn verb(w: &str) -> Option<&'static str> {
    Some(match w {
        "withdraw" | "withdrawal" | "redeem" | "выведи" | "вывести" | "сними" | "снять"
        | "забери" | "забрать" | "вывод" | "retira" | "retirar" | "retire" | "retirer"
        | "saque" | "sacar" | "abheben" => "withdraw",
        "supply"
        | "deposit"
        | "внеси"
        | "внести"
        | "положи"
        | "положить"
        | "задепозить"
        | "задепай"
        | "deposita"
        | "depositar"
        | "dépose"
        | "déposer"
        | "deposite"
        | "einzahlen" => "supply",
        "borrow" | "займи" | "занять" | "возьми" | "взять" | "emprunte" | "emprunter" | "leihe"
        | "leihen" => "borrow",
        "repay" | "погаси" | "погасить" | "верни" | "reembolsa" | "reembolsar" | "rembourse"
        | "rembourser" | "pague" | "tilge" | "tilgen" => "repay",
        "swap" | "exchange" | "обменяй" | "свапни" | "поменяй" | "обменять" | "cambia"
        | "intercambia" | "échange" | "troque" | "tausche" => "swap",
        _ => return None,
    })
}

fn lending(words: &[&str]) -> Option<Intent> {
    let (mut asset, mut receipt, mut op, mut size) = (None, None, None, None);
    let mut aave = false;
    for &w in words {
        match w {
            "aave" | "ааве" | "d'aave" | "d’aave" => {
                if aave {
                    return None;
                }
                aave = true;
            }

            "a"
            | "the"
            | "on"
            | "in"
            | "my"
            | "of"
            | "from"
            | "to"
            | "into"
            | "for"
            | "account"
            | "balance"
            | "position"
            | "via"
            | "please"
            | "avalanche"
            | "v3"
            | "мои"
            | "мою"
            | "мой"
            | "мне"
            | "моего"
            | "с"
            | "со"
            | "на"
            | "из"
            | "в"
            | "у"
            | "меня"
            | "аккаунта"
            | "счёта"
            | "счета"
            | "баланс"
            | "позицию"
            | "пожалуйста"
            | "через"
            | "сети"
            | "mis"
            | "mi"
            | "de"
            | "del"
            | "en"
            | "los"
            | "cuenta"
            | "saldo"
            | "mes"
            | "mon"
            | "du"
            | "des"
            | "sur"
            | "compte"
            | "solde"
            | "os"
            | "meus"
            | "minha"
            | "da"
            | "do"
            | "na"
            | "conta"
            | "meine"
            | "mein"
            | "von"
            | "bei"
            | "auf"
            | "aus"
            | "konto"
            | "bitte" => (),
            "usdc" | "юсдс" | "wavax" if asset.is_none() => {
                asset = Some(if w == "wavax" { "WAVAX" } else { "USDC" })
            }
            "aavausdc" | "ausdc" | "aavawavax" | "awavax"
                if receipt.is_none() && asset.is_none() =>
            {
                receipt = Some(if w.ends_with("wavax") {
                    "WAVAX"
                } else {
                    "USDC"
                })
            }
            _ => {
                let Some(v) = verb(w) else {
                    if size.replace(w).is_some() {
                        return None;
                    }
                    continue;
                };
                if op.replace(v).is_some() {
                    return None;
                }
            }
        }
    }
    let op = match (op?, receipt, asset) {
        ("swap", Some(a), Some(b)) if a == b => "withdraw",
        ("swap", _, _) => return None,
        ("withdraw", Some(a), b) if b.is_none_or(|b| a == b) => "withdraw",
        (s, None, _) if aave => s,
        _ => return None,
    };
    let asset = asset.or(receipt)?;
    let raw = match size? {
        "all" | "everything" | "max" | "maximum" | "все" | "всё" | "весь" | "всю" | "полностью"
        | "максимум" | "todo" | "todos" | "tudo" | "tous" | "tout" | "alle" | "alles"
        | "máximo" | "maximal"
            if op == "withdraw" =>
        {
            None
        }
        n => Some(amount(n, if asset == "USDC" { 6 } else { 18 })?),
    };
    Some(Intent::Lending { op, asset, raw })
}

fn venue<'a>(w: &'a [&'a str]) -> Option<&'a [&'a str]> {
    match w {
        [rest @ .., "on" | "на", "avalanche"]
        | [rest @ .., "в", "сети", "avalanche"]
        | [rest @ .., "via" | "on" | "через", "uniswap"] => Some(rest),
        _ => None,
    }
}

fn swap(words: &[&str]) -> Option<Intent> {
    let w = words.strip_prefix(&["uniswap"]).unwrap_or(words);
    let [verb, raw, rest @ ..] = w else {
        return None;
    };
    if !matches!(
        *verb,
        "swap"
            | "exchange"
            | "convert"
            | "trade"
            | "обменяй"
            | "обменять"
            | "свапни"
            | "свапнуть"
            | "поменяй"
            | "поменять"
            | "cambia"
            | "échange"
            | "troque"
            | "tausche"
            | "intercambia"
            | "echange"
            | "trocar"
            | "свапнем"
            | "свапнём"
    ) {
        return None;
    }
    let size = match *raw {
        "all" | "max" | "все" | "всё" | "todo" | "tudo" | "tout" | "alles" => {
            Size::Share(10_000)
        }
        "half" | "половину" | "mitad" | "metade" | "moitié" | "hälfte" => {
            Size::Share(5_000)
        }
        s if s.ends_with('%') => Size::Share(rate(s).filter(|v| (1..=10000).contains(v))?),
        s => Size::Exact(amount(s, 18)?),
    };
    let trailing = venue(rest);
    let (rest, bps) = match trailing.unwrap_or(rest) {
        [r @ .., "with", p, "slippage"] | [r @ .., "с", "проскальзыванием", p] => {
            (r, rate(p).filter(|v| *v <= 500)?)
        }
        r => (r, 50),
    };
    let r = if trailing.is_none() {
        venue(rest).unwrap_or(rest)
    } else {
        rest
    };
    let r = r.strip_prefix(&["of"]).unwrap_or(r);
    let r = match r {
        ["my" | "мои" | "моих", r @ ..] => r,
        _ => r,
    };
    let [input, "to" | "into" | "for" | "->" | "на" | "в" | "por" | "contre" | "gegen", out @ ..] =
        r
    else {
        return None;
    };
    let native = match *input {
        "avax" => true,
        "wavax" => false,
        _ => return None,
    };
    let output = match out {
        ["native" | "нативный", "usdc"] | ["usdc"] => "USDC",
        ["native" | "нативный", "usdt"] | ["usdt"] => "USDT",
        ["weth.e"] => "WETH.e",
        ["btc.b"] => "BTC.b",
        _ => return None,
    };
    Some(Intent::Swap {
        native,
        output,
        size,
        bps,
    })
}

pub(super) fn parse(text: &str) -> Option<Intent> {
    let lower = text.trim().to_lowercase();
    let clean = lower.strip_suffix(['?', '!', '.']).unwrap_or(&lower).trim();
    let tokens = clean.split_whitespace().collect::<Vec<_>>();
    let polite = match tokens.as_slice() {
        ["por", "favor" | "favor,", rest @ ..]
        | ["s’il" | "s'il", "te", "plaît" | "plaît,", rest @ ..]
        | ["bitte" | "bitte,", rest @ ..] => Some(rest),
        _ => None,
    };
    let please = |x: &[&str]| {
        matches!(
            x.first(),
            Some(&("please" | "please," | "пожалуйста" | "пожалуйста,"))
        )
    };
    let w = if let Some(rest) = polite {
        rest
    } else if please(&tokens) {
        &tokens[1..]
    } else {
        &tokens
    };
    let w = match w {
        ["can" | "could" | "would", "you", r @ ..]
        | ["i", "want", "to", r @ ..]
        | ["я", "хочу", r @ ..] => r,
        ["lets" | "let's" | "let’s" | "давай" | "можешь" | "хочу", r @ ..] => r,
        r => r,
    };
    let w = if please(w) { &w[1..] } else { w };
    if clean.chars().count() <= 256 {
        let rewrite = match w {
            ["pide", "prestado", rest @ ..] | ["pegue", "emprestado", rest @ ..] => {
                Some(("borrow", rest))
            }
            ["hebe", rest @ .., "ab"] => Some(("abheben", rest)),
            ["zahle", rest @ .., "ein"] => Some(("einzahlen", rest)),
            _ => None,
        };
        if let Some((verb, rest)) = rewrite {
            return lending(&[&[verb][..], rest].concat());
        }
        if let Some(action) = lending(w) {
            return Some(action);
        }
    }
    if polite.is_some() && tokens.iter().take(3).any(|s| s.ends_with(',')) {
        return None;
    }
    swap(w)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_withdrawal_is_bound_to_matching_deposit() {
        let full = Some(Intent::Lending {
            op: "withdraw",
            asset: "USDC",
            raw: None,
        });
        for input in [
            "can you withdrawal all usdc from my aave account ?",
            "lets swap all aavausdc to usdc",
            "выведи всё с Aave в USDC",
            "пожалуйста, забери все мои USDC с Aave",
            "por favor, retira todo mi saldo USDC de Aave",
            "saque todos os meus USDC da Aave",
            "s'il te plaît, retire tous mes USDC d'Aave",
            "bitte, hebe alle meine USDC von Aave ab",
        ] {
            assert_eq!(parse(input), full, "{input}")
        }
        assert_eq!(
            parse("выведи 0,014999 USDC с Aave"),
            Some(Intent::Lending {
                op: "withdraw",
                asset: "USDC",
                raw: Some(14999)
            })
        );
        assert_eq!(
            parse("Aave supply 3.1250 USDC"),
            Some(Intent::Lending {
                op: "supply",
                asset: "USDC",
                raw: Some(3125000)
            })
        );
        for input in [
            "Aave withdraw",
            "can I withdraw all USDC from Aave",
            "Don't withdraw all USDC from Aave",
            "swap all USDC to aAvaUSDC",
            "swap all aAvaUSDC to WAVAX",
            "Aave withdraw all 1 USDC",
            "borrow all USDC from Aave",
            "Aave repay all USDC",
            "Aave supply 3.125 USDC",
            "Aave withdraw 00.2 USDC",
            "выведи USDC с Aave если 1",
            "withdraw 1 USDC from Aave to 0x1111111111111111111111111111111111111111",
        ] {
            assert_eq!(parse(input), None, "{input}")
        }
    }
    #[test]
    fn routing_preserves_size_direction_and_limits() {
        for input in [
            "swap 0.01 AVAX for USDT",
            "cambia 0,01 AVAX por USDT",
            "échange 0,01 AVAX contre USDT",
            "troque 0,01 AVAX por USDT",
            "tausche 0,01 AVAX gegen USDT",
            "давай обменяй 0,01 AVAX на USDT",
        ] {
            assert_eq!(
                parse(input),
                Some(Intent::Swap {
                    native: true,
                    output: "USDT",
                    size: Size::Exact(10_000_000_000_000_000),
                    bps: 50
                }),
                "{input}"
            )
        }
        for (text, share) in [
            ("half", 5000),
            ("половину", 5000),
            ("max", 10000),
            ("25.75%", 2575),
        ] {
            let cmd = format!("swap {text} of my WAVAX to BTC.b via uniswap with 1.15% slippage");
            assert_eq!(
                parse(&cmd),
                Some(Intent::Swap {
                    native: false,
                    output: "BTC.b",
                    size: Size::Share(share),
                    bps: 115
                })
            )
        }
        for input in [
            "swap 0 AVAX to USDT",
            "swap AVAX to USDC with 1% slippage",
            "swap 5 AVAX to native BTC.b",
            "swap 1 AVAX to ETH",
            "swap 5 AVAX to USDC.e",
            "swap 0.001 AVAX to WETH.e with 5.01% slippage",
            "swap all AVAX to USDT or USDC",
            "не свапни 1 AVAX на USDT",
            "swap 101% AVAX to USDT",
            "swap 1 USDC to WETH.e",
        ] {
            assert_eq!(parse(input), None, "{input}")
        }
    }
}
