//! **The algos' positions and the net position, in the PnL summary**
//! (`summary-algos-net`).
//!
//! The book's checks, digest and summary leave paper accounts out: they are
//! not the owner's. The summary now states them beneath the book, apart:
//! each registered algo's open positions from its paper account, with each
//! one's value (`Δ`) and unrealised PnL, then the net value per underlying
//! across the book and the algos together.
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

/// Hyperliquid's builder dex, left off a name as the summary's trades do.
const XYZ: &str = "xyz:";

/// The algos' positions: `None` where they could not be read.
pub type Algos = Option<Vec<Holding>>;

/// Every registered algo's open positions, in the registry's order.
pub async fn fetch(client: &Client) -> Algos {
    let listed = match client.algos().await {
        Ok(listed) => listed,
        // A galata-markets that predates the registry has no algos.
        Err(client::ClientError::Refused { status: 404, .. }) => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut out = Vec::new();
    for algo in listed {
        let account = algo.account();
        let now = match client.now(&account).await {
            Ok(now) => now,
            // An account holding nothing yet.
            Err(client::ClientError::Refused { status: 404, .. }) => continue,
            Err(_) => return None,
        };
        let Some(set) = now.kinds.get("positions") else { continue };
        for row in &set.rows {
            if let Some(h) = holding(&algo.name, row) {
                out.push(h);
            }
        }
    }
    Some(out)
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
    let Some(algos) = algos else {
        return m.line(vec![words("Algos: could not be read.")]);
    };
    if algos.is_empty() {
        return m;
    }
    let fit = Fit { width, shrink: 0 };
    let amount = |d: Option<Decimal>| d.map_or("n/a".into(), short);

    let mut rows: Vec<Vec<String>> = vec![vec![String::new(), "Δ".into(), "uPnL".into()]];
    let mut shown: Vec<&str> = Vec::new();
    for h in algos {
        if !shown.contains(&h.algo.as_str()) {
            shown.push(&h.algo);
            rows.push(vec![h.algo.clone()]);
        }
        let name = h.market.strip_prefix(XYZ).unwrap_or(&h.market);
        rows.push(vec![format!(" {name}"), amount(h.value), amount(h.unrealised)]);
    }
    if algos.len() > 1 {
        let value: Option<Decimal> = algos.iter().map(|h| h.value).sum();
        let unrealised: Option<Decimal> = algos.iter().map(|h| h.unrealised).sum();
        rows.push(vec![" total".into(), amount(value), amount(unrealised)]);
    }
    let m = m.heading("Algos ($)").table_fit(rows, &[Align::Left, Align::Right, Align::Right], 1, fit);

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

    fn algo(name: &str, market: &str, value: &str, upnl: &str) -> Holding {
        Holding { algo: name.into(), market: market.into(), value: Some(d(value)), unrealised: Some(d(upnl)) }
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
        let algos = Some(vec![algo("a1", "BTC", "-2004.75", "-5.2"), algo("a1", "xyz:SKHX", "1012.49", "8.12")]);
        let text = with_algos(Message::new(), &algos, &book, &HashMap::new(), 32).plain();
        for want in ["Algos ($)", "a1", " BTC", "-2,005", "+8", " total", "-992", "+3", "Net Δ ($)", "+3,995", "+5,008"] {
            assert!(text.contains(want), "{want:?} missing from:\n{text}");
        }
        assert!(!text.contains("xyz:"), "{text}");
        assert!(!text.contains("+0"), "a side holding nothing is blank:\n{text}");
        let lines: Vec<&str> = text.lines().filter(|l| l.contains("BTC") || l.contains("total")).collect();
        assert!(lines.iter().all(|l| l.chars().count() <= 32), "{lines:?}");
    }

    #[test]
    fn no_algo_positions_add_nothing_and_an_unreadable_registry_is_said() {
        let none = with_algos(Message::new().line(vec![words("x")]), &Some(vec![]), &[], &HashMap::new(), 32).plain();
        assert_eq!(none.trim(), "x");
        let unread = with_algos(Message::new(), &None, &[], &HashMap::new(), 32).plain();
        assert!(unread.contains("Algos: could not be read."));
    }
}
