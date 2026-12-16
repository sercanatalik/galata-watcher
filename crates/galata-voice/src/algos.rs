//! The algo book update's script: how each algo stands.
//!
//! The update is laid out as a table of PnL by side (`Live`, `Paper`) with
//! each algo beneath its side, each algo's open positions, the last trades,
//! and notes. The script says, for each algo, its realised PnL over
//! twenty-four hours, its total with open positions where that is a figure,
//! how many positions it holds and the largest, then the newest trade, and
//! any account that could not be read.
//!
//! The grid is read in either of its layouts: `24h 30D All`, and since the
//! short periods `3h 6h 24h 30D All`, whose footnote and its lines naming a
//! strategy's PnL start (`a1: All from 16 Dec 04:33.`) are known too.
//!
//! Every line of the update must be one the rules know. One they do not
//! makes the whole update unrecognised: nothing is said from the rest.

use crate::alerts::Unrecognised;
use crate::say::{self, Dir};
use crate::summary::{Plan, Said};
use crate::words::{Rng, Words};

/// One algo as the update states it.
#[derive(Debug, Clone, PartialEq)]
pub struct Algo {
    pub name: String,
    /// Realised over twenty-four hours.
    pub day: Option<f64>,
    /// Since the start, with open positions.
    pub all: Option<f64>,
    /// Each open position as written, with its dollar exposure.
    pub positions: Vec<(String, Option<f64>)>,
    /// Where its All counts from, as written (`16 Dec 04:33`).
    pub from: Option<String>,
}

/// What the rules read from an update.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Book {
    pub algos: Vec<Algo>,
    /// The newest trade: the algo, the market, its age as written (`11m`)
    /// and its signed dollar size.
    pub trade: Option<(String, String, String, Option<f64>)>,
    /// The accounts that could not be read, as written.
    pub unread: Vec<String>,
}

#[derive(PartialEq, Clone, Copy)]
enum Section {
    None,
    Pnl,
    Positions,
    Trades,
}

/// Whether `grid`, an algo's name as the grid writes it, is `full`: the grid
/// cuts a long name to fit the phone, ending it `…`.
fn same(grid: &str, full: &str) -> bool {
    grid == full || grid.strip_suffix('…').is_some_and(|cut| !cut.is_empty() && full.starts_with(cut))
}

fn value(cell: &str) -> Result<Option<f64>, ()> {
    if cell == "n/a" { Ok(None) } else { say::amount(cell).map(Some).ok_or(()) }
}

