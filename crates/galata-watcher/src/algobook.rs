//! **The algos' positions and the net position, in the PnL summary**
//! (`summary-algos-net`).
//!
//! The book's checks, digest and summary leave paper accounts out: they are
//! not the owner's. The summary now states them beneath the book, apart:
//! each registered algo's open positions from its paper account, with each
//! one's value (`Δ`) and unrealised PnL, and each market's PnL realised over
//! the last 24 hours (`summary-algo-realised`: its fills' closed PnL less
//! their fees, a market closed out included), then the net value per
//! underlying across the book and the algos together.
//!
//! An underlying is a market's name less its dex (`xyz:GOLD` is `GOLD`) and
//! less a perpetual's suffix (`ETH-PERP` is `ETH`), and an option's
//! underlying (`ETH-20270129-1600-P` is `ETH`), so that one asset held on
//! two venues nets. An algo registry or account that cannot be read is said,
//! never a failed summary.

use std::collections::{BTreeMap, HashMap};

use rust_decimal::Decimal;

use crate::client::{self, Client};
use crate::daypnl::{self, short};
use crate::message::{Align, Fit, Message, text as words};
use crate::names;
use crate::risk::{self, BookRisk};
use crate::source::Position;

/// One position an algo holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Holding {
    /// The algo's name, as its registry states it.
    pub algo: String,
    /// `BTC`, `xyz:GOLD`.
    pub market: String,
    /// Size times mark, signed.
    pub value: Option<Decimal>,
    pub unrealised: Option<Decimal>,
}

/// What one algo realised in one market over the last 24 hours: its fills'
/// closed PnL less their fees.
#[derive(Debug, Clone, PartialEq)]
pub struct Realised {
    pub algo: String,
    pub market: String,
    pub pnl: Decimal,
}

/// How far back realised PnL is summed.
const REALISED_MS: u64 = 24 * 60 * 60 * 1000;

/// Hyperliquid's builder dex, left off a name as the summary's trades do.
const XYZ: &str = "xyz:";

/// The algos' positions and each holding algo's own risk.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AlgoBook {
    pub holdings: Vec<Holding>,
    /// Each algo holding a position, with its paper account's measurement
    /// (`/v1/risk/paper/{alias}`): measured apart from the book, never in it.
    pub risk: Vec<(String, BookRisk)>,
    /// Each algo's realised PnL by market over the last 24 hours.
    pub realised: Vec<Realised>,
}

/// The algos' positions: `None` where they could not be read.
pub type Algos = Option<AlgoBook>;

/// Every registered algo's open positions, in the registry's order, and
/// the risk of each that holds one.
pub async fn fetch(client: &Client, now_ms: u64) -> Algos {
    let listed = match client.algos().await {
        Ok(listed) => listed,
        // A galata-markets that predates the registry has no algos.
        Err(client::ClientError::Refused { status: 404, .. }) => return Some(AlgoBook::default()),
        Err(_) => return None,
    };
    let mut out = AlgoBook::default();
    for algo in listed {
        let account = algo.account();
        let now = match client.now(&account).await {
            Ok(now) => now,
            // An account holding nothing yet.
            Err(client::ClientError::Refused { status: 404, .. }) => continue,
            Err(_) => return None,
        };
        let before = out.holdings.len();
        if let Some(set) = now.kinds.get("positions") {
            out.holdings.extend(set.rows.iter().filter_map(|row| holding(&algo.name, row)));
        }
        let from_us = (now_ms.saturating_sub(REALISED_MS) * 1_000) as i64;
        let fills = match client.history(&account, "fills", from_us, (now_ms * 1_000) as i64 + 1).await {
            Ok(h) => h.rows,
            Err(client::ClientError::Refused { status: 404, .. }) => Vec::new(),
            Err(_) => return None,
        };
        out.realised.extend(realised(&algo.name, &fills));
        if out.holdings.len() > before {
            // Its own book's risk; one that cannot be had is said.
            let path = format!("/v1/risk/paper/{}", algo.alias);
            let answer = client.get_json::<serde_json::Value>(&path, &[]).await.ok();
            out.risk.push((algo.name.clone(), risk::read(answer.as_ref(), now_ms)));
        }
    }
    Some(out)
}

