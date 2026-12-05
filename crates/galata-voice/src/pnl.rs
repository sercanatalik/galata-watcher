//! The PnL summary's script: the day's total and what drove it.
//!
//! The summary is laid out by sub-book: a table of PnL, the book's risk, the
//! positions under each sub-book, the last trades, and notes. The script
//! says the 24-hour total, the book that contributed most, a book of a
//! hundred dollars or more pulling the other way, the position that moved
//! most, then the book's gross and value at risk, or that risk is not
//! measured and why, and that there is a warning where the summary has one.
//!
//! Every line of the summary must be one the rules know. One they do not
//! makes the whole summary unrecognised: nothing is said from the rest.

use crate::alerts::Unrecognised;
use crate::say::{self, Dir};
use crate::summary::{Fact, Figure, Plan, Said};
use crate::words::{Rng, Words};

/// A book pulling against the total is named from this many dollars.
pub const DRAG_USD: f64 = 100.0;

/// The state of the book's risk as the summary gives it.
#[derive(Debug, Clone, PartialEq)]
pub enum Risk {
    Measured { gross: Option<f64>, var: Option<f64>, stale_min: Option<u64> },
    /// Not measured: for what (an account and a market, or a market), where
    /// the summary says, and why.
    Unmeasured { what: Option<String>, why: String },
    Unavailable,
    /// The summary says nothing of risk.
    Absent,
}

/// What the rules read from a summary.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// Each sub-book with its 24-hour PnL, in the summary's order.
    pub books: Vec<(String, Option<f64>)>,
    /// The Total row's 24-hour PnL, where the summary has the row.
    pub total: Option<Option<f64>>,
    /// Each open position as written, with its 24-hour PnL.
    pub positions: Vec<(String, Option<f64>)>,
    pub risk: Risk,
    /// What each warning line concerns.
    pub warnings: Vec<String>,
    /// The books whose figures the summary notes are changes in value, not
    /// profit and loss.
    pub by_value: Vec<String>,
}

#[derive(PartialEq, Clone, Copy)]
enum Section {
    None,
    Pnl,
    Risk,
    Options,
    Positions,
    Trades,
}

fn value(cell: &str) -> Result<Option<f64>, ()> {
    if cell == "n/a" { Ok(None) } else { say::amount(cell).map(Some).ok_or(()) }
}

