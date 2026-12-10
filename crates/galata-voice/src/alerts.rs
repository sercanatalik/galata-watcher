//! An alert's script, and a health message's.
//!
//! An alert is said from its fields: its kind, market, side, size, price and
//! account. Four kinds keep what matters most only in their one line of
//! text: which way and how far a price moved, which side of a level was
//! crossed, how far a position is from liquidation, and which algo was
//! switched and to what. For those the line is read against the one layout
//! the watcher writes ([`detail`]); a line that is not exactly that layout, or
//! that disagrees with the alert's fields, adds nothing and the alert is said
//! from its fields alone. A health or host message has no fields and is said
//! as it is worded. Neither waits on anything: the words come from the phrase
//! banks alone.

use galata_watcher::alert::{self, Alert, Kind, Side};

use crate::say;
use crate::words::{Rng, Words};

/// A message the rules could not make a script of, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Unrecognised(pub String);

/// A kind's name as the phrase banks key it: `stop_loss`.
pub fn key(kind: Kind) -> String {
    serde_json::to_value(kind).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

/// The fixed line for a message that could not be read out.
pub fn unreadable(kind: Kind, words: &Words, rng: &mut Rng) -> String {
    let name = words.phrases.say(&format!("kind.{}", key(kind)), &[], rng).unwrap_or_else(|| "a message".into());
    words
        .phrases
        .say("unrecognised", &[("kind", name.clone())], rng)
        .unwrap_or_else(|| format!("{} arrived and could not be read out.", crate::words::capital(&name)))
}

/// Whether a kind is an alert said from its fields.
pub fn is_alert(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::TakeProfit
            | Kind::StopLoss
            | Kind::TriggerUnclassified
            | Kind::FillUnclassified
            | Kind::Liquidation
            | Kind::NearLiquidation
            | Kind::Level
            | Kind::PriceMove
            | Kind::AlgoTrade
            | Kind::AlgoSwitch
    )
}

/// Whether a kind is a health or host message, said as worded. A resync of
/// an algo's instrument is worded by health, so it is said the same way.
pub fn is_health(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::HealthFinding
            | Kind::HealthRecovered
            | Kind::HealthUnreadable
            | Kind::HealthReadable
            | Kind::HostStatus
            | Kind::HostFinding
            | Kind::HostRecovered
            | Kind::AlgoResync
    )
}

/// A figure as the watcher writes one: digits, grouped by commas, with at
/// most one point.
fn figure(s: &str) -> bool {
    !s.is_empty() && s.starts_with(|c: char| c.is_ascii_digit()) && s.bytes().all(|b| b.is_ascii_digit() || b == b',' || b == b'.') && s.matches('.').count() <= 1
}

/// `1.3%` as `1.3 percent`.
fn percent(s: &str) -> Option<String> {
    let n = s.strip_suffix('%')?;
    (figure(n) && !n.contains(',')).then(|| n.parse::<f64>().ok()).flatten().map(say::percent)
}

/// A name of one word: letters, digits, `_`, `-`, `.`, `:`.
fn name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 40 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
}

/// One line of a move alert:
/// `ETH up 1.3% to 3,412.5 (pinned 3,368.7), daily high 3,420`, as its
/// market, whether it rose, its change as said, its price as written, and
/// the day's high (its low, where it fell) where the line gives one.
fn moved(line: &str) -> Option<(&str, bool, String, &str, Option<&str>)> {
    let (head, tail) = line.split_once(" (pinned ")?;
    let (pinned, day) = tail.split_once(')')?;
    let mut parts = head.split(' ');
    let (market, dir, change, to, price) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || to != "to" || !name(market) || !figure(price) || !figure(pinned) {
        return None;
    }
    let up = match dir {
        "up" => true,
        "down" => false,
        _ => return None,
    };
    // A rise gives the day's high and a fall its low, never the other.
    let day = match day.strip_prefix(if up { ", daily high " } else { ", daily low " }) {
        Some(day) if figure(day) => Some(day),
        None if day.is_empty() => None,
        _ => return None,
    };
    Some((market, up, percent(change)?, price, day))
}