/// Read the update, accounting for every line.
pub fn parse(text: &str) -> Result<Book, Unrecognised> {
    let bad = |line: &str| Unrecognised(format!("algo book: line `{line}`"));
    let mut lines = text.lines();
    let heading = lines.next().unwrap_or_default();
    if !heading.starts_with("Algo book, ") {
        return Err(bad(heading));
    }
    let mut out = Book::default();
    let mut section = Section::None;
    let mut seen_pnl = false;
    // How many periods the grid's rows state: 3, or 5 with 3h and 6h.
    let mut periods = 3;
    // The algo whose positions or trades the indented lines below are.
    let mut under: Option<String> = None;
    for line in lines {
        let cells: Vec<&str> = line.split_whitespace().collect();
        let indented = line.starts_with(' ');
        if cells.is_empty() {
            return Err(bad(line));
        }
        if cells == ["PnL", "($)", "24h", "30D", "All"] || cells == ["PnL", "($)", "3h", "6h", "24h", "30D", "All"] {
            (section, seen_pnl, under) = (Section::Pnl, true, None);
            periods = cells.len() - 2;
            continue;
        }
        if cells == ["Positions", "($)", "Δ", "uPnL"] {
            (section, under) = (Section::Positions, None);
            continue;
        }
        if line == "Last trades ($):" {
            (section, under) = (Section::Trades, None);
            continue;
        }
        if line == "No open positions." || line == "24h/30D realised; All with open." || line == "3h-30D realised; All with open." {
            (section, under) = (Section::None, None);
            continue;
        }
        if let Some((name, when)) = line.strip_suffix('.').and_then(|l| l.split_once(": All from ")) {
            if indented || name.trim().is_empty() || when.trim().is_empty() {
                return Err(bad(line));
            }
            let algo = out.algos.iter_mut().find(|a| same(&a.name, name)).ok_or_else(|| bad(line))?;
            algo.name = name.to_string();
            algo.from = Some(when.to_string());
            (section, under) = (Section::None, None);
            continue;
        }
        if let Some(account) = line.strip_suffix(": could not be read.") {
            if account.trim().is_empty() || indented {
                return Err(bad(line));
            }
            out.unread.push(account.trim().to_string());
            (section, under) = (Section::None, None);
            continue;
        }
        match section {
            Section::Pnl => {
                if cells.len() < periods + 1 {
                    return Err(bad(line));
                }
                let (name, values) = cells.split_at(cells.len() - periods);
                let values: Vec<Option<f64>> = values.iter().map(|v| value(v)).collect::<Result<_, _>>().map_err(|_| bad(line))?;
                // 24h is third from the end in either layout; All is last.
                let (day, all) = (values[periods - 3], values[periods - 1]);
                if indented {
                    out.algos.push(Algo { name: name.join(" "), day, all, positions: Vec::new(), from: None });
                } else if !matches!(name, ["Live"] | ["Paper"]) {
                    return Err(bad(line));
                }
            }
            Section::Positions => {
                if !indented {
                    under = Some(line.trim().to_string());
                    continue;
                }
                let algo = under.as_deref().ok_or_else(|| bad(line))?;
                if cells.len() < 3 {
                    return Err(bad(line));
                }
                let (name, values) = cells.split_at(cells.len() - 2);
                let size = value(values[0]).map_err(|_| bad(line))?;
                value(values[1]).map_err(|_| bad(line))?;
                let held = out.algos.iter_mut().find(|a| same(&a.name, algo)).ok_or_else(|| bad(line))?;
                held.name = algo.to_string();
                held.positions.push((name.join(" "), size));
            }
            Section::Trades => {
                if !indented {
                    under = Some(line.trim().to_string());
                    continue;
                }
                let algo = under.as_deref().ok_or_else(|| bad(line))?;
                if cells.len() < 4 || !cells[cells.len() - 1].starts_with('@') {
                    return Err(bad(line));
                }
                let (name, rest) = cells.split_at(cells.len() - 3);
                age(rest[0]).ok_or_else(|| bad(line))?;
                let size = value(rest[1]).map_err(|_| bad(line))?;
                // The trades are newest first: the first is the one said.
                if out.trade.is_none() {
                    out.trade = Some((algo.to_string(), name.join(" "), rest[0].to_string(), size));
                }
            }
            Section::None => return Err(bad(line)),
        }
    }
    if !seen_pnl {
        return Err(Unrecognised("algo book: no PnL table".into()));
    }
    Ok(out)
}

/// An age as written (`11m`, `2h`, `3d`), in its number and unit.
fn age(written: &str) -> Option<(u64, &'static str)> {
    let (n, unit) = written.split_at(written.len().checked_sub(1)?);
    let n: u64 = n.parse().ok()?;
    let unit = match (unit, n) {
        ("m", 1) => "minute",
        ("m", _) => "minutes",
        ("h", 1) => "hour",
        ("h", _) => "hours",
        ("d", 1) => "day",
        ("d", _) => "days",
        _ => return None,
    };
    Some((n, unit))
}

/// An algo's name as said: `algo-one` is "algo one".
fn spoken(name: &str) -> String {
    name.replace(['-', '_'], " ")
}

