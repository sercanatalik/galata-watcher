//! **The algos' positions and the net position, in the PnL summary**
//! (`summary-algos-net`).
//!
//! The book's checks, digest and summary leave paper accounts out: they are
//! not the owner's. The summary now states them beneath the book, apart:
//! each registered algo's open positions from its paper account, with each
//! one's value (`Δ`) and what the algo has made in it since its last reset
//! (`All`: its fills' closed PnL less their fees, its unrealised PnL and its
//! funding, a market closed out included), the algo's total being its
//! account's own PnL (`summary-algo-windows-usd-trades`), then the net value
//! per underlying across the book and the algos together. Each algo's 24h,
//! 30D and All windows join the book's accounts in the summary's grid.
//!
//! An underlying is a market's name less its dex (`xyz:GOLD` is `GOLD`) and
//! less a perpetual's suffix (`ETH-PERP` is `ETH`), and an option's
//! underlying (`ETH-20270129-1600-P` is `ETH`), so that one asset held on
//! two venues nets. An algo registry or account that cannot be read is said,
//! never a failed summary.

use std::collections::{BTreeMap, HashMap};

use rust_decimal::Decimal;

use crate::client::{self, AccountRef, Client};
use crate::daypnl::{self, DAY_MS, short};
use crate::message::{Align, Fit, Message, text as words};
use crate::names;
use crate::pnl::Windows;
use crate::risk::{self, BookRisk};
use crate::source::{self, Position};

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
    /// Funding received while the position has been held, signed so that a
    /// receipt is positive: the row's `funding_all_time` is what was paid.
    pub funding: Option<Decimal>,
}

/// What one algo realised in one market since its last reset: its fills'
/// closed PnL less their fees.
#[derive(Debug, Clone, PartialEq)]
pub struct Realised {
    pub algo: String,
    pub market: String,
    pub pnl: Decimal,
}

/// How far back an algo's `pnl_history` is read for its windows: 30 days and
/// an hour, so that the 30D window's start has a point at or before it, within
/// the history route's 31-day limit.
const WINDOWS_MS: u64 = 30 * DAY_MS + 60 * 60 * 1000;
/// How far back fills are read when the reset is older than [`WINDOWS_MS`].
const HISTORY_MS: u64 = 730 * DAY_MS;

/// Hyperliquid's builder dex, left off a name as the summary's trades do.
const XYZ: &str = "xyz:";

/// The algos' positions and each holding algo's own risk.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AlgoBook {
    pub holdings: Vec<Holding>,
    /// Each algo holding a position, with its paper account's measurement
    /// (`/v1/risk/paper/{alias}`): measured apart from the book, never in it.
    pub risk: Vec<(String, BookRisk)>,
    /// Each algo's realised PnL by market since its last reset.
    pub realised: Vec<Realised>,
    /// Each algo's windows from its paper account's `pnl_history`, in the
    /// registry's order: `n/a` throughout where it cannot be read.
    pub windows: Vec<(String, Windows)>,
}

