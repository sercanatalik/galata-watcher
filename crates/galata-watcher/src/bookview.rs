//! **The PnL summary by sub-book** (`summary-by-book`).
//!
//! galata-risk names the owner's sub-books (`risk-by-book`): groups of
//! accounts, each measured under the book's Σ with its gross, its VaR alone
//! and its share of the book's VaR, and each strategy on its accounts as a
//! part. Where the measurement states them, the summary is laid out by them:
//!
//! ```text
//! PnL ($)      24h    30D    All
//! Options     +500    n/a +1,000
//! Main      +2,000 +3,000 +3,000
//! Algo        +100   +100   +100
//!  algo1      +120   +120    +50
//! Total     +2,600    n/a +4,100
//! Risk ($)   Gross    VaR  Share
//! Options    30.0k  1,500    30%
//! Main       50.0k  3,000    62%
//! Algo       10.0k    500     8%
//!  algo1     10.0k    500
//! Book       90.0k  5,000
//! ```
//!
//! then the options' figures, the positions under each sub-book, the last
//! trades, and what could not be stated. An algo's row is its own strategy on
//! the shared real account (the drill-down's): its 24h and 30D are realised,
//! fees and funding included; its All counts its open positions too.
//!
//! Without sub-books, the summary is as it was ([`crate::pnl::message_full`]).

use std::collections::HashMap;

use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use serde_json::Value;

use crate::client::{AccountRef, Client};
use crate::daypnl;
use crate::message::{Align, Fit, Message, bold, text as words};
use crate::names;
use crate::pnl::{Trade, WIDTH, Windows, XYZ};
use crate::risk::BookRisk;
use crate::source::Position;

/// One sub-book as galata-risk states it.
#[derive(Debug, Clone, PartialEq)]
pub struct SubBook {
    pub name: String,
    /// The accounts the configuration names for it: `venue/alias`, or
    /// `venue/*` for a venue's every account.
    pub configured: Vec<String>,
    pub gross_usd: f64,
    pub var_alone_usd: Option<f64>,
    pub share_pct: Option<f64>,
    pub parts: Vec<Part>,
}

/// One strategy within a sub-book.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub strategy: String,
    pub gross_usd: f64,
    pub var_alone_usd: Option<f64>,
    /// Factors its record holds that the book does not value.
    pub unvalued: Vec<String>,
}

impl SubBook {
    /// Whether the configuration names `account` for it.
    pub fn names(&self, account: &AccountRef) -> bool {
        let path = account.path();
        self.configured
            .iter()
            .any(|c| *c == path || c.strip_suffix("/*").is_some_and(|v| v == account.venue))
    }
}

