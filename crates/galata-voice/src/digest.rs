//! The daily digest's script: counts and extremes, not a list.
//!
//! The digest lists every open position under its account. The script says
//! how many positions are open over how many accounts, the best and the
//! worst over 24 hours, how many have no stop-loss, the position closest to
//! liquidation where one is within 50%, the armed call levels and the alerts
//! since the last digest. It names no position for lacking a stop-loss.

use crate::alerts::Unrecognised;
use crate::say::{self, Dir};
use crate::summary::{Fact, Figure, Plan, Said};
use crate::words::{Rng, Words};

/// A position is said to be near liquidation within this distance, percent.
pub const NEAR_PCT: f64 = 50.0;

/// One open position as the digest lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Position {
    pub name: String,
    /// Its PnL over 24 hours.
    pub day: Option<f64>,
    pub stop: bool,
    /// How far it is from liquidation, in percent.
    pub liquidation: Option<f64>,
}

/// What the rules read from a digest.
#[derive(Debug, Clone, PartialEq)]
pub struct Digest {
    pub accounts: usize,
    pub positions: Vec<Position>,
    pub levels: u64,
    pub alerts: u64,
    pub undelivered: u64,
}

fn mark(cell: &str) -> Option<bool> {
    match cell {
        "✓" => Some(true),
        "✗" => Some(false),
        _ => None,
    }
}

/// Read the digest, accounting for every line.
pub fn parse(text: &str) -> Result<Digest, Unrecognised> {
    let bad = |line: &str| Unrecognised(format!("digest: line `{line}`"));
    let mut lines = text.lines();
    let heading = lines.next().unwrap_or_default();
    if !heading.starts_with("Daily digest, ") {
        return Err(bad(heading));
    }
    let mut out = Digest { accounts: 0, positions: Vec::new(), levels: 0, alerts: 0, undelivered: 0 };
    // Where the digest is: 0 before the positions, 1 expecting the table's
    // header, 2 within the table, 3 after it.
    let mut stage = 0;
    let (mut seen_positions, mut seen_levels, mut seen_alerts) = (false, false, false);
    let mut open_account: Option<&str> = None;
    for line in lines {
        let cells: Vec<&str> = line.split_whitespace().collect();
        if stage == 1 {
            if cells != ["Δ", "24h", "SL", "TP", "Liq"] {
                return Err(bad(line));
            }
            stage = 2;
            continue;
        }
        if stage == 2 && line.starts_with(' ') {
            // name… Δ 24h SL TP Liq
            if cells.len() < 6 {
                return Err(bad(line));
            }
            let (name, rest) = cells.split_at(cells.len() - 5);
            let amount = |cell: &str| if cell == "n/a" { Ok(None) } else { say::amount(cell).map(Some).ok_or_else(|| bad(line)) };
            amount(rest[0])?;
            let day = amount(rest[1])?;
            let stop = mark(rest[2]).ok_or_else(|| bad(line))?;
            mark(rest[3]).ok_or_else(|| bad(line))?;
            let liquidation = match rest[4] {
                "–" => None,
                pct => Some(pct.strip_suffix('%').and_then(|p| p.replace(',', "").parse::<f64>().ok()).ok_or_else(|| bad(line))?),
            };
            out.positions.push(Position { name: name.join(" "), day, stop, liquidation });
            open_account = None;
            continue;
        }
        if let Some(account) = open_account {
            // A line where an account's name would be, with no position
            // under it.
            return Err(bad(account));
        }
        if line == "No open positions." && stage == 0 {
            (stage, seen_positions) = (3, true);
        } else if line == "Open positions:" && stage == 0 {
            (stage, seen_positions) = (1, true);
        } else if let Some(rest) = line.strip_prefix("Armed call levels: ") {
            out.levels = rest.parse().map_err(|_| bad(line))?;
            (stage, seen_levels) = (3, true);
        } else if let Some(rest) = line.strip_prefix("Alerts since the last digest: ") {
            let (count, undelivered) = match rest.split_once(" (") {
                Some((count, tail)) => (count, Some(tail.strip_suffix(" not delivered)").ok_or_else(|| bad(line))?)),
                None => (rest, None),
            };
            out.alerts = count.parse().map_err(|_| bad(line))?;
            out.undelivered = undelivered.map(|u| u.parse().map_err(|_| bad(line))).transpose()?.unwrap_or(0);
            (stage, seen_alerts) = (3, true);
        } else if line.trim_start_matches(['⚠', '\u{fe0f}', ' ']).starts_with("No stop-loss: ") && line.starts_with('⚠') {
            stage = 3;
        } else if stage == 2 && !cells.is_empty() {
            out.accounts += 1;
            open_account = Some(line);
        } else {
            return Err(bad(line));
        }
    }
    if let Some(account) = open_account {
        return Err(bad(account));
    }
    if stage == 1 || !(seen_positions && seen_levels && seen_alerts) {
        return Err(Unrecognised("digest: a part of it is missing".into()));
    }
    Ok(out)
}