/// What the update's script says.
pub fn plan(text: &str, words: &Words, rng: &mut Rng) -> Result<Plan, Unrecognised> {
    let book = parse(text)?;
    let p = &words.phrases;
    let say_key = |key: &str, slots: &[(&str, String)], rng: &mut Rng| -> Result<String, Unrecognised> {
        p.say(key, slots, rng).ok_or_else(|| Unrecognised(format!("algo book: no phrase under `{key}`")))
    };
    let dir_word = |d: Dir, rng: &mut Rng| p.say(if d == Dir::Up { "dir.up" } else { "dir.down" }, &[], rng).unwrap_or_default();
    let negligible = |rng: &mut Rng| p.say("amount.negligible", &[], rng).unwrap_or_else(|| "next to nothing".into());

    let before = vec![say_key("algos.open", &[], rng)?];
    let mut body = Vec::new();
    // What is compared with the last one spoken: the figures as said, the
    // positions held and the newest trade, never a trade's age.
    let mut said = Vec::new();
    if book.algos.is_empty() {
        body.push(say_key("algos.none", &[], rng)?);
    }
    for algo in &book.algos {
        let name = spoken(&algo.name);
        match algo.day.map(|v| (v, say::money(v))) {
            Some((v, Some(amount))) => {
                let d = Dir::of(v);
                body.push(say_key("algos.day", &[("algo", name.clone()), ("dir", dir_word(d, rng)), ("amount", amount.clone())], rng)?);
                said.push(format!("{} day {d:?} {amount}", algo.name));
            }
            Some((_, None)) => {
                body.push(say_key("algos.day.flat", &[("algo", name.clone())], rng)?);
                said.push(format!("{} day flat", algo.name));
            }
            None => {
                body.push(say_key("algos.day.none", &[("algo", name.clone())], rng)?);
                said.push(format!("{} day none", algo.name));
            }
        }
        if let Some((v, Some(amount))) = algo.all.map(|v| (v, say::money(v))) {
            let d = Dir::of(v);
            body.push(say_key("algos.all", &[("dir", dir_word(d, rng)), ("amount", amount.clone())], rng)?);
            said.push(format!("{} all {d:?} {amount}", algo.name));
        }
        let largest = algo
            .positions
            .iter()
            .filter_map(|(n, v)| v.map(|v| (n.as_str(), v)))
            .max_by(|a, b| a.1.abs().partial_cmp(&b.1.abs()).unwrap_or(std::cmp::Ordering::Equal));
        match (algo.positions.len(), largest) {
            (0, _) => body.push(say_key("algos.flat", &[], rng)?),
            (count, Some((market, v))) => {
                let side = say_key(if v < 0.0 { "algos.short" } else { "algos.long" }, &[], rng)?;
                let slots = [
                    ("count", say::count(count as u64)),
                    ("position", words.names.market(market)),
                    ("side", side),
                    ("amount", say::money(v).unwrap_or_else(|| negligible(rng))),
                ];
                body.push(say_key(if count == 1 { "algos.position" } else { "algos.positions" }, &slots, rng)?);
            }
            (count, None) => body.push(say_key("algos.positions.bare", &[("count", say::count(count as u64))], rng)?),
        }
        let mut held: Vec<String> = algo.positions.iter().map(|(n, v)| format!("{n}{}", if v.is_some_and(|v| v < 0.0) { "-" } else { "+" })).collect();
        held.sort();
        said.push(format!("{} holds {}", algo.name, held.join(" ")));
    }

    let mut after = Vec::new();
    if let Some((algo, market, written, size)) = &book.trade
        && let Some((n, unit)) = age(written)
    {
        let side = say_key(if size.is_some_and(|v| v < 0.0) { "algos.sold" } else { "algos.bought" }, &[], rng)?;
        let slots = [("algo", spoken(algo)), ("side", side.clone()), ("market", words.names.market(market)), ("age", format!("{} {unit}", say::count(n)))];
        after.push(say_key("algos.trade", &slots, rng)?);
        said.push(format!("trade {algo} {side} {market}"));
    }
    for account in &book.unread {
        after.push(say_key("algos.unread", &[("account", account.clone())], rng)?);
        said.push(format!("unread {account}"));
    }
    // No facts: the figures are few and the rules' own words say them.
    Ok(Plan { before, body, after, facts: Vec::new(), mood: None, said: Said::Algos { said } })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words() -> Words {
        Words::built_in()
    }

    /// An update with invented algos, positions and figures.
    const FULL: &str = "Algo book, 14:00\n\
PnL ($) 24h 30D All\n\
Live -120 +300 +1,400\n algo-one -120 +300 +1,400\n\
Paper +0 +70 +24\n algo2 +0 +70 +24\n\
Positions ($) Δ uPnL\n\
algo-one\n BTC -2,100 +30\n NVDA +900 -12\n\
algo2\n ETH 3400C +400 n/a\n\
Last trades ($):\n\
algo2\n ETH 3400C 11m +400 @310.5\n\
algo-one\n BTC 1h -2,100 @61,240\n NVDA 2d +900 @140.2\n\
24h/30D realised; All with open.\n\
example: could not be read.";

    fn every(text: &str) -> Vec<String> {
        (0..60).map(|seed| plan(text, &words(), &mut Rng::new(seed)).unwrap().by_phrases()).collect()
    }

    #[test]
    fn each_algo_is_said_with_its_day_its_total_and_its_positions() {
        for said in every(FULL) {
            for part in ["Algo one", "100 dollars", "1k", "2 positions", "Bitcoin", "short", "2k", "Algo2", "one position", "the Ethereum 3400 call", "long", "400 dollars"] {
                assert!(said.contains(part), "`{part}` missing: {said}");
            }
            // A total too small for a number is not said.
            assert_eq!(said.matches("with open positions").count(), 1, "{said}");
            assert!(!said.contains('{') && !said.contains("  ") && !said.contains('+') && !said.contains("algo-one"), "{said}");
        }
    }

    #[test]
    fn the_newest_trade_and_an_unread_account_close_the_script() {
        for said in every(FULL) {
            assert!(said.contains("algo2 bought the Ethereum 3400 call, 11 minutes ago"), "{said}");
            assert!(said.ends_with("Example could not be read."), "{said}");
        }
    }

    #[test]
    fn an_algo_holding_nothing_and_an_update_naming_no_algo_are_said_plainly() {
        let idle = "Algo book, 14:00\nPnL ($) 24h 30D All\nPaper +70 +70 +87\n algo1 +70 +70 +87\nNo open positions.\n24h/30D realised; All with open.";
        for said in every(idle) {
            assert!(said.contains("Algo1") && said.contains("100 dollars") && said.contains("no open positions"), "{said}");
        }
        let bare = "Algo book, 14:00\nPnL ($) 24h 30D All\nLive n/a n/a n/a\nNo open positions.\nexample: could not be read.";
        for said in every(bare) {
            assert!(said.contains("No algo has anything to report") && said.contains("Example could not be read"), "{said}");
        }
    }

    #[test]
    fn what_is_compared_leaves_out_a_trades_age_and_small_changes() {
        let said = |text: &str| plan(text, &words(), &mut Rng::new(1)).unwrap().said;
        let later = FULL.replace("11m", "55m").replace("+1,400\n algo-one -120 +300 +1,400", "+1,410\n algo-one -130 +300 +1,410");
        assert!(!said(&later).differs_from(&said(FULL)));
        // A further trade, a position closed, a total that reads differently.
        assert!(said(&FULL.replace("algo2\n ETH 3400C 11m +400", "algo2\n ETH 3400C 11m -400")).differs_from(&said(FULL)));
        assert!(said(&FULL.replace(" NVDA +900 -12\n", "")).differs_from(&said(FULL)));
        assert!(said(&FULL.replace("-120 +300 +1,400", "-120 +300 +2,400")).differs_from(&said(FULL)));
    }

    /// [`FULL`] as written since the 3h and 6h periods, with `algo-one`
    /// counting from a start.
    const SHORT: &str = "Algo book, 14:00\n\
PnL ($) 3h 6h 24h 30D All\n\
Live -5 -40 -120 +300 +1.4k\n algo-one -5 -40 -120 +300 +1.4k\n\
Paper n/a n/a +0 +70 +24\n algo2 n/a n/a +0 +70 +24\n\
Positions ($) Δ uPnL\n\
algo-one\n BTC -2,100 +30\n NVDA +900 -12\n\
algo2\n ETH 3400C +400 n/a\n\
Last trades ($):\n\
algo2\n ETH 3400C 11m +400 @310.5\n\
algo-one\n BTC 1h -2,100 @61,240\n NVDA 2d +900 @140.2\n\
3h-30D realised; All with open.\n\
algo-one: All from 16 Dec 04:33.\n\
example: could not be read.";

    #[test]
    fn the_grid_with_the_short_periods_reads_as_the_old_one_did() {
        let (old, new) = (parse(FULL).unwrap(), parse(SHORT).unwrap());
        for (o, n) in old.algos.iter().zip(&new.algos) {
            assert_eq!((&o.name, o.day, o.all, &o.positions), (&n.name, n.day, n.all, &n.positions));
        }
        assert_eq!((new.algos[0].day, new.algos[0].all), (Some(-120.0), Some(1400.0)));
        assert_eq!(new.algos[0].from.as_deref(), Some("16 Dec 04:33"));
        assert_eq!((old.algos[0].from.as_deref(), new.algos[1].from.as_deref()), (None, None));
        assert_eq!((new.trade, new.unread), (old.trade, old.unread));
        for said in every(SHORT) {
            assert!(said.contains("Algo one") && said.contains("1k") && said.ends_with("Example could not be read."), "{said}");
        }
        let said = |text: &str| plan(text, &words(), &mut Rng::new(1)).unwrap().said;
        assert!(!said(SHORT).differs_from(&said(FULL)), "the same figures, said the same");
    }

    /// The watcher's own update, as it writes one today, is read whole.
    #[test]
    fn the_watchers_update_is_read() {
        use galata_watcher::algoupdate::{Book as Sent, Holding, Strategy};
        use galata_watcher::client::AccountRef;
        let d = |s: &str| s.parse::<rust_decimal::Decimal>().unwrap();
        let account = AccountRef::new("paper", "p1");
        let strategy = Strategy {
            part: galata_watcher::algoupdate::Part::Paper,
            account,
            name: "algo1".into(),
            windows: [Some(d("-4.6")), None, Some(d("120")), Some(d("-1234")), Some(d("98765"))],
            from_us: Some(1_797_395_635_856_030),
            holds: true,
            holdings: vec![Holding { market: "BTC".into(), value: Some(d("-2100")), unrealised: Some(d("30")) }],
        };
        let sent = Sent { strategies: vec![strategy], zone: "UTC".into(), ..Sent::default() };
        let text = galata_watcher::algoupdate::message("14:00", &sent, &Default::default(), 1_797_400_000_000).plain();
        let book = parse(&text).unwrap_or_else(|e| panic!("{e:?}: {text}"));
        assert_eq!(book.algos.len(), 1, "{text}");
        let a = &book.algos[0];
        assert_eq!((a.day, a.all, a.from.as_deref()), (Some(120.0), Some(99_000.0), Some("16 Dec 04:33")), "{text}");
        assert_eq!(a.positions, [("BTC".to_string(), Some(-2100.0))]);
    }

    /// The 09:00 update of 2026-12-16 in shape, names and figures invented:
    /// the grid cut a long name that the positions write whole.
    #[test]
    fn a_name_the_grid_cut_is_the_one_its_positions_write_whole() {
        let text = "Algo book, 09:00\nPnL ($) 3h 6h 24h 30D All\nLive +33 +52 +52 +57 n/a\n algo-with-a-l… +0 +0 +0 +5 n/a\n algo1 +33 +52 +52 +52 +14\n\
Positions ($) Δ uPnL\nalgo-with-a-long-name\n ETH 1400P n/a n/a\n ETH +6 +0\nalgo1\n BTC +1,039 +0\n\
3h-30D realised; All with open.\nalgo1: All from 16 Dec 04:33.";
        let book = parse(text).unwrap();
        assert_eq!(book.algos[0].name, "algo-with-a-long-name");
        assert_eq!(book.algos[0].positions.len(), 2);
        for said in every(text) {
            assert!(said.contains("Algo with a long name") && !said.contains('…'), "{said}");
        }
        // A cut that names no algo, or two names cut alike, still match only by prefix.
        assert!(parse(&text.replace("algo-with-a-long-name\n", "other-algo\n")).is_err());
        assert!(!same("…", "x") && same("ab…", "abc") && !same("ab…", "xab"));
    }

    #[test]
    fn a_start_line_must_name_an_algo_of_the_grid() {
        let grid = "Algo book, 14:00\nPnL ($) 3h 6h 24h 30D All\nPaper +1 +2 +70 +70 +87\n algo1 +1 +2 +70 +70 +87\nNo open positions.\n3h-30D realised; All with open.";
        assert!(parse(&format!("{grid}\nalgo1: All from 16 Dec 04:33.")).is_ok());
        assert!(parse(&format!("{grid}\nalgo9: All from 16 Dec 04:33.")).is_err());
        assert!(parse(&format!("{grid}\n algo1: All from 16 Dec 04:33.")).is_err());
        assert!(parse(&format!("{grid}\nalgo1: All from .")).is_err());
        // A row of the old width under the new heading is not one the rules know.
        assert!(parse("Algo book, 14:00\nPnL ($) 3h 6h 24h 30D All\nPaper +70 +70 +87").is_err());
    }

    #[test]
    fn a_line_the_rules_do_not_know_makes_the_update_unrecognised() {
        assert!(parse("Algo book, 14:00\nPnL ($) 24h 30D All\nPaper +70 +70 +87\nFunding paid today: 12.").is_err());
        assert!(parse("Algo book, 14:00\nPnL ($) 24h 30D All\nPaper +70 +70 +87\n BTC +1 +1").is_err());
        assert!(plan("Algo book, 14:00\nPnL ($) 24h 30D All\nPaper +70 +70 +87\nFunding paid today: 12.", &words(), &mut Rng::new(1)).is_err());
        assert!(parse("Algo book, 14:00\nPnL ($) 24h 30D All\nShared +70 +70 +87").is_err());
        assert!(parse("Algo book, 14:00\nNo open positions.").is_err());
        assert!(parse("PnL summary, 14:00\nPnL ($) 24h 30D All").is_err());
    }
}