/// The sub-books of `/v1/risk`'s answer; none where it states none.
pub fn read(answer: Option<&Value>) -> Vec<SubBook> {
    let Some(books) = answer.and_then(|a| a["measurement"]["books"].as_array()) else {
        return Vec::new();
    };
    let strings = |v: &Value| -> Vec<String> {
        v.as_array()
            .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    };
    books
        .iter()
        .filter_map(|b| {
            Some(SubBook {
                name: b["name"].as_str()?.to_string(),
                configured: strings(&b["configured"]),
                gross_usd: b["gross_usd"].as_f64()?,
                var_alone_usd: b["var_alone_usd"].as_f64(),
                share_pct: b["share_pct"].as_f64(),
                parts: b["parts"]
                    .as_array()
                    .map(|ps| {
                        ps.iter()
                            .filter_map(|p| {
                                Some(Part {
                                    strategy: p["strategy"].as_str()?.to_string(),
                                    gross_usd: p["gross_usd"].as_f64()?,
                                    var_alone_usd: p["var_alone_usd"].as_f64(),
                                    unvalued: strings(&p["unvalued"]),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// The sub-book `account` is in, if any names it.
pub fn book_of<'a>(books: &'a [SubBook], account: &AccountRef) -> Option<&'a str> {
    books.iter().find(|b| b.names(account)).map(|b| b.name.as_str())
}

/// One algo on a real account, under its sub-book.
#[derive(Debug, Clone, PartialEq)]
pub struct AlgoRow {
    pub name: String,
    pub book: String,
    /// Realised over 24 hours and 30 days, fees and funding included.
    pub day: Option<Decimal>,
    pub month: Option<Decimal>,
    /// Over its account's history, its open positions included.
    pub all: Option<Decimal>,
}

/// Each algo on a real account in a sub-book, from its account's strategy
/// drill-down; none where the registry or the drill-down cannot be read.
pub async fn algo_rows(client: &Client, books: &[SubBook]) -> Vec<AlgoRow> {
    let Ok(listed) = client.algos().await else { return Vec::new() };
    let mut out = Vec::new();
    let mut accounts: Vec<AccountRef> = listed.iter().filter(|a| !a.on_paper()).map(|a| a.account()).collect();
    accounts.sort();
    accounts.dedup();
    for account in accounts {
        let Some(book) = book_of(books, &account) else { continue };
        let mut totals: [HashMap<String, Decimal>; 3] = Default::default();
        for (i, period) in ["24h", "30d", "all"].iter().enumerate() {
            let path = format!("/v1/strategies/{}/{}", account.venue, account.alias);
            let Ok(answer) = client.get_json::<Value>(&path, &[("period", period.to_string())]).await else {
                continue;
            };
            for s in answer["strategies"].as_array().into_iter().flatten() {
                if let (Some(name), Some(total)) = (s["strategy"].as_str(), s["total"].as_str().and_then(|t| t.parse().ok())) {
                    totals[i].insert(name.to_string(), total);
                }
            }
        }
        for a in listed.iter().filter(|a| a.account() == account) {
            let [day, month, all] = totals.each_ref().map(|t| t.get(&a.name).copied());
            // An algo that never traded here has no strategy in the drill-down.
            if day.is_none() && month.is_none() && all.is_none() {
                continue;
            }
            out.push(AlgoRow { name: a.name.clone(), book: book.to_string(), day, month, all });
        }
    }
    out
}

/// What the layout states.
pub struct View<'a> {
    pub time: &'a str,
    pub windows: &'a [(AccountRef, Windows)],
    pub positions: &'a [Position],
    pub pnl: &'a HashMap<String, Decimal>,
    pub trades: &'a [(String, Trade)],
    pub underlying_marks: &'a HashMap<String, Decimal>,
    pub display: &'a names::Display,
    pub spot: &'a names::SpotPairs,
    pub books: &'a [SubBook],
    pub algos: &'a [AlgoRow],
    pub risk: &'a BookRisk,
}

/// Summed where every part is known.
fn sum(xs: impl IntoIterator<Item = Option<Decimal>>) -> Option<Decimal> {
    xs.into_iter().sum()
}

/// A figure with no sign: `30.0k`, `5,000`.
fn plain(v: f64) -> String {
    Decimal::from_f64(v).map_or("n/a".into(), |d| daypnl::short(d.abs()).trim_start_matches('+').to_string())
}

/// A signed figure: `+20.0k`, `-300`.
fn signed(v: Option<f64>) -> String {
    v.and_then(Decimal::from_f64).map_or("n/a".into(), daypnl::short)
}

/// The summary laid out by sub-book.
pub fn message(v: &View) -> Message {
    let fit = Fit { width: WIDTH, shrink: 0 };
    let mut m = Message::new().icon("📊").line(vec![bold(format!("PnL summary, {}", v.time))]);
    let mut notes: Vec<String> = Vec::new();
    // Each watched account under its sub-book; one no sub-book names
    // stands as itself, after them.
    let group = |a: &AccountRef| book_of(v.books, a).map_or_else(|| v.display.of(a).to_string(), str::to_string);
    // An account holding nothing with nothing to say is left out, as the
    // summary has always left it ([`Windows::is_idle`]).
    let holds = |a: &AccountRef| v.positions.iter().any(|p| &p.account == a);
    let windows: Vec<&(AccountRef, Windows)> = v.windows.iter().filter(|(a, w)| !w.is_idle(holds(a))).collect();
    let mut order: Vec<String> = v.books.iter().map(|b| b.name.clone()).collect();
    for (a, _) in &windows {
        let g = group(a);
        if !order.contains(&g) {
            order.push(g);
        }
    }

    // PnL by sub-book, each algo beneath its own.
    let short = |d: Option<Decimal>| d.map_or("n/a".into(), daypnl::short);
    let mut rows = vec![vec!["PnL ($)".to_string(), "24h".into(), "30D".into(), "All".into()]];
    let mut totals: [Vec<Option<Decimal>>; 3] = Default::default();
    let mut changes = Vec::new();
    for g in &order {
        let own: Vec<&Windows> = windows.iter().filter(|(a, _)| &group(a) == g).map(|(_, w)| w).collect();
        if own.is_empty() {
            continue;
        }
        let w = [sum(own.iter().map(|w| w.day)), sum(own.iter().map(|w| w.month)), sum(own.iter().map(|w| w.all_time))];
        for (t, x) in totals.iter_mut().zip(w) {
            t.push(x);
        }
        if own.iter().any(|w| w.value_change) {
            changes.push(g.clone());
        }
        rows.push(vec![g.clone(), short(w[0]), short(w[1]), short(w[2])]);
        for a in v.algos.iter().filter(|a| &a.book == g) {
            rows.push(vec![format!(" {}", a.name), short(a.day), short(a.month), short(a.all)]);
        }
    }
    if rows.len() > 2 {
        let [d, mo, al] = totals.map(sum);
        rows.push(vec!["Total".into(), short(d), short(mo), short(al)]);
    }
    m = m.table_fit(rows, &[Align::Left, Align::Right, Align::Right, Align::Right], 1, fit);
    if !changes.is_empty() {
        notes.push(format!("{}: value change.", changes.join(", ")));
    }
    if !v.algos.is_empty() {
        let names: Vec<&str> = v.algos.iter().map(|a| a.name.as_str()).collect();
        notes.push(format!("{}: 24h/30D realised; All with open.", names.join(", ")));
    }

    // Risk by sub-book, each algo beneath its own.
    m = with_risk(m, v, &mut notes);

    // Positions under each sub-book.
    let names = names::names_with(
        v.positions.iter().map(|p| p.market.as_str()).chain(v.trades.iter().map(|(_, t)| t.market.as_str())),
        v.spot,
    );
    if v.positions.is_empty() {
        m = m.line(vec![words("No open positions.")]);
    } else {
        let mut rows: Vec<Vec<String>> = vec![vec!["Positions ($)".into(), "Δ".into(), "24h".into()]];
        let mut groups = order.clone();
        for p in v.positions {
            let g = group(&p.account);
            if !groups.contains(&g) {
                groups.push(g);
            }
        }
        for g in &groups {
            let own: Vec<&Position> = v.positions.iter().filter(|p| &group(&p.account) == g).collect();
            if own.is_empty() {
                continue;
            }
            rows.push(vec![g.clone()]);
            for p in &own {
                let name = &names[&p.market];
                rows.push(vec![
                    format!(" {}", name.strip_prefix(XYZ).unwrap_or(name)),
                    short(daypnl::delta_usd(p, v.underlying_marks)),
                    short(v.pnl.get(&daypnl::key(p)).copied()),
                ]);
            }
            // What the day's PnL holds beyond the positions listed.
            let accounts: Vec<&&(AccountRef, Windows)> = windows.iter().filter(|(a, _)| &group(a) == g).collect();
            if !accounts.is_empty() && accounts.iter().all(|(_, w)| !w.value_change) {
                let day = sum(accounts.iter().map(|(_, w)| w.day));
                let listed = sum(own.iter().map(|p| v.pnl.get(&daypnl::key(p)).copied()));
                if let (Some(day), Some(listed)) = (day, listed) {
                    rows.push(vec![" closed / other".into(), String::new(), daypnl::short(day - listed)]);
                }
            }
        }
        m = m.table_fit(rows, &[Align::Left, Align::Right, Align::Right], 1, fit);
    }

    m = crate::pnl::with_trades(m, v.trades, &names);
    for n in notes {
        m = m.line(vec![words(n)]);
    }
    m
}

/// The risk table, the largest factor and the options' figures.
fn with_risk(mut m: Message, v: &View, notes: &mut Vec<String>) -> Message {
    let fit = Fit { width: WIDTH, shrink: 0 };
    match v.risk {
        BookRisk::Measured { var_99_usd, gross_usd, largest, stale_min, options, .. } => {
            let head = match stale_min {
                Some(min) => format!("Risk {min}m old"),
                None => "Risk ($)".to_string(),
            };
            let mut rows = vec![vec![head, "Gross".into(), "VaR".into(), "Share".into()]];
            let pct = |p: Option<f64>| p.map_or(String::new(), |p| format!("{:.0}%", p));
            for b in v.books {
                rows.push(vec![
                    b.name.clone(),
                    plain(b.gross_usd),
                    b.var_alone_usd.map_or("n/a".into(), plain),
                    pct(b.share_pct),
                ]);
                for a in v.algos.iter().filter(|a| a.book == b.name) {
                    let Some(p) = b.parts.iter().find(|p| p.strategy == a.name) else { continue };
                    rows.push(vec![
                        format!(" {}", a.name),
                        plain(p.gross_usd),
                        p.var_alone_usd.map_or("n/a".into(), plain),
                        String::new(),
                    ]);
                    if !p.unvalued.is_empty() {
                        notes.push(format!(
                            "⚠ {}: its record holds {} the venue does not; left out of its risk.",
                            a.name,
                            p.unvalued.join(", ")
                        ));
                    }
                }
            }
            rows.push(vec![
                "Book".into(),
                gross_usd.map_or("n/a".into(), plain),
                plain(*var_99_usd),
                largest.as_ref().map_or(String::new(), |(f, s)| format!("{f} {s:.0}%")),
            ]);
            m = m.table_fit(rows, &[Align::Left, Align::Right, Align::Right, Align::Right], 1, fit);
            m = m.line(vec![words("VaR 1-day 99%; Share of the book's VaR.")]);
            if let Some(o) = options {
                let g = o.greeks;
                let mut rows = vec![vec!["Options ($)".to_string(), String::new(), String::new(), String::new()]];
                if let Some(g) = g {
                    rows.push(vec!["Delta".into(), signed(g.delta), "Gamma 1%".into(), signed(g.gamma_1pct)]);
                    rows.push(vec!["Vega/vol".into(), signed(g.vega_point), "Theta/d".into(), signed(g.theta_day)]);
                }
                rows.push(vec![
                    "Γ loss 99".into(),
                    o.gamma_loss_99_usd.map_or("n/a".into(), plain),
                    format!("Vega +{}", o.vega_shock_points),
                    o.vega_loss_usd.map_or("n/a".into(), plain),
                ]);
                m = m.table_fit(rows, &[Align::Left, Align::Right, Align::Left, Align::Right], 1, fit);
            }
            m
        }
        BookRisk::Unmeasured { what, why } => m.line(vec![words(format!("Risk not measured: {what}, {why}."))]),
        BookRisk::Unavailable => m.line(vec![words("Risk unavailable.")]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::{OptionTotals, UsdGreeks};
    use serde_json::json;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn w(day: &str, month: Option<&str>, all: &str) -> Windows {
        Windows { day: Some(d(day)), month: month.map(d), all_time: Some(d(all)), value_change: false }
    }

    fn answer() -> Value {
        json!({"measurement": {"books": [
            {"name": "Options", "configured": ["derive-xyz/*"], "gross_usd": 30000.0, "var_alone_usd": 1500.0, "share_pct": 30.0, "parts": []},
            {"name": "Main", "configured": ["hyperliquid/acct1"], "gross_usd": 50000.0, "var_alone_usd": 3000.0, "share_pct": 62.0, "parts": []},
            {"name": "Algo", "configured": ["hyperliquid/acct2"], "gross_usd": 10000.0, "var_alone_usd": 500.0, "share_pct": 8.0,
             "parts": [
                {"strategy": "algo1", "gross_usd": 10000.0, "var_alone_usd": 500.0, "unvalued": ["GOLD"]},
                {"strategy": "hyperliquid", "gross_usd": 100.0, "var_alone_usd": 10.0, "unvalued": []}
             ]}
        ]}})
    }

    fn risk() -> BookRisk {
        BookRisk::Measured {
            var_99_usd: 5000.0,
            gross_usd: Some(90000.0),
            largest: Some(("ETH".into(), 50.0)),
            stale_min: None,
            options: Some(OptionTotals {
                gamma_loss_99_usd: Some(0.0),
                vega_loss_usd: Some(100.0),
                vega_shock_points: 5.0,
                greeks: Some(UsdGreeks { delta: Some(20000.0), gamma_1pct: Some(4000.0), vega_point: Some(-20.0), theta_day: Some(-300.0) }),
            }),
            strategies: Default::default(),
        }
    }

    #[test]
    fn the_summary_is_laid_out_by_sub_book_with_each_algo_beneath_its_own() {
        let books = read(Some(&answer()));
        assert_eq!(books.len(), 3);
        let (s3, a1, a2) = (AccountRef::new("derive-xyz", "s3"), AccountRef::new("hyperliquid", "acct1"), AccountRef::new("hyperliquid", "acct2"));
        assert_eq!(book_of(&books, &s3), Some("Options"));
        let windows = vec![(s3, w("500", None, "1000")), (a1.clone(), w("2000", Some("3000"), "3000")), (a2, w("100", Some("100"), "100"))];
        let algos = vec![AlgoRow { name: "algo1".into(), book: "Algo".into(), day: Some(d("120")), month: Some(d("120")), all: Some(d("50")) }];
        let positions = vec![Position { account: a1, market: "BTC".into(), size: d("1"), mark: Some(d("10000")), liquidation: None, delta: None }];
        let r = risk();
        let view = View {
            time: "17:00",
            windows: &windows,
            positions: &positions,
            pnl: &HashMap::new(),
            trades: &[],
            underlying_marks: &HashMap::new(),
            display: &names::Display::default(),
            spot: &names::SpotPairs::new(),
            books: &books,
            algos: &algos,
            risk: &r,
        };
        let msg = message(&view);
        let t = msg.plain();
        let html = msg.html();
        println!("{html}");
        // Each table's line fits the phone; words wrap.
        for block in html.split("<pre>").skip(1) {
            let block = block.split("</pre>").next().unwrap();
            for line in block.lines() {
                let shown = line.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">");
                assert!(shown.chars().count() <= WIDTH, "{shown:?} is wider than the phone");
            }
        }
        for want in [
            "PnL summary, 17:00",
            "Options",
            " algo1",
            "Total",
            "Risk ($)",
            "Book",
            "ETH 50%",
            "Positions ($)",
            "⚠ algo1: its record holds GOLD",
            "algo1: 24h/30D realised",
        ] {
            assert!(t.contains(want), "{want:?} missing: {t}");
        }
        assert!(!t.contains(" hyperliquid"), "a strategy that is no algo is not a row: {t}");
        // The algo sits beneath its own sub-book, in PnL and in risk.
        let after = |a: &str, b: &str| t.find(a).zip(t.rfind(b)).is_some_and(|(x, y)| x < y);
        assert!(after("Algo", " algo1"), "{t}");
        // Totals: 500 + 2000 + 100 = 2,600; 30D unknown where a part is.
        assert!(t.lines().any(|l| l.starts_with("Total") && l.contains("+2,600") && l.contains("n/a")), "{t}");
        println!("{t}");
    }

    #[test]
    fn no_sub_books_read_as_none() {
        assert!(read(None).is_empty());
        assert!(read(Some(&json!({"measurement": {}}))).is_empty());
    }
}