/// Each market's fills' closed PnL less their fees, in first-fill order.
pub fn realised(algo: &str, fills: &[client::Row]) -> Vec<Realised> {
    let mut out: Vec<Realised> = Vec::new();
    for row in fills {
        let market = client::market(row);
        let pnl = client::dec(row, "closed_pnl").unwrap_or_default() - client::dec(row, "fee").unwrap_or_default();
        match out.iter_mut().find(|r| r.market == market) {
            Some(r) => r.pnl += pnl,
            None => out.push(Realised { algo: algo.to_string(), market, pnl }),
        }
    }
    out
}

fn holding(algo: &str, row: &client::Row) -> Option<Holding> {
    let size = client::dec(row, "size")?;
    if size.is_zero() {
        return None;
    }
    let mark = client::dec(row, "mark");
    Some(Holding {
        algo: algo.to_string(),
        market: client::market(row),
        value: mark.map(|m| size * m),
        unrealised: client::dec(row, "unrealised_pnl").or_else(|| client::dec(row, "unrealized_pnl")),
    })
}

/// One algo's own risk in a line: its VaR and gross, as its paper account is
/// measured apart from the book.
pub fn risk_line(name: &str, r: &BookRisk) -> String {
    match r {
        BookRisk::Measured { var_99_usd, gross_usd, stale_min, .. } => {
            let gross = gross_usd.map_or(String::new(), |g| format!(", gross {}", risk::dollars(g)));
            let stale = stale_min.map_or(String::new(), |m| format!(" ({m}m old)"));
            format!("{name}: VaR 99% {}{gross}{stale}", risk::dollars(*var_99_usd))
        }
        BookRisk::Unmeasured { why, .. } => format!("{name}: risk not measured: {why}"),
        BookRisk::Unavailable => format!("{name}: risk unavailable"),
    }
}

/// The asset a market is in, for netting.
pub fn underlying(market: &str) -> String {
    if let Some(u) = names::option_underlying(market) {
        return u.to_string();
    }
    let bare = market.rsplit(':').next().unwrap_or(market);
    bare.strip_suffix("-PERP").unwrap_or(bare).to_string()
}

/// The book's and the algos' value per underlying, in name order: `None`
/// on a side holding nothing of it. A position whose value is unknown counts
/// nothing.
pub fn net(book: &[Position], underlying_marks: &HashMap<String, Decimal>, algos: &[Holding]) -> Vec<(String, Option<Decimal>, Option<Decimal>)> {
    type Sides = (Option<Decimal>, Option<Decimal>);
    let add = |side: &mut Option<Decimal>, v: Option<Decimal>| *side = Some(side.unwrap_or_default() + v.unwrap_or_default());
    let mut by: BTreeMap<String, Sides> = BTreeMap::new();
    for p in book {
        add(&mut by.entry(underlying(&p.market)).or_default().0, daypnl::delta_usd(p, underlying_marks));
    }
    for h in algos {
        add(&mut by.entry(underlying(&h.market)).or_default().1, h.value);
    }
    by.into_iter().map(|(u, (b, a))| (u, b, a)).collect()
}