impl AlgoBook {
    /// Whether the algo holds a position.
    pub fn holds(&self, algo: &str) -> bool {
        self.holdings.iter().any(|h| h.algo == algo)
    }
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
        // A real account is shared by algos and the owner: its value, fills
        // and positions are no one algo's, and it is in the book already.
        if !algo.on_paper() {
            continue;
        }
        let account = algo.account();
        let now = match client.now(&account).await {
            Ok(now) => Some(now),
            // An account holding nothing yet.
            Err(client::ClientError::Refused { status: 404, .. }) => None,
            Err(_) => return None,
        };
        // Its value as its positions are marked now, for its PnL now.
        let live_value = now
            .as_ref()
            .and_then(|n| n.kinds.get("margin"))
            .and_then(|set| set.rows.first())
            .and_then(|row| client::dec(row, "account_value"));
        let (windows, reset_ms) = since_reset(client, &account, live_value, now_ms).await;
        out.windows.push((algo.name.clone(), windows));
        let Some(now) = now else { continue };
        let before = out.holdings.len();
        if let Some(set) = now.kinds.get("positions") {
            out.holdings.extend(set.rows.iter().filter_map(|row| holding(&algo.name, row)));
        }
        let fills = match source::rows(client, &account, "fills", reset_ms, now_ms + 1).await {
            Ok(rows) => rows,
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

/// An algo's windows from its paper account's `pnl_history` and its value now
/// ([`Windows::since_reset`]), and when it was
/// last reset: where the history route's answer begins, when that is later
/// than asked, else [`HISTORY_MS`] back. A history that cannot be read is
/// `n/a` throughout, never a failed summary.
async fn since_reset(client: &Client, account: &AccountRef, live_value: Option<Decimal>, now_ms: u64) -> (Windows, u64) {
    let from_ms = now_ms.saturating_sub(WINDOWS_MS);
    let unknown = Windows { day: None, month: None, all_time: None, value_change: false };
    let fallback = now_ms.saturating_sub(HISTORY_MS);
    match client.history(account, "pnl_history", (from_ms * 1_000) as i64, (now_ms * 1_000) as i64 + 1).await {
        Ok(h) => {
            let began = h.from.map(|f| (f.max(0) / 1_000) as u64).filter(|f| *f > from_ms);
            (Windows::since_reset(&source::pnl_points_of(&h.rows), live_value, now_ms), began.unwrap_or(fallback))
        }
        Err(_) => (unknown, fallback),
    }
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
        funding: client::dec(row, "funding_all_time").map(|paid| -paid),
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
    let Some(AlgoBook { holdings: algos, risk, realised, windows }) = algos else {
        return m.line(vec![words("Algos: could not be read.")]);
    };
    // No algo holding a position: neither table.
    if algos.is_empty() {
        return m;
    }
    let fit = Fit { width, shrink: 0 };
    let amount = |d: Option<Decimal>| d.map_or("n/a".into(), short);

    // Each algo in the order it first appears; its held markets, then those
    // it closed out since its reset.
    let mut names: Vec<&str> = Vec::new();
    for a in algos.iter().map(|h| h.algo.as_str()).chain(realised.iter().map(|r| r.algo.as_str())) {
        if !names.contains(&a) {
            names.push(a);
        }
    }
    let real = |algo: &str, market: &str| realised.iter().find(|r| r.algo == algo && r.market == market).map_or(Decimal::ZERO, |r| r.pnl);
    let mut rows: Vec<Vec<String>> = vec![vec![String::new(), "Δ".into(), "All".into()]];
    for algo in names {
        rows.push(vec![algo.to_string()]);
        // Each row's All, `None` where a part of it is unknown.
        let mut all: Vec<Option<Decimal>> = Vec::new();
        let held = algos.iter().filter(|h| h.algo == algo);
        for h in held.clone() {
            let name = h.market.strip_prefix(XYZ).unwrap_or(&h.market);
            let mine = h.unrealised.map(|u| real(algo, &h.market) + u + h.funding.unwrap_or_default());
            rows.push(vec![format!(" {name}"), amount(h.value), amount(mine)]);
            all.push(mine);
        }
        for r in realised.iter().filter(|r| r.algo == algo && !held.clone().any(|h| h.market == r.market)) {
            let name = r.market.strip_prefix(XYZ).unwrap_or(&r.market);
            rows.push(vec![format!(" {name}"), String::new(), short(r.pnl)]);
            all.push(Some(r.pnl));
        }
        if all.len() > 1 {
            // The total is the account's own PnL; what the rows do not hold
            // of it is said.
            let account = windows.iter().find(|(a, _)| a == algo).and_then(|(_, w)| w.all_time);
            let listed: Option<Decimal> = all.iter().copied().sum();
            if let (Some(account), Some(listed)) = (account, listed) {
                let other = account - listed;
                if !other.round_dp_with_strategy(0, rust_decimal::RoundingStrategy::MidpointAwayFromZero).is_zero() {
                    rows.push(vec![" closed / other".into(), String::new(), short(other)]);
                }
            }
            let value: Option<Decimal> = algos.iter().filter(|h| h.algo == algo).map(|h| h.value).sum();
            rows.push(vec![" total".into(), amount(value), amount(account)]);
        }
    }
    let mut m = m.heading("Algos ($)").table_fit(rows, &[Align::Left, Align::Right, Align::Right], 1, fit);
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
            account: AccountRef::new("hyperliquid", "acct"),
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
        Holding { algo: name.into(), market: market.into(), value: Some(d(value)), unrealised: Some(d(upnl)), funding: None }
    }

    fn account(name: &str, all: &str) -> (String, Windows) {
        (name.into(), Windows { day: Some(d(all)), month: Some(d(all)), all_time: Some(d(all)), value_change: false })
    }

    fn real(name: &str, market: &str, pnl: &str) -> Realised {
        Realised { algo: name.into(), market: market.into(), pnl: d(pnl) }
    }

    /// The row whose name is `name`, trimmed.
    fn row(text: &str, name: &str) -> String {
        text.lines().find(|l| l.trim_start().starts_with(name)).unwrap_or_default().to_string()
    }

    #[test]
    fn a_held_markets_all_is_its_realised_pnl_its_unrealised_and_its_funding() {
        // Realised $40 less $3 of fees, $5 unrealised, $1 of funding received.
        let mut hype = algo("a1", "HYPE", "1000", "5");
        hype.funding = Some(d("1"));
        let algos = Some(AlgoBook {
            holdings: vec![hype],
            realised: vec![real("a1", "HYPE", "37")],
            windows: vec![account("a1", "43")],
            ..AlgoBook::default()
        });
        let text = with_algos(Message::new(), &algos, &[], &HashMap::new(), 32).plain();
        assert!(text.contains("Δ All"), "{text}");
        assert!(row(&text, "HYPE").ends_with("+1,000 +43"), "{text}");
        assert!(!text.contains("uPnL") && !text.contains("Real"), "{text}");
    }

    #[test]
    fn a_market_closed_out_since_the_reset_has_a_blank_delta_and_its_all() {
        let algos = Some(AlgoBook {
            holdings: vec![algo("a1", "HYPE", "1000", "5")],
            realised: vec![real("a1", "BTC", "19")],
            windows: vec![account("a1", "24")],
            ..AlgoBook::default()
        });
        let text = with_algos(Message::new(), &algos, &[], &HashMap::new(), 32).plain();
        assert_eq!(row(&text, "BTC").trim(), "BTC +19", "{text}");
        assert!(row(&text, "total").ends_with("+1,000 +24"), "{text}");
    }

    #[test]
    fn the_total_is_the_accounts_pnl_and_what_the_rows_miss_is_closed_or_other() {
        let book = |all: &str| {
            Some(AlgoBook {
                holdings: vec![algo("a1", "HYPE", "1000", "200"), algo("a1", "ETH", "500", "60")],
                windows: vec![account("a1", all)],
                ..AlgoBook::default()
            })
        };
        // The rows sum to +260; the account states 260.4: nothing missing.
        let text = with_algos(Message::new(), &book("260.4"), &[], &HashMap::new(), 32).plain();
        assert!(!text.contains("closed / other"), "{text}");
        assert!(row(&text, "total").ends_with("+260"), "{text}");
        // The account states 266: funding on a market since closed.
        let text = with_algos(Message::new(), &book("266"), &[], &HashMap::new(), 32).plain();
        assert!(row(&text, "closed / other").ends_with("+6"), "{text}");
        assert!(row(&text, "total").ends_with("+266"), "{text}");
        assert!(text.lines().all(|l| l.chars().count() <= 32), "{text}");
    }

    #[test]
    fn a_flat_algo_sends_neither_table() {
        let algos = Some(AlgoBook { realised: vec![real("a1", "BTC", "19")], windows: vec![account("a1", "19")], ..AlgoBook::default() });
        let text = with_algos(Message::new().line(vec![words("x")]), &algos, &[], &HashMap::new(), 32).plain();
        assert_eq!(text.trim(), "x");
    }

    /// A made-up paper account, as galata-markets serves it: its fills since
    /// the reset, its positions (funding as paid, as the venue signs it) and
    /// its stated PnL. The market rows and `closed / other` add up to it.
    #[test]
    fn an_algos_rows_reconcile_to_its_paper_accounts_pnl() {
        let fill = |ticker: &str, pnl: &str, fee: &str| serde_json::json!({"ticker": ticker, "closed_pnl": pnl, "fee": fee}).as_object().unwrap().clone();
        let fills = vec![fill("HYPE", "0", "0.5"), fill("HYPE", "30", "0.5"), fill("BTC", "0", "0.4"), fill("BTC", "-12", "0.4")];
        let position = |ticker: &str, size: &str, mark: &str, upnl: &str, paid: &str| {
            serde_json::json!({"ticker": ticker, "size": size, "mark": mark, "unrealised_pnl": upnl, "funding_all_time": paid})
                .as_object()
                .unwrap()
                .clone()
        };
        let held: Vec<Holding> = [position("HYPE", "10", "70", "4", "-0.25")].iter().filter_map(|r| holding("a1", r)).collect();
        assert_eq!(held[0].funding, Some(d("0.25")), "funding paid is negative: received");
        // Cash: 100,000 + 29 (HYPE realised less fees) - 12.8 (BTC) + 0.25
        // funding; value: + 4 unrealised. PnL 20.45.
        let algos = Some(AlgoBook { holdings: held, realised: realised("a1", &fills), windows: vec![account("a1", "20.45")], ..AlgoBook::default() });
        let text = with_algos(Message::new(), &algos, &[], &HashMap::new(), 32).plain();
        assert!(row(&text, "HYPE").ends_with("+33"), "29 + 4 + 0.25: {text}");
        assert!(row(&text, "BTC").ends_with("-13"), "{text}");
        assert!(!text.contains("closed / other"), "{text}");
        assert!(row(&text, "total").ends_with("+20"), "{text}");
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
            realised: vec![real("a1", "BTC", "12.4"), real("a1", "xyz:ANT", "9.6")],
            windows: vec![account("a1", "24.92")],
        });
        let text = with_algos(Message::new(), &algos, &book, &HashMap::new(), 32).plain();
        for want in ["Algos ($)", "a1", " BTC", "-2,005", "+8", " total", "-992", "Net Δ ($)", "+3,995", "+5,008"] {
            assert!(text.contains(want), "{want:?} missing from:\n{text}");
        }
        assert!(!text.contains("xyz:"), "{text}");
        assert!(text.contains("a1: VaR 99% $179, gross $4,044"), "{text}");
        // All: BTC 12.4 - 5.2, SKHX 8.12, the closed-out ANT +10 on a row of
        // its own, the account's +25 in all.
        let row = |name: &str| row(&text, name);
        assert!(row("BTC").ends_with("-2,005 +7"), "{text}");
        assert!(row("SKHX").ends_with("+8"), "{text}");
        assert!(row("ANT").ends_with("+10") && !row("ANT").contains("n/a"), "{text}");
        assert!(row("total").ends_with("-992 +25"), "{text}");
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
