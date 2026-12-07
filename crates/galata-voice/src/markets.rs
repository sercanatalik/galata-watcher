//! The market update's script: the day's biggest movers.
//!
//! The update is a table of every watched market, grouped by asset class;
//! the classes are not said. The script ranks those
//! whose 24-hour change is 1% or more by the size of the change, and names
//! the first three, or five where the setting asks, biggest first, with the
//! price of the biggest only. A market that moved less is not named.

use galata_watcher::markets::CLASSES;

use crate::alerts::Unrecognised;
use crate::say::{self, Dir};
use crate::summary::{Fact, Figure, Plan, Said, list, mood};
use crate::words::{Rng, Words};

/// A market counts as a mover from this change, in percent.
pub const MOVER_PCT: f64 = 1.0;

/// One market's row of the update.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub market: String,
    /// The last price as written; `None` where the update has none.
    pub last: Option<String>,
    /// The 24-hour change in percent; `None` where the update has none.
    pub change: Option<f64>,
}

/// Read the update. Every line must be one the rules know: the heading, the
/// header row, an asset class's name over its markets, or a market's row of a
/// price and three changes. A class's name must have a market under it.
pub fn parse(text: &str) -> Result<Vec<Row>, Unrecognised> {
    let bad = |why: String| Unrecognised(format!("market update: {why}"));
    let mut lines = text.lines();
    let heading = lines.next().unwrap_or_default();
    if !heading.starts_with("Markets, ") {
        return Err(bad(format!("heading `{heading}`")));
    }
    let header: Vec<&str> = lines.next().unwrap_or_default().split_whitespace().collect();
    if header != ["last", "24h%", "H%", "L%"] {
        return Err(bad(format!("header `{}`", header.join(" "))));
    }
    let mut rows = Vec::new();
    // A class's name, until a market follows it.
    let mut open_class: Option<&str> = None;
    for line in lines {
        if CLASSES.contains(&line) {
            if let Some(class) = open_class {
                return Err(bad(format!("class `{class}` with no market")));
            }
            open_class = Some(line);
            continue;
        }
        let cells: Vec<&str> = line.split_whitespace().collect();
        let [market, last, change, high, low] = cells[..] else {
            return Err(bad(format!("row `{line}`")));
        };
        let na = |cell: &str| cell == "n/a";
        if !(na(last) || say::is_price(last)) || [change, high, low].iter().any(|c| !(na(c) || say::change(c).is_some())) {
            return Err(bad(format!("row `{line}`")));
        }
        open_class = None;
        rows.push(Row { market: market.to_string(), last: (!na(last)).then(|| last.to_string()), change: say::change(change) });
    }
    if let Some(class) = open_class {
        return Err(bad(format!("class `{class}` with no market")));
    }
    if rows.is_empty() {
        return Err(bad("no market".into()));
    }
    Ok(rows)
}

/// The movers: at or past 1%, biggest first, at most `top`.
pub fn movers(rows: &[Row], top: usize) -> Vec<&Row> {
    let mut moved: Vec<&Row> = rows.iter().filter(|r| r.change.is_some_and(|c| c.abs() >= MOVER_PCT)).collect();
    // A stable sort: of two equal moves, the watchlist's first stays first.
    moved.sort_by(|a, b| b.change.map(f64::abs).partial_cmp(&a.change.map(f64::abs)).unwrap_or(std::cmp::Ordering::Equal));
    moved.truncate(top);
    moved
}