/// The summary with the algos' positions and the net position beneath it.
pub fn with_algos(m: Message, algos: &Algos, book: &[Position], underlying_marks: &HashMap<String, Decimal>, width: usize) -> Message {
    let Some(AlgoBook { holdings: algos, risk, realised }) = algos else {
        return m.line(vec![words("Algos: could not be read.")]);
    };
    if algos.is_empty() && realised.is_empty() {
        return m;
    }
    let fit = Fit { width, shrink: 0 };
    let amount = |d: Option<Decimal>| d.map_or("n/a".into(), short);
    // A market held with nothing realised, or closed out, is blank there.
    let blank = |d: Option<Decimal>| d.map_or(String::new(), short);

    // Each algo in the order it first appears; its held markets, then those
    // it closed out.
    let mut names: Vec<&str> = Vec::new();
    for a in algos.iter().map(|h| h.algo.as_str()).chain(realised.iter().map(|r| r.algo.as_str())) {
        if !names.contains(&a) {
            names.push(a);
        }
    }
    let real = |algo: &str, market: &str| realised.iter().find(|r| r.algo == algo && r.market == market).map(|r| r.pnl);
    let mut rows: Vec<Vec<String>> = vec![vec![String::new(), "Δ".into(), "uPnL".into(), "Real".into()]];
    let mut lines = 0;
    for algo in names {
        rows.push(vec![algo.to_string()]);
        let held = algos.iter().filter(|h| h.algo == algo);
        for h in held.clone() {
            let name = h.market.strip_prefix(XYZ).unwrap_or(&h.market);
            rows.push(vec![format!(" {name}"), amount(h.value), amount(h.unrealised), blank(real(algo, &h.market))]);
            lines += 1;
        }
        for r in realised.iter().filter(|r| r.algo == algo && !held.clone().any(|h| h.market == r.market)) {
            let name = r.market.strip_prefix(XYZ).unwrap_or(&r.market);
            rows.push(vec![format!(" {name}"), String::new(), String::new(), short(r.pnl)]);
            lines += 1;
        }
    }
    if lines > 1 {
        let value: Option<Decimal> = algos.iter().map(|h| h.value).sum();
        let unrealised: Option<Decimal> = algos.iter().map(|h| h.unrealised).sum();
        let real: Decimal = realised.iter().map(|r| r.pnl).sum();
        rows.push(vec![" total".into(), amount(value), amount(unrealised), short(real)]);
    }
    let mut m = m.heading("Algos ($)").table_fit(rows, &[Align::Left, Align::Right, Align::Right, Align::Right], 1, fit);
    for (name, r) in risk {
        m = m.line(vec![words(risk_line(name, r))]);
    }

    let mut rows: Vec<Vec<String>> = vec![vec![String::new(), "Book".into(), "Algos".into(), "Net".into()]];
    let mut totals = (Decimal::ZERO, Decimal::ZERO);
    // A side holding nothing of an underlying is blank, not `+0`.
    let side = |d: Option<Decimal>| d.map_or(String::new(), short);
    for (u, b, a) in net(book, underlying_marks, algos) {
        totals.0 += b.unwrap_or_default();
        totals.1 += a.unwrap_or_default();
        rows.push(vec![u, side(b), side(a), short(b.unwrap_or_default() + a.unwrap_or_default())]);
    }
    rows.push(vec!["total".into(), short(totals.0), short(totals.1), short(totals.0 + totals.1)]);
    m.heading("Net Δ ($)").table_fit(rows, &[Align::Left, Align::Right, Align::Right, Align::Right], 1, fit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::AccountRef;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn book(market: &str, size: &str, mark: &str) -> Position {
        Position {
            account: AccountRef::new("hyperliquid", "main"),
            market: market.into(),
            size: d(size),
            mark: Some(d(mark)),
            liquidation: None,
            delta: None,
        }
    }

    fn measured(var: f64, gross: Option<f64>, stale_min: Option<u64>) -> BookRisk {
        risk::read(
            Some(&serde_json::json!({"measurement": {
                "var_99_usd": var, "gross_usd": gross,
                "measured_at": 10_000_000_000i64 - stale_min.map_or(0, |m| m as i64 * 60_000_000),
            }})),
            10_000_000,
        )
    }

    #[test]
    fn an_algos_own_risk_is_one_line_and_what_cannot_be_had_is_said() {
        assert_eq!(risk_line("a1", &measured(179.4, Some(4044.4), None)), "a1: VaR 99% $179, gross $4,044");
        assert_eq!(risk_line("a1", &measured(179.4, None, Some(20))), "a1: VaR 99% $179 (20m old)");
        assert_eq!(risk_line("a1", &BookRisk::Unavailable), "a1: risk unavailable");
        let unmeasured = BookRisk::Unmeasured { what: "BTC".into(), why: "no price".into() };
        assert_eq!(risk_line("a1", &unmeasured), "a1: risk not measured: no price");
    }

    fn algo(name: &str, market: &str, value: &str, upnl: &str) -> Holding {
        Holding { algo: name.into(), market: market.into(), value: Some(d(value)), unrealised: Some(d(upnl)) }
    }

    #[test]
    fn each_markets_closed_pnl_less_fees_is_summed() {
        let fill = |ticker: &str, dex: Option<&str>, pnl: &str, fee: &str| {
            serde_json::json!({"ticker": ticker, "dex": dex, "closed_pnl": pnl, "fee": fee}).as_object().unwrap().clone()
        };
        let fills = vec![
            fill("BTC", None, "0", "0.3"),
            fill("SKHX", Some("xyz"), "14.77", "0.15"),
            fill("BTC", None, "-5", "0.3"),
        ];
        assert_eq!(
            realised("a1", &fills),
            vec![
                Realised { algo: "a1".into(), market: "BTC".into(), pnl: d("-5.6") },
                Realised { algo: "a1".into(), market: "xyz:SKHX".into(), pnl: d("14.62") },
            ]
        );
    }

    #[test]
    fn a_market_nets_under_its_underlying_across_dexes_venues_and_options() {
        assert_eq!(underlying("xyz:GOLD"), "GOLD");
        assert_eq!(underlying("ETH-PERP"), "ETH");
        assert_eq!(underlying("ETH-20270129-1600-P"), "ETH");
        assert_eq!(underlying("BTC"), "BTC");
    }

    #[test]
    fn the_book_and_the_algos_net_per_underlying() {
        let book = vec![book("BTC", "0.1", "60000"), book("xyz:GOLD", "2", "100")];
        let algos = vec![algo("a1", "BTC", "-2000", "-5"), algo("a1", "HYPE", "1000", "4")];
        assert_eq!(
            net(&book, &HashMap::new(), &algos),
            vec![
                ("BTC".into(), Some(d("6000")), Some(d("-2000"))),
                ("GOLD".into(), Some(d("200")), None),
                ("HYPE".into(), None, Some(d("1000"))),
            ]
        );
    }

    #[test]
    fn the_summary_lists_each_algos_positions_then_the_net_within_its_width() {
        let book = vec![book("BTC", "0.1", "60000")];
        let algos = Some(AlgoBook {
            holdings: vec![algo("a1", "BTC", "-2004.75", "-5.2"), algo("a1", "xyz:SKHX", "1012.49", "8.12")],
            risk: vec![("a1".into(), measured(179.4, Some(4044.4), None))],
            realised: vec![
                Realised { algo: "a1".into(), market: "BTC".into(), pnl: d("12.4") },
                Realised { algo: "a1".into(), market: "xyz:ANT".into(), pnl: d("9.6") },
            ],
        });
        let text = with_algos(Message::new(), &algos, &book, &HashMap::new(), 32).plain();
        for want in ["Algos ($)", "a1", " BTC", "-2,005", "+8", " total", "-992", "+3", "Net Δ ($)", "+3,995", "+5,008"] {
            assert!(text.contains(want), "{want:?} missing from:\n{text}");
        }
        assert!(!text.contains("xyz:"), "{text}");
        assert!(text.contains("a1: VaR 99% $179, gross $4,044"), "{text}");
        // Realised: BTC +12, the closed-out ANT +10 on a row of its own, +22 in all.
        let row = |name: &str| text.lines().find(|l| l.trim_start().starts_with(name)).unwrap_or_default().to_string();
        assert!(row("BTC").ends_with("+12"), "{text}");
        assert!(row("ANT").ends_with("+10") && !row("ANT").contains("n/a"), "{text}");
        assert!(row("total").contains("+22"), "{text}");
        assert!(text.lines().all(|l| l.chars().count() <= 32), "{text}");
        assert!(!text.contains("+0"), "a side holding nothing is blank:\n{text}");
        let lines: Vec<&str> = text.lines().filter(|l| l.contains("BTC") || l.contains("total")).collect();
        assert!(lines.iter().all(|l| l.chars().count() <= 32), "{lines:?}");
    }

    #[test]
    fn no_algo_positions_add_nothing_and_an_unreadable_registry_is_said() {
        let none = with_algos(Message::new().line(vec![words("x")]), &Some(AlgoBook::default()), &[], &HashMap::new(), 32).plain();
        assert_eq!(none.trim(), "x");
        let unread = with_algos(Message::new(), &None, &[], &HashMap::new(), 32).plain();
        assert!(unread.contains("Algos: could not be read."));
    }
}