/// The day's low or high as slots' words: `daily low 60,210`.
fn daily(up: bool, day: &str, say: &impl Fn(&str, &mut Rng) -> String, rng: &mut Rng) -> String {
    format!("{} {day}", say(if up { "day.high" } else { "day.low" }, rng))
}

/// What an alert's one line of text adds to its fields, as slots; empty
/// unless the line is exactly the layout the watcher writes for that kind and
/// agrees with the fields.
///
/// - `price_move`: `dir`, `change` and `day` (the day's low where it fell,
///   its high where it rose), or `moves` where several moved;
/// - `level`: `cross`, above or below;
/// - `near_liquidation`: `away`, or `share` for an account as a whole;
/// - `liquidation` of an account as a whole: `share`, the share of it taken;
/// - `algo_switch`: `algo`, `state` and `by`.
pub fn detail(a: &Alert, words: &Words, rng: &mut Rng) -> Vec<(&'static str, String)> {
    let say = |k: &str, rng: &mut Rng| words.phrases.say(k, &[], rng).unwrap_or_default();
    let price = a.price.map(alert::amount);
    let text = a.text.trim();
    let found = match a.kind {
        Kind::PriceMove if !a.market.is_empty() => (|| {
            let (market, up, change, to, day) = moved(text)?;
            (market == a.market && Some(to) == price.as_deref()).then(|| {
                vec![
                    ("dir", say(if up { "move.up" } else { "move.down" }, rng)),
                    ("change", change),
                    ("day", day.map(|d| daily(up, d, &say, rng)).unwrap_or_default()),
                ]
            })
        })(),
        Kind::PriceMove => (|| {
            let lines: Vec<_> = text.lines().map(moved).collect::<Option<_>>()?;
            if !(2..=8).contains(&lines.len()) {
                return None;
            }
            let said: Vec<String> = lines
                .into_iter()
                .map(|(market, up, change, to, day)| {
                    let said = format!("{} {} {change} to {to}", words.names.market(market), say(if up { "move.up" } else { "move.down" }, rng));
                    match day {
                        Some(d) => format!("{said}, {}", daily(up, d, &say, rng)),
                        None => said,
                    }
                })
                .collect();
            // Each market is a clause with commas of its own.
            let (last, rest) = said.split_last()?;
            Some(vec![("moves", format!("{}; and {last}", rest.join("; ")))])
        })(),
        Kind::Level => (|| {
            let line = text.strip_prefix(a.market.as_str())?.strip_prefix(" crossed ")?;
            // An owner's note may follow the price; it is not read out.
            let line = line.split_once(": ").map_or(line, |(head, _)| head);
            let (word, at) = line.split_once(' ')?;
            let key = match word {
                "above" => "cross.above",
                "below" => "cross.below",
                _ => return None,
            };
            (!a.market.is_empty() && Some(at) == price.as_deref()).then(|| vec![("cross", say(key, rng))])
        })(),
        Kind::NearLiquidation if !a.market.is_empty() => (|| {
            let (head, figures) = text.split_once(": mark ")?;
            let (market, _account) = head.split_once(" near liquidation on ")?;
            let mut parts = figures.split(", ");
            let (mark, liquidation, away) = (parts.next()?, parts.next()?.strip_prefix("liquidation ")?, parts.next()?.strip_suffix(" away")?);
            (parts.next().is_none() && market == a.market && Some(mark) == price.as_deref() && figure(liquidation)).then_some(())?;
            Some(vec![("away", percent(away)?)])
        })(),
        Kind::NearLiquidation => (|| {
            let (head, figures) = text.split_once(" near liquidation: value ")?;
            let mut parts = figures.split(", ");
            let (value, margin, share) = (parts.next()?, parts.next()?.strip_prefix("net maintenance margin ")?, parts.next()?.strip_suffix(" of value")?);
            (parts.next().is_none() && name(head) && figure(value) && figure(margin)).then_some(())?;
            Some(vec![("share", percent(share)?)])
        })(),
        Kind::Liquidation if a.market.is_empty() => (|| {
            // `[late: happened …] ` comes first on a late one.
            let line = match text.strip_prefix("[late: ") {
                Some(rest) => rest.split_once("] ")?.1,
                None => text,
            };
            let (head, taken) = line.split_once(" LIQUIDATED: ")?;
            let share = taken.split_once(": ").map_or(taken, |(share, _)| share).strip_suffix(" taken")?;
            name(head).then_some(())?;
            Some(vec![("share", percent(share)?)])
        })(),
        Kind::AlgoSwitch => (|| {
            let mut parts = text.split(' ');
            let (algo, state) = (parts.next()?, parts.next()?);
            let key = match state {
                "enabled" => "switch.on",
                "disabled" => "switch.off",
                _ => return None,
            };
            let by = match (parts.next(), parts.next(), parts.next()) {
                (None, ..) => String::new(),
                (Some("by"), Some(who), None) if name(who) => who.to_string(),
                _ => return None,
            };
            name(algo).then(|| vec![("algo", algo.to_string()), ("state", say(key, rng)), ("by", by)])
        })(),
        _ => None,
    };
    found.unwrap_or_default()
}