/// What the update's script says.
pub fn plan(text: &str, top: usize, words: &Words, rng: &mut Rng) -> Result<Plan, Unrecognised> {
    let rows = parse(text)?;
    let p = &words.phrases;
    let missing = |key: &str| Unrecognised(format!("market update: no phrase under `{key}`"));
    let fixed = |key: &str, said: Said, rng: &mut Rng| -> Result<Plan, Unrecognised> {
        let line = p.say(key, &[], rng).ok_or_else(|| missing(key))?;
        Ok(Plan { before: Vec::new(), body: vec![line], after: Vec::new(), facts: Vec::new(), mood: None, said })
    };
    if rows.iter().all(|r| r.change.is_none()) {
        return fixed("markets.unavailable", Said::Unavailable, rng);
    }
    let named = movers(&rows, top);
    if named.is_empty() {
        return fixed("markets.still", Said::Still, rng);
    }

    let dir_word = |d: Dir, rng: &mut Rng| p.say(if d == Dir::Up { "dir.up" } else { "dir.down" }, &[], rng).unwrap_or_default();
    let dirs: Vec<Dir> = named.iter().map(|r| Dir::of(r.change.unwrap_or(0.0))).collect();
    let mood = mood(&dirs);
    let mut body = Vec::new();
    let mut facts = Vec::new();
    body.push(p.say("markets.open", &[], rng).ok_or_else(|| missing("markets.open"))?);
    let mood_key = format!("markets.mood.{mood}");
    body.push(p.say(&mood_key, &[], rng).ok_or_else(|| missing(&mood_key))?);
    let mut rest = Vec::new();
    for (i, (row, dir)) in named.iter().zip(&dirs).enumerate() {
        let market = words.names.market(&row.market);
        let change = say::percent(row.change.unwrap_or(0.0));
        let mut slots = vec![("market", market.clone()), ("dir", dir_word(*dir, rng)), ("change", change.clone())];
        facts.push(Fact {
            subject: market.clone(),
            figure: Figure::Move,
            said: Some(change),
            dir: Some(*dir),
            note: if i == 0 { "the biggest mover" } else { "" },
        });
        if i == 0 {
            if let Some(last) = &row.last {
                slots.push(("price", last.clone()));
                facts.push(Fact { subject: market, figure: Figure::Price, said: Some(last.clone()), dir: None, note: "" });
            }
            body.push(p.say("markets.leader", &slots, rng).ok_or_else(|| missing("markets.leader"))?);
        } else {
            rest.push(p.say("markets.item", &slots, rng).ok_or_else(|| missing("markets.item"))?);
        }
    }
    if !rest.is_empty() {
        body.push(p.say("markets.rest", &[("list", list(&rest))], rng).ok_or_else(|| missing("markets.rest"))?);
    }
    if let Some(close) = rng.pick(p.all("markets.close")) {
        body.push(close.clone());
    }
    let said = Said::Movers { movers: named.iter().map(|r| (r.market.clone(), r.change.unwrap_or(0.0))).collect() };
    let mood = match mood {
        "down" => "all falling",
        "up" => "all rising",
        _ => "mixed",
    };
    Ok(Plan { before: Vec::new(), body, after: Vec::new(), facts, mood: Some(mood), said })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words() -> Words {
        Words::built_in()
    }

    /// An update with invented prices and changes.
    fn update(rows: &[&str]) -> String {
        format!("Markets, 14:30\nlast 24h% H% L%\n{}", rows.join("\n"))
    }

    const TWELVE: [&str; 13] = [
        "BTC 61,240.5 -8.94 -9.6 +0.4",
        "ETH 2,901.25 -3.10 -4.0 +0.2",
        "HYPE 40.125 +2.20 -0.5 +3.1",
        "SP500 6,000.25 -1.05 -1.2 +0.1",
        "CL 64.051 +1.40 -0.2 +1.9",
        "GOLD 4,100.5 -1.30 -1.6 +0.3",
        "EUR 1.08512 +0.12 -0.1 +0.2",
        "NVDA 180.25 -8.10 -8.8 +0.5",
        "AMD 447.24 -9.18 -9.9 +0.2",
        "BABA 90.125 +4.75 -0.3 +5.0",
        "GOOGL 310.5 -2.60 -3.0 +0.1",
        "MU 120.75 +1.95 -0.4 +2.2",
        "ZZZ 12.5 -5.50 -6.0 +0.1",
    ];

    fn said(text: &str, top: usize, seed: u64) -> String {
        plan(text, top, &words(), &mut Rng::new(seed)).unwrap().by_phrases()
    }

    #[test]
    fn three_of_many_biggest_first_and_no_other() {
        let text = update(&TWELVE);
        for seed in 0..40 {
            let s = said(&text, 3, seed);
            let (amd, btc, nvda) = (s.find("A M D").unwrap(), s.find("Bitcoin").unwrap(), s.find("Nvidia").unwrap());
            assert!(amd < btc && btc < nvda, "{s}");
            for part in ["9.2 percent", "8.9 percent", "8.1 percent", "447.24"] {
                assert!(s.contains(part), "`{part}` missing: {s}");
            }
            for other in ["ZZZ", "Alibaba", "Ethereum", "Google", "euro", "61,240.5", "180.25", "5.5 percent"] {
                assert!(!s.contains(other), "`{other}` named: {s}");
            }
        }
    }

    #[test]
    fn five_where_the_setting_asks() {
        let s = said(&update(&TWELVE), 5, 1);
        for name in ["A M D", "Bitcoin", "Nvidia", "ZZZ", "Alibaba"] {
            assert!(s.contains(name), "{name}: {s}");
        }
        assert!(!s.contains("Ethereum"), "{s}");
    }

    #[test]
    fn a_still_day_names_no_market() {
        let text = update(&["BTC 61,240.5 -0.94 -1.6 +0.4", "ETH 2,901.25 +0.99 -0.1 +1.2"]);
        let p = plan(&text, 3, &words(), &mut Rng::new(1)).unwrap();
        let s = p.by_phrases();
        assert!(s.contains("one percent") && !s.contains("Bitcoin") && !s.contains("Ethereum"), "{s}");
        assert_eq!(p.said, Said::Still);
        assert!(p.facts.is_empty());
    }

    #[test]
    fn fewer_movers_than_the_setting_names_those() {
        let text = update(&["BTC 61,240.5 -2.50 -2.6 +0.4", "ETH 2,901.25 +1.00 -0.1 +1.2", "GOLD 4,100.5 +0.30 -0.1 +0.4"]);
        let s = said(&text, 5, 1);
        assert!(s.contains("Bitcoin") && s.contains("Ethereum") && !s.contains("gold"), "{s}");
        assert!(s.contains("2.5 percent") && s.contains("1 percent"), "{s}");
    }

    #[test]
    fn a_market_exactly_at_one_percent_is_a_mover_and_just_under_is_not() {
        let rows = parse(&update(&["BTC 1 +1.00 +0.0 +0.0", "ETH 1 -0.99 +0.0 +0.0"])).unwrap();
        assert_eq!(movers(&rows, 3).iter().map(|r| r.market.as_str()).collect::<Vec<_>>(), ["BTC"]);
    }

    #[test]
    fn no_changes_given_says_so_names_no_market_and_leaves_nothing_for_the_model() {
        let text = update(&["BTC 61,240.5 n/a n/a n/a", "ETH 2,901.25 n/a n/a n/a", "ZZZ n/a n/a n/a n/a"]);
        let p = plan(&text, 3, &words(), &mut Rng::new(1)).unwrap();
        let s = p.by_phrases();
        assert!(s.contains("not available") || s.contains("No twenty-four hour changes"), "{s}");
        assert!(!s.contains("Bitcoin") && !s.contains("Ethereum") && !s.contains("ZZZ"), "{s}");
        assert!(p.facts.is_empty());
        assert_eq!(p.said, Said::Unavailable);
    }

    #[test]
    fn some_changes_missing_ranks_the_rest() {
        let text = update(&["BTC 61,240.5 n/a n/a n/a", "ETH 2,901.25 -3.10 n/a n/a"]);
        let s = said(&text, 3, 1);
        assert!(s.contains("Ethereum") && !s.contains("Bitcoin"), "{s}");
    }

    #[test]
    fn the_mood_agrees_with_the_movers() {
        let up = ["rising", "higher", "green", "up.", "mixed", "both directions", "split"];
        let all_down = update(&TWELVE);
        for seed in 0..60 {
            let p = plan(&all_down, 3, &words(), &mut Rng::new(seed)).unwrap();
            assert_eq!(p.mood, Some("all falling"));
            let mood_line = &p.body[1];
            assert!(up.iter().all(|w| !mood_line.contains(w)), "{mood_line}");
            assert!(!p.by_phrases().contains(" up ") && !p.by_phrases().contains("ahead") && !p.by_phrases().contains("higher"), "{}", p.by_phrases());
        }
        let all_up = update(&["BTC 1 +2.00 +0.0 +0.0", "ETH 1 +3.00 +0.0 +0.0"]);
        let mixed = update(&["BTC 1 +2.00 +0.0 +0.0", "ETH 1 -3.00 +0.0 +0.0"]);
        for seed in 0..60 {
            let p = plan(&all_up, 3, &words(), &mut Rng::new(seed)).unwrap();
            assert_eq!(p.mood, Some("all rising"));
            assert!(!p.by_phrases().contains("down") && !p.by_phrases().contains(" off ") && !p.by_phrases().contains("lower") && !p.by_phrases().contains("red"), "{}", p.by_phrases());
            assert_eq!(plan(&mixed, 3, &words(), &mut Rng::new(seed)).unwrap().mood, Some("mixed"));
        }
    }

    #[test]
    fn a_fixed_seed_is_reproducible_and_seeds_differ_in_wording_but_agree_in_figures() {
        let text = update(&TWELVE);
        assert_eq!(said(&text, 3, 9), said(&text, 3, 9));
        let scripts: std::collections::HashSet<String> = (0..30).map(|seed| said(&text, 3, seed)).collect();
        assert!(scripts.len() > 5, "thirty seeds gave {} scripts", scripts.len());
        let facts = plan(&text, 3, &words(), &mut Rng::new(1)).unwrap().facts;
        for seed in 0..30 {
            assert_eq!(plan(&text, 3, &words(), &mut Rng::new(seed)).unwrap().facts, facts);
        }
    }

    #[test]
    fn the_facts_for_the_model_are_the_movers_and_the_leaders_price() {
        let facts = plan(&update(&TWELVE), 3, &words(), &mut Rng::new(1)).unwrap().facts;
        let shown: Vec<(String, Option<String>, Option<Dir>)> = facts.iter().map(|f| (f.subject.clone(), f.said.clone(), f.dir)).collect();
        assert_eq!(
            shown,
            [
                ("A M D".to_string(), Some("9.2 percent".to_string()), Some(Dir::Down)),
                ("A M D".to_string(), Some("447.24".to_string()), None),
                ("Bitcoin".to_string(), Some("8.9 percent".to_string()), Some(Dir::Down)),
                ("Nvidia".to_string(), Some("8.1 percent".to_string()), Some(Dir::Down)),
            ]
        );
    }

    #[test]
    fn markets_grouped_by_class_read_as_the_same_rows() {
        let flat = update(&TWELVE);
        let grouped = update(&[
            "Crypto", TWELVE[0], TWELVE[1], TWELVE[2],
            "Indices", TWELVE[3],
            "Stocks", TWELVE[7], TWELVE[8], TWELVE[9], TWELVE[10], TWELVE[11], TWELVE[12],
            "FX", TWELVE[6],
            "Commodities", TWELVE[4], TWELVE[5],
        ]);
        let by_market = |text: &str| {
            let mut rows = parse(text).unwrap();
            rows.sort_by(|a, b| a.market.cmp(&b.market));
            rows
        };
        assert_eq!(by_market(&grouped), by_market(&flat));
        for seed in 0..20 {
            assert_eq!(said(&grouped, 3, seed), said(&flat, 3, seed), "the movers are the same, said alike");
        }
        assert!(!said(&grouped, 5, 1).contains("Crypto"), "a class is not said");
    }

    #[test]
    fn the_watchers_own_update_reads_whole() {
        use galata_watcher::markets::{Quote, text};
        let watchlist: Vec<String> = ["BTC", "xyz:SP500", "xyz:NVDA", "para:10Y", "xyz:EUR", "xyz:GOLD", "flx:OIL", "xyz:GONE"].map(String::from).to_vec();
        let quote = |last: &str, prev: &str| Quote { last: last.parse().unwrap(), prev_day: Some(prev.parse().unwrap()), high: None, low: None };
        let quotes = std::collections::HashMap::from([
            ("BTC".to_string(), quote("47462", "46340")),
            ("xyz:SP500".to_string(), quote("7206.8", "7307.6")),
            ("xyz:NVDA".to_string(), quote("129.81", "140.43")),
            ("para:10Y".to_string(), quote("5.0129", "5.0422")),
            ("xyz:EUR".to_string(), quote("1.0875", "1.0817")),
            ("xyz:GOLD".to_string(), quote("3753.6", "3803")),
            ("flx:OIL".to_string(), quote("80", "80")),
        ]);
        let sent = text("17:50", &watchlist, &quotes, &Default::default());
        let rows = parse(&sent).unwrap_or_else(|e| panic!("{e:?}: {sent}"));
        assert_eq!(rows.len(), watchlist.len(), "{sent}");
        assert_eq!(movers(&rows, 1)[0].market, "NVDA");
    }

    #[test]
    fn an_altered_layout_or_an_unknown_line_is_unrecognised() {
        let good = update(&TWELVE);
        assert!(parse(&good).is_ok());
        for bad in [
            good.replace("Markets, 14:30", "Market snapshot 14:30"),
            good.replace("last 24h% H% L%", "last 1h% 24h% H% L%"),
            good.replace("BTC 61,240.5 -8.94 -9.6 +0.4", "BTC 61,240.5 -8.94%"),
            format!("{good}\nVolumes are thin today."),
            format!("{good}\nBTC 61,240.5 down -9.6 +0.4"),
            "Markets, 14:30\nlast 24h% H% L%".to_string(),
            update(&["Crypto"]),
            update(&["Crypto", "Stocks", TWELVE[7]]),
            update(&["Crypto", TWELVE[0], "Stocks"]),
            update(&["Bonds", TWELVE[0]]),
            update(&["crypto", TWELVE[0]]),
        ] {
            assert!(plan(&bad, 3, &words(), &mut Rng::new(1)).is_err(), "{bad}");
        }
    }
}