/// Read the summary, accounting for every line.
pub fn parse(text: &str) -> Result<Summary, Unrecognised> {
    let bad = |line: &str| Unrecognised(format!("PnL summary: line `{line}`"));
    let mut lines = text.lines();
    let heading = lines.next().unwrap_or_default();
    if !heading.starts_with("PnL summary, ") {
        return Err(bad(heading));
    }
    let mut out = Summary { books: Vec::new(), total: None, positions: Vec::new(), risk: Risk::Absent, warnings: Vec::new(), by_value: Vec::new() };
    let mut section = Section::None;
    let mut seen_pnl = false;
    // A sub-book's name over its positions, until a position follows it.
    let mut open_group: Option<&str> = None;
    for line in lines {
        let cells: Vec<&str> = line.split_whitespace().collect();
        let indented = line.starts_with(' ');
        if cells.is_empty() {
            return Err(bad(line));
        }
        if open_group.is_some() && !(section == Section::Positions && indented) {
            // A line alone where a sub-book's name would be, with no
            // position under it: not a name, and not a line the rules know.
            return Err(bad(open_group.unwrap_or(line)));
        }
        // Headings and whole-line notes, wherever they stand.
        if cells == ["PnL", "($)", "24h", "30D", "All"] {
            (section, seen_pnl) = (Section::Pnl, true);
            continue;
        }
        if cells == ["Risk", "($)", "Gross", "VaR", "Share"] {
            out.risk = Risk::Measured { gross: None, var: None, stale_min: None };
            section = Section::Risk;
            continue;
        }
        if let ["Risk", age, "old", "Gross", "VaR", "Share"] = cells[..] {
            let minutes = age.strip_suffix('m').and_then(|m| m.parse().ok()).ok_or_else(|| bad(line))?;
            out.risk = Risk::Measured { gross: None, var: None, stale_min: Some(minutes) };
            section = Section::Risk;
            continue;
        }
        if line == "VaR 1-day 99%; Share of the book's VaR." || line == "No open positions." {
            section = Section::None;
            continue;
        }
        if let Some(rest) = line.strip_prefix("Risk not measured: ") {
            let rest = rest.strip_suffix('.').unwrap_or(rest);
            // `what, why`: what could not be measured, then the reason.
            let (what, why) = rest.split_once(", ").map_or((None, rest), |(what, why)| (Some(what.to_string()), why));
            out.risk = Risk::Unmeasured { what, why: why.to_string() };
            section = Section::None;
            continue;
        }
        if line == "Risk unavailable." {
            out.risk = Risk::Unavailable;
            section = Section::None;
            continue;
        }
        if cells[..2.min(cells.len())] == ["Options", "($)"] && cells.len() == 2 {
            section = Section::Options;
            continue;
        }
        if cells == ["Positions", "($)", "Δ", "24h"] {
            section = Section::Positions;
            continue;
        }
        if line == "Last trades ($):" {
            section = Section::Trades;
            continue;
        }
        if let Some(book) = line.strip_suffix(": value change.") {
            out.by_value.push(book.to_string());
            section = Section::None;
            continue;
        }
        if line.ends_with(": 24h/30D realised; All with open.") {
            section = Section::None;
            continue;
        }
        if let Some(rest) = line.strip_prefix('⚠') {
            let rest = rest.trim_start_matches('\u{fe0f}').trim_start();
            let (subject, _) = rest.split_once(':').ok_or_else(|| bad(line))?;
            if subject.trim().is_empty() {
                return Err(bad(line));
            }
            out.warnings.push(subject.trim().to_string());
            section = Section::None;
            continue;
        }
        match section {
            Section::Pnl => {
                if cells.len() < 4 {
                    return Err(bad(line));
                }
                let (name, values) = cells.split_at(cells.len() - 3);
                let day = value(values[0]).map_err(|_| bad(line))?;
                for v in &values[1..] {
                    value(v).map_err(|_| bad(line))?;
                }
                if indented {
                    // An algo beneath its sub-book: part of the row above.
                } else if name == ["Total"] {
                    out.total = Some(day);
                } else {
                    out.books.push((name.join(" "), day));
                }
            }
            Section::Risk => {
                if cells.len() < 3 {
                    return Err(bad(line));
                }
                if !indented && cells[0] == "Book" {
                    let gross = value(cells[1]).map_err(|_| bad(line))?;
                    let var = value(cells[2]).map_err(|_| bad(line))?;
                    if let Risk::Measured { stale_min, .. } = out.risk {
                        out.risk = Risk::Measured { gross, var, stale_min };
                    }
                }
            }
            Section::Options => {
                if !matches!(cells[0], "Delta" | "Vega/vol" | "Γ") {
                    return Err(bad(line));
                }
            }
            Section::Positions => {
                if !indented {
                    open_group = Some(line);
                    continue;
                }
                open_group = None;
                if cells[..cells.len() - 1] == ["closed", "/", "other"] {
                    value(cells[cells.len() - 1]).map_err(|_| bad(line))?;
                    continue;
                }
                if cells.len() < 3 {
                    return Err(bad(line));
                }
                let (name, values) = cells.split_at(cells.len() - 2);
                value(values[0]).map_err(|_| bad(line))?;
                let day = value(values[1]).map_err(|_| bad(line))?;
                out.positions.push((name.join(" "), day));
            }
            Section::Trades => {
                if cells.len() < 5 || !cells.iter().any(|c| c.starts_with('@')) {
                    return Err(bad(line));
                }
            }
            Section::None => return Err(bad(line)),
        }
    }
    if let Some(group) = open_group {
        return Err(bad(group));
    }
    if !seen_pnl {
        return Err(Unrecognised("PnL summary: no PnL table".into()));
    }
    Ok(out)
}