/// An alert's script: from its fields, with what [`detail`] reads of its
/// line.
pub fn alert(a: &Alert, words: &Words, rng: &mut Rng) -> Result<String, Unrecognised> {
    if !is_alert(a.kind) {
        return Err(Unrecognised(format!("{} is not an alert said from its fields", key(a.kind))));
    }
    let say = |k: &str, rng: &mut Rng| words.phrases.say(k, &[], rng).unwrap_or_default();
    // A liquidation that sells closes a long; a position near liquidation
    // that was bought is one.
    let position = a.side.map(|s| match (a.kind, s) {
        (Kind::Liquidation, Side::Sell) | (Kind::NearLiquidation, Side::Buy) => say("position.long", rng),
        _ => say("position.short", rng),
    });
    let side = a.side.map(|s| say(if s == Side::Buy { "side.buy" } else { "side.sell" }, rng));
    let mut slots = vec![
        ("market", if a.market.is_empty() { String::new() } else { words.names.market(&a.market) }),
        ("account", a.account.as_deref().map(|p| words.names.account(p)).unwrap_or_default()),
        ("side", side.unwrap_or_default()),
        ("position", position.unwrap_or_default()),
        ("size", a.size.map(alert::amount).unwrap_or_default()),
        ("price", a.price.map(alert::amount).unwrap_or_default()),
    ];
    slots.extend(detail(a, words, rng));
    let kind = key(a.kind);
    // The fullest phrasing the alert can fill: one that says what its line
    // adds, before one from its fields alone.
    let said = ["", ".market", ".several", ".account", ".bare"]
        .iter()
        .flat_map(|suffix| [format!("{kind}{suffix}.detail"), format!("{kind}{suffix}")])
        .find_map(|k| words.phrases.say(&k, &slots, rng))
        .ok_or_else(|| Unrecognised(format!("no phrase for a {kind} alert with these fields")))?;
    if !a.late {
        return Ok(said);
    }
    let minutes = a.detected_ms.saturating_sub(a.event_ms) / 60_000;
    let late = if minutes >= 1 {
        words.phrases.say("late", &[("minutes", minutes.to_string())], rng)
    } else {
        words.phrases.say("late.just", &[], rng)
    };
    Ok(format!("{said} {}", late.unwrap_or_else(|| "This happened earlier.".into())))
}