/// What the digest's script says.
pub fn plan(text: &str, words: &Words, rng: &mut Rng) -> Result<Plan, Unrecognised> {
    let d = parse(text)?;
    let p = &words.phrases;
    let say_key = |key: &str, slots: &[(&str, String)], rng: &mut Rng| -> Result<String, Unrecognised> {
        p.say(key, slots, rng).ok_or_else(|| Unrecognised(format!("digest: no phrase under `{key}`")))
    };
    let dir_word = |d: Dir, rng: &mut Rng| p.say(if d == Dir::Up { "dir.up" } else { "dir.down" }, &[], rng).unwrap_or_default();
    let negligible = |rng: &mut Rng| p.say("amount.negligible", &[], rng).unwrap_or_else(|| "next to nothing".into());
    let counted = |key: &str, n: u64, rng: &mut Rng| -> Result<String, Unrecognised> {
        match n {
            0 => say_key(&format!("{key}.none"), &[], rng),
            1 => say_key(&format!("{key}.one"), &[], rng),
            n => say_key(key, &[("count", say::count(n))], rng),
        }
    };

    // The counts open the script and close it, in the rules' own words.
    let mut before = vec![say_key("digest.open", &[], rng)?];
    let mut body = Vec::new();
    let mut after = Vec::new();
    let mut facts = Vec::new();
    let n = d.positions.len() as u64;
    if n == 0 {
        before.push(say_key("digest.none", &[], rng)?);
    } else {
        before.push(match (n, d.accounts) {
            (1, _) => say_key("digest.holding.one", &[], rng)?,
            (n, 1) => say_key("digest.holding.one_account", &[("positions", say::count(n))], rng)?,
            (n, accounts) => say_key("digest.holding", &[("positions", say::count(n)), ("accounts", say::count(accounts as u64))], rng)?,
        });
        // The best and the worst over 24 hours: the best only where it
        // gained, the worst only where it lost.
        let by_day = |a: &&Position, b: &&Position| a.day.partial_cmp(&b.day).unwrap_or(std::cmp::Ordering::Equal);
        let valued: Vec<&Position> = d.positions.iter().filter(|x| x.day.is_some()).collect();
        let best = valued.iter().copied().max_by(by_day).filter(|x| x.day.is_some_and(|v| v > 0.0));
        let worst = valued.iter().copied().min_by(by_day).filter(|x| x.day.is_some_and(|v| v < 0.0));
        for (key, note, found) in [("digest.best", "the best position over twenty-four hours", best), ("digest.worst", "the worst position over twenty-four hours", worst)] {
            let Some(found) = found else { continue };
            let v = found.day.unwrap_or(0.0);
            let position = words.names.market(&found.name);
            let amount = say::money(v);
            let dir = Dir::of(v);
            let slots = [("position", position.clone()), ("dir", dir_word(dir, rng)), ("amount", amount.clone().unwrap_or_else(|| negligible(rng)))];
            body.push(say_key(key, &slots, rng)?);
            facts.push(Fact { subject: position, figure: Figure::Move, said: amount.clone(), dir: amount.as_ref().map(|_| dir), note });
        }
        // The stops, as a number: no position is named for lacking one.
        let unstopped = d.positions.iter().filter(|x| !x.stop).count() as u64;
        after.push(if unstopped == n && n > 1 {
            say_key("digest.stops.none", &[], rng)?
        } else {
            match unstopped {
                0 => say_key("digest.stops.all", &[], rng)?,
                1 => say_key("digest.stops.one", &[], rng)?,
                k => say_key("digest.stops.some", &[("count", say::count(k))], rng)?,
            }
        });
        // The nearest liquidation, where one is within 50%.
        let near = d
            .positions
            .iter()
            .filter(|x| x.liquidation.is_some_and(|l| l <= NEAR_PCT))
            .min_by(|a, b| a.liquidation.partial_cmp(&b.liquidation).unwrap_or(std::cmp::Ordering::Equal));
        if let Some(near) = near {
            let percent = say::one_decimal(near.liquidation.unwrap_or(0.0).round());
            after.push(say_key("digest.near", &[("position", words.names.market(&near.name)), ("percent", percent)], rng)?);
        }
    }
    after.push(counted("digest.levels", d.levels, rng)?);
    after.push(counted("digest.alerts", d.alerts, rng)?);
    if d.undelivered > 0 {
        after.push(say_key("digest.undelivered", &[("count", say::count(d.undelivered))], rng)?);
    }
    Ok(Plan { before, body, after, facts, mood: None, said: Said::Always })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words() -> Words {
        Words::built_in()
    }

    /// A digest of invented accounts, positions and figures: twelve
    /// positions over three accounts, none with a stop-loss.
    const TWELVE: &str = "Daily digest, 2026-01-15\n\
Open positions:\n\
Δ 24h SL TP Liq\n\
book-a\n ETH 2800P +$12.0k -$420 ✗ ✗ 38%\n ETH 3400C -$4,000 -$30 ✗ ✗ –\n ETH 3600C +$15.0k -$20 ✗ ✗ –\n ETH 4000C +$2,000 -$60 ✗ ✗ –\n\
book-b\n BTC +$50.0k +$3,420 ✗ ✗ –\n xyz:NVDA -$9,000 -$1,580 ✗ ✗ 72%\n\
book-c\n BTC -$90 +$4 ✗ ✗ 11,000%\n ETH -$80 -$3 ✗ ✗ 12,000%\n HYPE +$70 +$6 ✗ ✗ –\n xyz:AMD +$60 +$2 ✗ ✗ –\n xyz:GOLD +$50 +$1 ✗ ✗ –\n xyz:SILVER +$40 n/a ✗ ✗ –\n\
⚠️ No stop-loss: book-a ETH 2800P, book-a ETH 3400C, book-b BTC, book-b xyz:NVDA\n\
Armed call levels: 4\n\
Alerts since the last digest: 128";

    fn every(text: &str) -> Vec<String> {
        (0..60).map(|seed| plan(text, &words(), &mut Rng::new(seed)).unwrap().by_phrases()).collect()
    }

    fn all_say(text: &str, parts: &[&str], never: &[&str]) {
        for said in every(text) {
            for part in parts {
                assert!(said.contains(part), "`{part}` missing: {said}");
            }
            for part in never {
                assert!(!said.contains(part), "`{part}` said: {said}");
            }
            assert!(!said.contains('{') && !said.contains("  ") && !said.contains('+') && !said.contains('$'), "{said}");
        }
    }

    #[test]
    fn the_digest_is_read_whole() {
        let d = parse(TWELVE).unwrap();
        assert_eq!((d.accounts, d.positions.len(), d.levels, d.alerts, d.undelivered), (3, 12, 4, 128, 0));
        assert_eq!(d.positions[0], Position { name: "ETH 2800P".into(), day: Some(-420.0), stop: false, liquidation: Some(38.0) });
        assert_eq!(d.positions[6].liquidation, Some(11_000.0));
        assert_eq!(d.positions[11].day, None);
    }

    #[test]
    fn it_counts_and_gives_the_best_and_the_worst() {
        all_say(TWELVE, &["12 positions", "3 accounts", "itcoin", "3k", "vidia", "2k", "4 call levels", "128 alerts"], &["3,420", "1,580", "Hype", "silver"]);
    }

    #[test]
    fn none_has_a_stop_and_none_is_named_for_it() {
        for said in every(TWELVE) {
            assert!(said.contains("None of them has a stop-loss") || said.contains("Not one has a stop"), "{said}");
            // The 3400 call is neither best, worst nor near liquidation: it
            // appears in the digest only as unstopped, and is never said.
            assert!(!said.contains("3400"), "{said}");
        }
    }

    #[test]
    fn some_without_a_stop_are_a_number() {
        let text = TWELVE.replacen("+$3,420 ✗ ✗", "+$3,420 ✓ ✗", 1).replacen("-$1,580 ✗ ✗", "-$1,580 ✓ ✓", 1);
        all_say(&text, &["10 "], &["None of them", "Not one"]);
        let one = "Daily digest, 2026-01-15\nOpen positions:\nΔ 24h SL TP Liq\nbook-a\n BTC +$50.0k +$3,420 ✗ ✗ –\n ETH +$5,000 +$20 ✓ ✗ –\nArmed call levels: 1\nAlerts since the last digest: 1";
        all_say(one, &["One of them has no stop-loss", "2 positions", "one account", "One call level", "One alert"], &[]);
        let all = one.replace("+$3,420 ✗", "+$3,420 ✓");
        all_say(&all, &["Every position has a stop-loss"], &[]);
    }

    #[test]
    fn the_nearest_liquidation_within_fifty_percent_is_said() {
        // The 2800 put is 38% away; Nvidia at 72% is not near.
        all_say(TWELVE, &["he Ethereum 2800 put", "38 percent"], &["72 percent", "11,000", "11000"]);
    }

    #[test]
    fn a_distant_liquidation_is_not_mentioned() {
        let text = TWELVE.replace("✗ ✗ 38%", "✗ ✗ 51%");
        all_say(&text, &[], &["iquidation", "51 percent", "72 percent"]);
    }

    #[test]
    fn no_positions_and_undelivered_alerts() {
        let text = "Daily digest, 2026-01-15\nNo open positions.\nArmed call levels: 0\nAlerts since the last digest: 7 (2 not delivered)";
        all_say(text, &["No call levels armed", "7 alerts", "2 of those were not delivered"], &["stop-loss"]);
        for said in every(text) {
            assert!(said.contains("Nothing open") || said.contains("No open positions"), "{said}");
        }
        assert!(plan(text, &words(), &mut Rng::new(1)).unwrap().facts.is_empty());
    }

    #[test]
    fn the_model_is_given_the_best_and_the_worst_only() {
        let p = plan(TWELVE, &words(), &mut Rng::new(1)).unwrap();
        let shown: Vec<(&str, Option<&str>, Option<Dir>)> = p.facts.iter().map(|f| (f.subject.as_str(), f.said.as_deref(), f.dir)).collect();
        assert_eq!(shown, [("Bitcoin", Some("3k"), Some(Dir::Up)), ("Nvidia", Some("2k"), Some(Dir::Down))]);
        // With the model's body, the counts still open and close the script.
        let said = p.with_body("Bitcoin did the work, up [f1], while Nvidia gave back [f2].");
        assert!(said.contains("12 positions") && said.contains("128 alerts") && said.contains("did the work"), "{said}");
        assert!(!said.contains("Best of the day") && !said.contains("did best"), "{said}");
    }

    #[test]
    fn a_day_with_no_loser_names_no_worst() {
        let text = "Daily digest, 2026-01-15\nOpen positions:\nΔ 24h SL TP Liq\nbook-a\n BTC +$50.0k +$3,420 ✓ ✗ –\n ETH +$5,000 +$20 ✓ ✗ –\nArmed call levels: 2\nAlerts since the last digest: 3";
        all_say(text, &["itcoin", "3k"], &["Worst", "hurt most"]);
    }

    #[test]
    fn an_altered_layout_or_an_unknown_line_is_unrecognised() {
        for bad in [
            TWELVE.replace("Daily digest, ", "Digest for "),
            TWELVE.replace("Δ 24h SL TP Liq", "24h SL TP Liq"),
            TWELVE.replace(" BTC +$50.0k +$3,420 ✗ ✗ –", " BTC long +$3,420 ✗ ✗ –"),
            TWELVE.replace(" BTC +$50.0k +$3,420 ✗ ✗ –", " BTC +$50.0k +$3,420 ✗ –"),
            TWELVE.replace("Armed call levels: 4", "Armed call levels: four"),
            TWELVE.replace("Armed call levels: 4\n", ""),
            TWELVE.replace("Armed call levels: 4", "Funding paid: $12\nArmed call levels: 4"),
            format!("{TWELVE}\nOpen orders: 3"),
            TWELVE.replace("128", "128 (some not delivered)"),
            "Daily digest, 2026-01-15\nOpen positions:".to_string(),
            // As the digest was laid out before accounts headed their rows.
            "Daily digest, 2026-01-15\nOpen positions:\nBTC long +$120 ✗ ✗ 12%\nArmed call levels: 1\nAlerts since the last digest: 2".to_string(),
        ] {
            let got = plan(&bad, &words(), &mut Rng::new(1));
            assert!(got.is_err(), "read as recognised: {bad}\n=> {got:?}");
        }
    }
}