/// What the summary's script says.
pub fn plan(text: &str, words: &Words, rng: &mut Rng) -> Result<Plan, Unrecognised> {
    let s = parse(text)?;
    let p = &words.phrases;
    let say_key = |key: &str, slots: &[(&str, String)], rng: &mut Rng| -> Result<String, Unrecognised> {
        p.say(key, slots, rng).ok_or_else(|| Unrecognised(format!("PnL summary: no phrase under `{key}`")))
    };
    let dir_word = |d: Dir, rng: &mut Rng| p.say(if d == Dir::Up { "dir.up" } else { "dir.down" }, &[], rng).unwrap_or_default();
    let negligible = |rng: &mut Rng| p.say("amount.negligible", &[], rng).unwrap_or_else(|| "next to nothing".into());

    // The total: the Total row's, or the one book's where there is one book.
    let valued: Vec<(&str, f64)> = s.books.iter().filter_map(|(n, v)| v.map(|v| (n.as_str(), v))).collect();
    let total = match s.total {
        Some(total) => total,
        None if s.books.len() == 1 => s.books[0].1,
        None => None,
    };
    // The opening is the rules' own however the rest is worded: it says the
    // period every figure after it is over.
    let before = vec![say_key("pnl.open", &[], rng)?];
    let mut body = Vec::new();
    let mut facts = Vec::new();
    // Books named whose figure is a change in value.
    let mut valued_books: Vec<String> = Vec::new();
    let mut said_total = None;
    match total {
        Some(v) => match say::money(v) {
            Some(amount) => {
                let d = Dir::of(v);
                body.push(say_key("pnl.total", &[("dir", dir_word(d, rng)), ("amount", amount.clone())], rng)?);
                said_total = Some(format!("{d:?} {amount}"));
                facts.push(Fact { subject: "the book".into(), figure: Figure::Move, said: Some(amount), dir: Some(d), note: "the whole book's total over twenty-four hours" });
            }
            None => {
                body.push(say_key("pnl.total.flat", &[], rng)?);
                said_total = Some("flat".into());
                facts.push(Fact { subject: "the book".into(), figure: Figure::Move, said: None, dir: None, note: "the whole book's total over twenty-four hours" });
            }
        },
        None => body.push(say_key("pnl.total.none", &[], rng)?),
    }

    // The book that contributed most, and one pulling the other way. Only
    // where the total is of more than one book.
    let mut said_lead = None;
    if let (Some(Some(total)), true) = (s.total, valued.len() > 1) {
        let with = |v: f64| if total < 0.0 { -v } else { v };
        let lead = valued.iter().copied().max_by(|a, b| with(a.1).partial_cmp(&with(b.1)).unwrap_or(std::cmp::Ordering::Equal));
        if let Some((name, v)) = lead {
            let book = words.names.book(name);
            let amount = say::money(v);
            let d = Dir::of(v);
            let slots = [("book", book.clone()), ("dir", dir_word(d, rng)), ("amount", amount.clone().unwrap_or_else(|| negligible(rng)))];
            body.push(say_key("pnl.lead", &slots, rng)?);
            said_lead = Some(name.to_string());
            if s.by_value.iter().any(|b| b == name) {
                valued_books.push(book.clone());
            }
            facts.push(Fact { subject: book, figure: Figure::Move, said: amount.clone(), dir: amount.as_ref().map(|_| d), note: "the book that contributed most to the total" });
            let drag = valued
                .iter()
                .copied()
                .filter(|(n, v)| *n != name && with(*v) < 0.0 && v.abs() >= DRAG_USD)
                .max_by(|a, b| a.1.abs().partial_cmp(&b.1.abs()).unwrap_or(std::cmp::Ordering::Equal));
            if let Some((name, v)) = drag {
                let book = words.names.book(name);
                let amount = say::money(v).unwrap_or_else(|| negligible(rng));
                let d = Dir::of(v);
                body.push(say_key("pnl.drag", &[("book", book.clone()), ("dir", dir_word(d, rng)), ("amount", amount.clone())], rng)?);
                if s.by_value.iter().any(|b| b == name) {
                    valued_books.push(book.clone());
                }
                facts.push(Fact { subject: book, figure: Figure::Move, said: Some(amount), dir: Some(d), note: "a book pulling the other way" });
            }
        }
    }

    // The position that moved most.
    let mut said_position = None;
    let moved = s
        .positions
        .iter()
        .filter_map(|(n, v)| v.map(|v| (n.as_str(), v)))
        .max_by(|a, b| a.1.abs().partial_cmp(&b.1.abs()).unwrap_or(std::cmp::Ordering::Equal));
    if let Some((name, v)) = moved {
        let position = words.names.market(name);
        let amount = say::money(v);
        let d = Dir::of(v);
        let slots = [("position", position.clone()), ("dir", dir_word(d, rng)), ("amount", amount.clone().unwrap_or_else(|| negligible(rng)))];
        body.push(say_key("pnl.position", &slots, rng)?);
        said_position = Some(name.to_string());
        facts.push(Fact { subject: position, figure: Figure::Move, said: amount.clone(), dir: amount.as_ref().map(|_| d), note: "the position that moved most" });
    }

    // Risk, and warnings: the rules' own words however the body is worded.
    let mut after = Vec::new();
    for book in &valued_books {
        after.push(say_key("pnl.by_value", &[("book", book.clone())], rng)?);
    }
    let unsigned = |v: f64, rng: &mut Rng| say::money(v).unwrap_or_else(|| negligible(rng));
    let said_risk = match &s.risk {
        Risk::Measured { gross, var, stale_min } => {
            match (gross, var) {
                (Some(g), Some(v)) => after.push(say_key("pnl.risk", &[("gross", unsigned(*g, rng)), ("var", unsigned(*v, rng))], rng)?),
                (Some(g), None) => after.push(say_key("pnl.risk.gross", &[("gross", unsigned(*g, rng))], rng)?),
                _ => {}
            }
            if let Some(minutes) = stale_min {
                after.push(say_key("pnl.risk.stale", &[("minutes", minutes.to_string())], rng)?);
            }
            "measured".to_string()
        }
        Risk::Unmeasured { what, why } => {
            // The market it is not measured for: the last word of `what`,
            // after an account where there is one.
            let market = what.as_deref().and_then(|w| w.split_whitespace().last()).map(|m| words.names.market(m));
            let said = match (why.strip_prefix("no price for its factor "), &market) {
                (Some(factor), _) => say_key("pnl.risk.unmeasured.price", &[("market", words.names.market(factor))], rng)?,
                (None, Some(market)) if why == "no daily history for this factor" => say_key("pnl.risk.unmeasured.history", &[("market", market.clone())], rng)?,
                (None, Some(market)) => say_key("pnl.risk.unmeasured.for", &[("market", market.clone()), ("why", why.clone())], rng)?,
                (None, None) => say_key("pnl.risk.unmeasured", &[("why", why.clone())], rng)?,
            };
            after.push(said);
            format!("unmeasured: {} {why}", what.as_deref().unwrap_or_default())
        }
        Risk::Unavailable => {
            after.push(say_key("pnl.risk.unavailable", &[], rng)?);
            "unavailable".to_string()
        }
        Risk::Absent => "absent".to_string(),
    };
    for subject in &s.warnings {
        after.push(say_key("pnl.warning", &[("subject", subject.clone())], rng)?);
    }
    Ok(Plan {
        before,
        body,
        after,
        facts: if total.is_some() { facts } else { Vec::new() },
        mood: None,
        said: Said::Pnl { total: said_total, lead: said_lead, position: said_position, risk: said_risk, warnings: s.warnings.clone() },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words() -> Words {
        Words::built_in()
    }

    /// A summary with invented books, positions and figures.
    const FULL: &str = "PnL summary, 17:00\n\
PnL ($) 24h 30D All\n\
Options +500 n/a +1,000\n\
Main +2,950 +3,000 +3,000\n\
Algo -30 +100 +100\n algo1 +120 +120 +50\n\
Total +3,420 n/a +4,100\n\
Risk ($) Gross VaR Share\n\
Options 30.0k 1,500 30%\n\
Main 50.0k 3,000 62%\n\
Algo 10.0k 500 8%\n algo1 10.0k 500\n\
Book 90.0k 5,000 ETH 50%\n\
VaR 1-day 99%; Share of the book's VaR.\n\
Options ($)\n\
Delta +20.0k Gamma 1% -300\n\
Vega/vol +1,200 Theta/d -80\n\
Γ loss 99 2,100 Vega +10 900\n\
Positions ($) Δ 24h\n\
Options\n ETH 3400C +12.0k +480\n ETH 2800P -4,000 +20\n\
Main\n BTC +50.0k +2,100\n NVDA -9,000 -370\n closed / other +1,220\n\
Algo\n HYPE +900 -30\n\
Last trades ($):\n\
5m BTC +2,000 @61,240 +5\n\
40m ETH 3400C -1,200 @310.5 n/a\n\
Options: value change.\n\
algo1: 24h/30D realised; All with open.";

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
            assert!(!said.contains('{') && !said.contains("  ") && !said.contains("plus") && !said.contains("minus") && !said.contains('+'), "{said}");
        }
    }

    #[test]
    fn the_period_is_said_once_at_the_start_however_the_rest_is_worded() {
        for seed in 0..60 {
            let plan = plan(FULL, &words(), &mut Rng::new(seed)).unwrap();
            assert_eq!(plan.before.len(), 1);
            assert!(plan.before[0].contains("twenty-four hours"), "{}", plan.before[0]);
            // The model's body follows the same opening.
            let modelled = plan.with_body("the book is up 3k.");
            assert!(modelled.starts_with(&plan.before[0]) && modelled.contains(". The book is up 3k."), "{modelled}");
            let said = plan.by_phrases();
            assert_eq!(said.matches("twenty-four hours").count(), 1, "{said}");
            assert!(!said.contains("on the day"), "{said}");
        }
    }

    #[test]
    fn a_book_measured_by_value_is_said_to_be_when_it_is_named() {
        // Options leads here and is noted as a value change.
        let text = FULL.replace("Options +500 n/a +1,000", "Options +2,900 n/a +1,000").replace("Main +2,950", "Main +550");
        all_say(&text, &["ptions book", "change in value"], &[]);
        // Named, but without the note: nothing is added.
        all_say(&text.replace("Options: value change.\n", ""), &["ptions book"], &["change in value"]);
        // Noted, but another book is the one named.
        all_say(FULL, &["ain book"], &["change in value"]);
    }

    #[test]
    fn risk_not_measured_names_the_market_whatever_the_reason() {
        let unmeasured = |line: &str| {
            let start = FULL.find("Risk ($) Gross").unwrap();
            let end = FULL.find("Options ($)").unwrap();
            format!("{}{line}\n{}", &FULL[..start], &FULL[end..])
        };
        all_say(&unmeasured("Risk not measured: SOL, no daily history for this factor."), &["risk", "Solana", "daily history"], &["this factor", "SOL,"]);
        all_say(&unmeasured("Risk not measured: v/example SOL, no price for its factor SOL."), &["risk", "price for Solana"], &["example"]);
        all_say(&unmeasured("Risk not measured: SOL, some other reason."), &["risk", "Solana", "some other reason"], &[]);
        all_say(&unmeasured("Risk not measured: a reason alone."), &["risk", "a reason alone"], &[]);
        // A change of market is news.
        let said = |line: &str| plan(&unmeasured(line), &words(), &mut Rng::new(1)).unwrap().said;
        assert!(said("Risk not measured: SOL, no daily history for this factor.").differs_from(&said("Risk not measured: ETH, no daily history for this factor.")));
    }

    #[test]
    fn the_summary_is_read_whole() {
        let s = parse(FULL).unwrap();
        assert_eq!(s.books, [("Options".to_string(), Some(500.0)), ("Main".to_string(), Some(2950.0)), ("Algo".to_string(), Some(-30.0))]);
        assert_eq!(s.total, Some(Some(3420.0)));
        assert_eq!(s.positions.len(), 5);
        assert_eq!(s.positions[0], ("ETH 3400C".to_string(), Some(480.0)));
        assert_eq!(s.risk, Risk::Measured { gross: Some(90_000.0), var: Some(5_000.0), stale_min: None });
        assert!(s.warnings.is_empty());
    }

    #[test]
    fn one_book_carries_the_day() {
        // Total up 3,420; Main up most; Algo down 30, under a hundred.
        all_say(FULL, &["3k", "he main book", "itcoin", "2k", "90k", "5k"], &["algo book", "options book", "Nvidia", "3,420", "three thousand"]);
        for said in every(FULL) {
            assert!(said.contains("up") || said.contains("ahead") || said.contains("higher"), "{said}");
        }
    }

    #[test]
    fn a_book_pulls_the_other_way() {
        let text = FULL.replace("Algo -30 +100 +100", "Algo -370 +100 +100");
        all_say(&text, &["he main book", "he algo book", "400 dollars"], &["options book"]);
        for said in every(&text) {
            let after = &said[said.to_lowercase().find("the algo book").unwrap()..];
            let clause = after.split('.').next().unwrap();
            assert!(clause.contains("down") || clause.contains("off") || clause.contains("lower"), "{said}");
        }
    }

    #[test]
    fn a_down_day_leads_with_the_book_that_lost_most() {
        let text = FULL
            .replace("Options +500 n/a +1,000", "Options -4,600 n/a +1,000")
            .replace("Main +2,950 +3,000 +3,000", "Main +1,200 +3,000 +3,000")
            .replace("Total +3,420 n/a +4,100", "Total -3,430 n/a +4,100");
        all_say(&text, &["3k", "he options book", "5k", "he main book", "1k"], &[]);
        let p = plan(&text, &words(), &mut Rng::new(1)).unwrap();
        assert_eq!(p.facts[0].dir, Some(Dir::Down));
        assert_eq!(p.facts[1].subject, "the options book");
        assert_eq!(p.facts[2].subject, "the main book");
        assert_eq!(p.facts[2].dir, Some(Dir::Up));
    }

    #[test]
    fn a_small_total_has_no_number() {
        let text = FULL.replace("Total +3,420 n/a +4,100", "Total +12 n/a +4,100");
        all_say(&text, &["flat"], &["12 ", "0 dollars on the day"]);
    }

    #[test]
    fn risk_is_stated_from_the_book_row() {
        all_say(FULL, &["90k", "5k", "alue at risk"], &["not being measured", "isn't being measured"]);
        let stale = FULL.replace("Risk ($) Gross VaR Share", "Risk 12m old Gross VaR Share");
        all_say(&stale, &["90k", "5k", "12 minutes old"], &[]);
    }

    /// The summary as it reads when risk is not measured: no risk table.
    fn unmeasured(line: &str) -> String {
        let start = FULL.find("Risk ($)").unwrap();
        let end = FULL.find("Positions ($)").unwrap();
        format!("{}{line}\n{}", &FULL[..start], &FULL[end..])
    }

    #[test]
    fn risk_not_measured_says_so_and_names_the_market() {
        let text = unmeasured("Risk not measured: venue/example ZZZ, no price for its factor ZZZ.");
        all_say(&text, &["ZZZ", "risk"], &["90k", "alue at risk", "venue/example"]);
        for said in every(&text) {
            assert!(said.contains("isn't being measured") || said.contains("no risk numbers"), "{said}");
        }
        let named = unmeasured("Risk not measured: venue/example BTC, no price for its factor BTC.");
        all_say(&named, &["Bitcoin"], &[]);
        let other = unmeasured("Risk not measured: the book, its measurement is an hour old.");
        all_say(&other, &["isn't being measured", "its measurement is an hour old"], &[]);
        all_say(&unmeasured("Risk unavailable."), &["unavailable"], &["90k"]);
    }

    #[test]
    fn a_warning_line_is_said_with_what_it_concerns() {
        let text = format!("{FULL}\n⚠ algo1: its record holds GOLD the venue does not; left out of its risk.");
        all_say(&text, &["algo1"], &["GOLD", "gold"]);
        for said in every(&text) {
            assert!(said.contains("warning") || said.contains("flag"), "{said}");
        }
        assert_eq!(parse(&text).unwrap().warnings, ["algo1"]);
    }

    #[test]
    fn a_single_book_is_the_total_and_no_other_book_is_named() {
        let text = "PnL summary, 17:00\nPnL ($) 24h 30D All\nMain -1,600 +3,000 +3,000\nRisk unavailable.\nNo open positions.";
        all_say(text, &["2k"], &["main book", "Main"]);
        let p = plan(text, &words(), &mut Rng::new(1)).unwrap();
        assert_eq!(p.facts.len(), 1);
        assert_eq!(p.facts[0].dir, Some(Dir::Down));
    }

    #[test]
    fn the_model_is_given_only_what_will_be_said() {
        let p = plan(FULL, &words(), &mut Rng::new(1)).unwrap();
        let subjects: Vec<&str> = p.facts.iter().map(|f| f.subject.as_str()).collect();
        assert_eq!(subjects, ["the book", "the main book", "Bitcoin"]);
        assert_eq!(p.facts.iter().map(|f| f.said.clone().unwrap()).collect::<Vec<_>>(), ["3k", "3k", "2k"]);
        // Gross, value at risk and warnings are the rules' own sentences.
        assert_eq!(p.after.len(), 1);
    }

    #[test]
    fn seeds_differ_in_wording_and_agree_in_figures() {
        let scripts: std::collections::HashSet<String> = every(FULL).into_iter().collect();
        assert!(scripts.len() > 5);
        let first = plan(FULL, &words(), &mut Rng::new(0)).unwrap();
        for seed in 1..30 {
            let p = plan(FULL, &words(), &mut Rng::new(seed)).unwrap();
            assert_eq!((p.facts, p.said), (first.facts.clone(), first.said.clone()));
        }
        assert_eq!(every(FULL)[4], plan(FULL, &words(), &mut Rng::new(4)).unwrap().by_phrases());
    }

    #[test]
    fn an_altered_layout_or_an_unknown_line_is_unrecognised() {
        for bad in [
            FULL.replace("PnL summary, 17:00", "Profit summary, 17:00"),
            FULL.replace("PnL ($) 24h 30D All", "24h 30D All"),
            FULL.replace("Total +3,420 n/a +4,100", "Total +3,420 n/a"),
            FULL.replace("Main +2,950 +3,000 +3,000", "Main +2,950 up +3,000"),
            FULL.replace("Positions ($) Δ 24h", "Open positions ($):\nΔ 24h"),
            FULL.replace(" BTC +50.0k +2,100", " BTC +50.0k"),
            format!("{FULL}\nFunding paid today: 12."),
            FULL.replace("Last trades ($):", "Funding ($):\nMain -12\nLast trades ($):"),
            FULL.replace("Risk ($) Gross VaR Share", "Risk ($) Gross VaR Share Limit"),
            FULL.replace("Book 90.0k 5,000 ETH 50%", "Book ninety 5,000"),
            "PnL summary, 17:00\nNo open positions.".to_string(),
        ] {
            let got = plan(&bad, &words(), &mut Rng::new(1));
            assert!(got.is_err(), "read as recognised: {bad}\n=> {got:?}");
        }
        // The summary as it was before sub-books is not this layout.
        let old = "PnL summary, 14:30\n24h 30D All\nacct +$1,235 -$4,102 +$18.9k\nNo open positions.";
        assert!(plan(old, &words(), &mut Rng::new(1)).is_err());
    }
}