/// A health or host message's script: its plain wording, each line a
/// sentence, with a market's ticker said by its name.
pub fn health(kind: Kind, text: &str, words: &Words, rng: &mut Rng) -> Result<String, Unrecognised> {
    if kind == Kind::HostStatus {
        // The hourly status is a table of figures, which is not a sentence.
        return words.phrases.say("host_status", &[], rng).ok_or_else(|| Unrecognised("no phrase for the host status".into()));
    }
    let sentences: Vec<String> = text
        .lines()
        .map(|line| {
            let line: String = line.chars().filter(|c| !matches!(c, '⚠' | '\u{fe0f}' | '✅' | '🟢' | '🔴' | '🟡')).collect();
            line.split_whitespace()
                .map(|word| {
                    let bare = word.trim_end_matches([',', '.', ':', ';']);
                    let tail = &word[bare.len()..];
                    let ticker = bare.len() >= 2 && bare.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
                    if ticker { format!("{}{tail}", words.names.market(bare)) } else { word.to_string() }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|line| !line.is_empty())
        .map(|line| if line.ends_with(['.', '!', '?']) { line } else { format!("{line}.") })
        .collect();
    if sentences.is_empty() {
        return Err(Unrecognised("a health message with no words".into()));
    }
    Ok(sentences.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn words() -> Words {
        Words::built_in()
    }

    /// A placeholder alert: the account and every figure are invented.
    fn an(kind: Kind, market: &str, side: Option<Side>, size: Option<&str>, price: Option<&str>, account: Option<&str>) -> Alert {
        Alert {
            id: "a-1".into(),
            kind,
            market: market.into(),
            side,
            size: size.map(|s| s.parse::<Decimal>().unwrap()),
            price: price.map(|s| s.parse::<Decimal>().unwrap()),
            event_ms: 1_700_000_000_000,
            detected_ms: 1_700_000_000_500,
            late: false,
            text: "a line in no known layout is never read".into(),
            html: None,
            account: account.map(str::to_string),
            standing: None,
        }
    }

    /// Every phrasing an alert can draw, over many seeds.
    fn every(a: &Alert) -> Vec<String> {
        let w = words();
        let mut out: Vec<String> = (0..60).map(|seed| alert(a, &w, &mut Rng::new(seed)).unwrap()).collect();
        out.sort();
        out.dedup();
        out
    }

    fn all_say(a: &Alert, parts: &[&str]) {
        for said in every(a) {
            for part in parts {
                assert!(said.contains(part), "`{part}` missing from: {said}");
            }
            assert!(!said.contains('{') && !said.contains('[') && !said.contains("  "), "{said}");
            assert!(!said.contains("never read"), "{said}");
        }
    }

    #[test]
    fn a_stop_loss_fill() {
        let a = an(Kind::StopLoss, "ETH", Some(Side::Sell), Some("0.5"), Some("2900"), Some("hyperliquid/example"));
        all_say(&a, &["top-loss", "Ethereum", "example", "sold 0.5 at 2,900"]);
        assert!(every(&a).contains(&"Stop-loss on Ethereum filled on example: sold 0.5 at 2,900.".to_string()));
    }

    #[test]
    fn a_take_profit_fill() {
        let a = an(Kind::TakeProfit, "xyz:GOLD", Some(Side::Sell), Some("0.25"), Some("4100"), Some("hyperliquid/example"));
        all_say(&a, &["ake-profit", "old", "example", "sold 0.25 at 4,100"]);
    }

    #[test]
    fn a_fill_without_an_account_names_none() {
        let a = an(Kind::StopLoss, "BTC", Some(Side::Sell), Some("0.5"), Some("61240"), None);
        all_say(&a, &["Bitcoin", "sold 0.5 at 61,240"]);
        assert!(every(&a).iter().all(|s| !s.contains(" on .") && !s.contains("on :")));
    }

    #[test]
    fn unclassified_fills() {
        all_say(&an(Kind::TriggerUnclassified, "BTC", Some(Side::Buy), Some("0.1"), Some("60000"), Some("v/example")), &["trigger order", "Bitcoin", "example", "bought 0.1 at 60,000"]);
        all_say(&an(Kind::FillUnclassified, "BTC", Some(Side::Buy), Some("0.1"), Some("60000"), None), &["fill on Bitcoin", "bought 0.1 at 60,000"]);
    }

    #[test]
    fn a_liquidation() {
        // Selling closes a long.
        let a = an(Kind::Liquidation, "xyz:AMD", Some(Side::Sell), Some("12.5"), Some("447.24"), Some("hyperliquid/example"));
        all_say(&a, &["iquidat", "A M D", "long", "example", "12.5 at 447.24"]);
        let short = an(Kind::Liquidation, "BTC", Some(Side::Buy), Some("0.1"), Some("60000"), None);
        all_say(&short, &["Bitcoin", "short", "0.1 at 60,000"]);
        // As the stream reports one before its fills are known.
        all_say(&an(Kind::Liquidation, "", None, None, None, Some("hyperliquid/example")), &["Liquidation on example"]);
        all_say(&an(Kind::Liquidation, "BTC", None, None, None, None), &["Liquidation on Bitcoin"]);
        all_say(&an(Kind::Liquidation, "", None, None, None, None), &["liquidated"]);
        // A share of an account taken, as the ledger records it: the share is
        // said, the instruments are not.
        let mut taken = an(Kind::Liquidation, "", None, None, None, Some("derive-xyz/example"));
        taken.text = "example LIQUIDATED: 12.5% taken: ETH-PERP, ETH-20261225-4000-C and 3 more".into();
        all_say(&taken, &["example", "12.5 percent", "taken"]);
        assert!(every(&taken).iter().all(|said| !said.contains("PERP")));
        taken.text = "[late: happened 2026-12-04 10:00 UTC] example LIQUIDATED: 10% taken".into();
        all_say(&taken, &["10 percent"]);
        // An auction's opening states no share.
        taken.text = "example LIQUIDATION OPENED: the venue opened an auction on the subaccount".into();
        all_say(&taken, &["Liquidation on example"]);
    }

    #[test]
    fn near_liquidation() {
        let a = an(Kind::NearLiquidation, "BTC", Some(Side::Buy), None, Some("97000"), Some("hyperliquid/example"));
        all_say(&a, &["Bitcoin", "liquidation", "example", "mark 97,000"]);
        all_say(&an(Kind::NearLiquidation, "", None, None, None, Some("hyperliquid/example")), &["example", "liquidation"]);
    }

    #[test]
    fn a_call_level() {
        all_say(&an(Kind::Level, "xyz:SILVER", None, None, Some("31.5"), None), &["ilver", "level", "31.5"]);
    }

    #[test]
    fn a_price_move() {
        all_say(&an(Kind::PriceMove, "BTC", None, None, Some("60350"), None), &["Bitcoin", "60,350"]);
        all_say(&an(Kind::PriceMove, "", None, None, None, None), &["everal markets"]);
    }

    fn with(mut a: Alert, text: &str) -> Alert {
        a.text = text.into();
        a
    }

    fn only_fields(a: &Alert) {
        assert!(detail(a, &words(), &mut Rng::new(1)).is_empty(), "{}", a.text);
    }

    #[test]
    fn a_price_move_says_which_way_and_how_far() {
        let a = an(Kind::PriceMove, "BTC", None, None, Some("60350"), None);
        all_say(&with(a.clone(), "BTC down 1.1% to 60,350 (pinned 61,000)"), &["Bitcoin", "down 1.1 percent", "60,350"]);
        all_say(&with(a.clone(), "BTC up 1.0% to 60,350 (pinned 59,750)"), &["Bitcoin", "up 1 percent", "60,350"]);
        // The day's low where it fell, its high where it rose.
        let fell = with(a.clone(), "BTC down 1.1% to 60,350 (pinned 61,000), daily low 60,210");
        all_say(&fell, &["Bitcoin is down 1.1 percent to 60,350, daily low 60,210."]);
        let rose = with(a.clone(), "BTC up 1.0% to 60,350 (pinned 59,750), daily high 60,900");
        all_say(&rose, &["Bitcoin is up 1 percent to 60,350, daily high 60,900."]);
        for said in every(&with(a.clone(), "BTC down 1.1% to 60,350 (pinned 61,000)")) {
            assert!(!said.contains("61,000"), "{said}");
        }
        // Another market's line, another price, or another layout adds nothing.
        for text in [
            "ETH down 1.1% to 60,350 (pinned 61,000)",
            "BTC down 1.1% to 60,351 (pinned 61,000)",
            "BTC sideways 1.1% to 60,350 (pinned 61,000)",
            "BTC down 1.1% to 60,350",
            "BTC down lots to 60,350 (pinned 61,000)",
            "BTC down 1.1% to 60,350 (pinned 61,000) and more",
            "BTC down 1.1% to 60,350 (pinned 61,000), daily high 62,000",
            "BTC down 1.1% to 60,350 (pinned 61,000), daily low lots",
            "BTC down 1.1% to 60,350 (pinned 61,000)\nETH up 1.3% to 3,412.5 (pinned 3,368.7)",
        ] {
            let a = with(a.clone(), text);
            only_fields(&a);
            all_say(&a, &["Bitcoin", "60,350"]);
        }
    }

    #[test]
    fn several_moves_are_each_named_with_their_way_and_size() {
        let a = an(Kind::PriceMove, "", None, None, None, None);
        all_say(
            &with(a.clone(), "ETH up 1.3% to 3,412.5 (pinned 3,368.7)\nBTC down 1.1% to 60,350 (pinned 61,000)"),
            &["Ethereum up 1.3 percent to 3,412.5; and Bitcoin down 1.1 percent to 60,350."],
        );
        all_say(
            &with(a.clone(), "ETH up 1.3% to 3,412.5 (pinned 3,368.7), daily high 3,420\nBTC down 1.1% to 60,350 (pinned 61,000), daily low 60,210"),
            &["Ethereum up 1.3 percent to 3,412.5, daily high 3,420; and Bitcoin down 1.1 percent to 60,350, daily low 60,210."],
        );
        let unread = with(a, "ETH up 1.3% to 3,412.5 (pinned 3,368.7)\nsomething else");
        only_fields(&unread);
        all_say(&unread, &["everal markets"]);
    }

    #[test]
    fn a_call_level_says_which_side_was_crossed() {
        let a = an(Kind::Level, "xyz:SILVER", None, None, Some("31.5"), None);
        all_say(&with(a.clone(), "xyz:SILVER crossed above 31.5"), &["ilver", "above", "31.5"]);
        let noted = with(a.clone(), "xyz:SILVER crossed below 31.5: a note that is not read out");
        all_say(&noted, &["ilver", "below", "31.5"]);
        assert!(every(&noted).iter().all(|s| !s.contains("note")));
        for text in ["xyz:SILVER crossed over 31.5", "xyz:GOLD crossed above 31.5", "xyz:SILVER crossed above 32", "crossed above 31.5"] {
            let a = with(a.clone(), text);
            only_fields(&a);
            all_say(&a, &["ilver", "31.5"]);
        }
    }

    #[test]
    fn near_liquidation_says_how_far() {
        let a = an(Kind::NearLiquidation, "BTC", Some(Side::Buy), None, Some("97000"), Some("hyperliquid/example"));
        let near = with(a.clone(), "BTC near liquidation on example: mark 97,000, liquidation 90,000, 7.2% away");
        all_say(&near, &["Bitcoin", "example", "7.2 percent"]);
        for text in [
            "BTC near liquidation on example: mark 96,000, liquidation 90,000, 7.2% away",
            "ETH near liquidation on example: mark 97,000, liquidation 90,000, 7.2% away",
            "BTC near liquidation on example: mark 97,000, liquidation 90,000, close",
            "BTC near liquidation on example: mark 97,000, liquidation 90,000, 7.2% away, more",
        ] {
            only_fields(&with(a.clone(), text));
        }
        // An account as a whole: its margin as a share of its value, and
        // neither figure.
        let whole = with(
            an(Kind::NearLiquidation, "", None, None, None, Some("derive/example")),
            "example near liquidation: value 10,000, net maintenance margin 1,200, 12% of value",
        );
        all_say(&whole, &["example", "12 percent"]);
        assert!(every(&whole).iter().all(|s| !s.contains("10,000") && !s.contains("1,200")));
    }

    #[test]
    fn an_algo_switch_says_which_algo_and_which_way() {
        let a = an(Kind::AlgoSwitch, "", None, None, None, Some("hyperliquid/example"));
        all_say(&with(a.clone(), "algo1 disabled by operator"), &["algo1", "off", "operator"]);
        all_say(&with(a.clone(), "algo1 enabled"), &["algo1", "on"]);
        assert!(every(&with(a.clone(), "algo1 enabled")).iter().all(|s| !s.contains(" by")));
        for text in ["algo1 paused by operator", "algo1 disabled by two words", "algo1 disabled operator", "an algo disabled", ""] {
            let a = with(a.clone(), text);
            only_fields(&a);
            all_say(&a, &["lgo", "example"]);
        }
    }

    #[test]
    fn an_algo_trade() {
        let a = an(Kind::AlgoTrade, "HYPE", Some(Side::Buy), Some("15.61"), Some("64.04"), Some("hyperliquid/example"));
        all_say(&a, &["lgo", "example", "bought 15.61 Hype at 64.04"]);
    }

    #[test]
    fn an_algo_switch() {
        all_say(&an(Kind::AlgoSwitch, "", None, None, None, Some("hyperliquid/example")), &["lgo", "example"]);
        all_say(&an(Kind::AlgoSwitch, "", None, None, None, None), &["algo was switched"]);
    }

    #[test]
    fn a_late_alert_says_it_happened_earlier() {
        let mut a = an(Kind::StopLoss, "BTC", Some(Side::Sell), Some("0.5"), Some("61240"), None);
        a.late = true;
        a.detected_ms = a.event_ms + 7 * 60_000 + 20_000;
        all_say(&a, &["Bitcoin", "sold 0.5 at 61,240", "7 minutes", "ate"]);
        a.detected_ms = a.event_ms + 20_000;
        all_say(&a, &["earlier", "ate"]);
    }

    #[test]
    fn the_same_seed_says_the_same_and_seeds_differ_in_wording_only() {
        let a = an(Kind::StopLoss, "ETH", Some(Side::Sell), Some("0.5"), Some("2900"), Some("hyperliquid/example"));
        let w = words();
        assert_eq!(alert(&a, &w, &mut Rng::new(5)).unwrap(), alert(&a, &w, &mut Rng::new(5)).unwrap());
        assert!(every(&a).len() > 1);
    }

    #[test]
    fn a_summary_is_not_an_alert() {
        assert!(alert(&an(Kind::PnlSummary, "", None, None, None, None), &words(), &mut Rng::new(1)).is_err());
    }

    #[test]
    fn a_health_message_is_said_as_worded() {
        let w = words();
        let mut rng = Rng::new(1);
        assert_eq!(health(Kind::HealthRecovered, "galata-markets recovered", &w, &mut rng).unwrap(), "galata-markets recovered.");
        assert_eq!(
            health(Kind::HostFinding, "⚠️ host: Data volume 93% used\nexpected at most 90%", &w, &mut rng).unwrap(),
            "host: Data volume 93% used. expected at most 90%."
        );
        assert_eq!(
            health(Kind::HealthFinding, "capture:example: no BTC trades for 12m", &w, &mut rng).unwrap(),
            "capture:example: no Bitcoin trades for 12m."
        );
        assert!(health(Kind::HealthFinding, " \n", &w, &mut rng).is_err());
    }

    #[test]
    fn the_hourly_host_status_is_one_line_not_a_table() {
        let said = health(Kind::HostStatus, "host · 09:00\nRAM 12G/64G 19%\nLoad 1.0 1.2 1.1 /18c", &words(), &mut Rng::new(1)).unwrap();
        assert!(!said.contains("RAM") && !said.contains("19"), "{said}");
    }

    #[test]
    fn the_unreadable_line_names_the_kind() {
        assert_eq!(unreadable(Kind::PnlSummary, &words(), &mut Rng::new(1)), "A P and L summary arrived and could not be read out.");
        assert_eq!(unreadable(Kind::OptionsDigest, &words(), &mut Rng::new(1)), "An options digest arrived and could not be read out.");
    }
}
