//! **The algo book update** (`add-algo-book-update`): every hour, in the
//! algos topic, how the algos stand. PnL by strategy on every account a
//! registered algo trades on, real accounts under `Live` and the algos'
//! paper accounts under `Paper`, then each strategy's open positions and the
//! last trades.
//!
//! **Live algos only.** The update covers the real accounts the algos trade
//! on; an algo's paper account is left out, and so is any algo the
//! configuration names in `algo_book_hide`. Telegram shows the live book.
//!
//! **One source** (design D2): galata-markets' strategy drill-down, read at
//! its three levels.
//!
//! ```text
//!   /v1/strategies/{venue}/{alias}?period=3h|6h|24h|30d|all   each strategy's total
//!   /v1/strategies/{venue}/{alias}/{strategy}             its instruments
//!   /v1/strategies/{venue}/{alias}/{strategy}/fills       its fills
//! ```
//!
//! A period's total is realised PnL with fees and funding; only `all` holds
//! the open positions' unrealised PnL as well, and the update says so. A
//! paper account's drill-down covers its newest epoch, so its All counts
//! from the last reset.
//!
//! **A strategy's PnL start** (`add-strategy-pnl-start`): galata-markets
//! counts a strategy with a start from it, every period clamped to it, and
//! states it as `pnl_from`. The update says so beneath the grid, one line per
//! such strategy: `a1: All from 16 Dec 04:33.`, in the digest's zone. The
//! 3h and 6h periods are newer than the rest: a galata-markets that refuses
//! them (400) reads `n/a` there, never an unreadable account.
//!
//! **Only the algos' own strategies are listed** (design D3): on each
//! covered account, the strategies named for a registered algo that trades
//! there. A real account is shared with the hand, whose orders and opening
//! holdings the drill-down states as strategies too; they are no algo's and
//! are left out. A strategy holding nothing with nothing over 24 hours has
//! no row, and still counts in its side's total.
//!
//! The lane asks every five minutes. An update is due when the local time
//! (in the digest's zone) is within [`crate::pnl::GRACE_MS`] of an hour's
//! start and `algo-book.json` does not already record that hour. An hour
//! missed is never sent late; an hour with nothing to state is recorded and
//! sends nothing (design D7).

use std::collections::BTreeSet;
use std::io;

use rust_decimal::Decimal;
use serde_json::Value;

use crate::alert::{Alert, Kind, Topic, amount};
use crate::check::{self, CheckError};
use crate::client::{AccountRef, AlgoListed, Client, ClientError};
use crate::daypnl::{self, DAY_MS};
use crate::files::{self, Paths};
use crate::message::{Align, Fit, Message, bold, text as words};
use crate::names;
use crate::pnl::{self, Sent, Slot, WIDTH};
use crate::source::Fill;

/// An update is due at the start of every hour: every this many minutes of
/// the local hour.
pub const EVERY_MIN: i8 = 60;
/// How many trades the update lists.
pub const LAST_TRADES: usize = 3;
/// How far back a trade may be.
const TRADES_MS: u64 = 30 * DAY_MS;
/// The periods asked of the drill-down, in the grid's order.
const PERIODS: [&str; 5] = ["3h", "6h", "24h", "30d", "all"];
/// The grid's columns, as [`PERIODS`] are headed.
const HEADS: [&str; 5] = ["3h", "6h", "24h", "30D", "All"];
/// Where 24 hours is in [`PERIODS`].
pub const DAY: usize = 2;
/// Where `all` is in [`PERIODS`].
pub const ALL: usize = 4;
/// The periods a galata-markets from before them refuses.
const SHORT: usize = 2;
/// How galata-markets names the one fill that states an opening holding:
/// never a trade.
const OPENING_ORDER: &str = "opening:";

/// Which side of the update an account is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    /// A real account.
    Live,
    /// An algo's paper account.
    Paper,
}

impl Part {
    pub fn name(self) -> &'static str {
        match self {
            Part::Live => "Live",
            Part::Paper => "Paper",
        }
    }

    fn of(account: &AccountRef) -> Part {
        if account.venue == "paper" { Part::Paper } else { Part::Live }
    }
}

/// One position a strategy holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Holding {
    /// The instrument, as the drill-down names it: `BTC`.
    pub market: String,
    /// Its dollar exposure, signed: the sum of its factors' nets.
    pub value: Option<Decimal>,
    pub unrealised: Option<Decimal>,
}

/// One strategy on a covered account.
#[derive(Debug, Clone, PartialEq)]
pub struct Strategy {
    pub part: Part,
    pub account: AccountRef,
    /// As the drill-down names it, which is its algo's name.
    pub name: String,
    /// Its total over each of [`PERIODS`]: 3, 6 and 24 hours, 30 days and
    /// all of its history (from its start, where it has one).
    pub windows: [Option<Decimal>; 5],
    /// Its PnL start, in microseconds, where galata-markets states one.
    pub from_us: Option<i64>,
    /// Whether the drill-down states an exposure for it.
    pub holds: bool,
    pub holdings: Vec<Holding>,
}

impl Strategy {
    /// Holding nothing, with nothing over 24 hours: it has no row.
    pub fn is_idle(&self) -> bool {
        !self.holds && self.holdings.is_empty() && self.windows[DAY].is_some_and(|d| d.round_dp(2).is_zero())
    }
}

/// One order a strategy filled.
#[derive(Debug, Clone, PartialEq)]
pub struct Trade {
    pub strategy: String,
    pub trade: pnl::Trade,
}

/// What an update states.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Book {
    /// Every algo's strategy read, idle ones included, live accounts first.
    pub strategies: Vec<Strategy>,
    /// The covered accounts whose drill-down could not be read.
    pub unreadable: Vec<AccountRef>,
    /// The newest trades, newest first.
    pub trades: Vec<Trade>,
    /// The digest's zone, an IANA name, for a start's time: UTC where it is
    /// empty or unknown.
    pub zone: String,
}

impl Book {
    /// The strategies that have a row.
    fn stated(&self) -> impl Iterator<Item = &Strategy> {
        self.strategies.iter().filter(|s| !s.is_idle())
    }

    /// Whether there is anything to send: a row, or an account to name as
    /// unreadable.
    pub fn says_something(&self) -> bool {
        self.stated().next().is_some() || !self.unreadable.is_empty()
    }

    /// A side's total in one window: every algo's strategy on it, an idle
    /// one included; unknown where a part is, or an account could not be
    /// read.
    fn total(&self, part: Part, window: usize) -> Option<Decimal> {
        if self.unreadable.iter().any(|a| Part::of(a) == part) {
            return None;
        }
        self.strategies.iter().filter(|s| s.part == part).map(|s| s.windows[window]).sum()
    }

    /// The sides with an algo's strategy, or an account that could not be
    /// read, `Live` first.
    fn parts(&self) -> Vec<Part> {
        let parts: BTreeSet<Part> = self.strategies.iter().map(|s| s.part).chain(self.unreadable.iter().map(Part::of)).collect();
        parts.into_iter().collect()
    }
}

/// The real accounts the algos trade on (design D3): each registered
/// algo's, enabled or not, once each. An algo's paper account is not one.
pub fn covered(listed: &[AlgoListed]) -> Vec<AccountRef> {
    let mut accounts: Vec<AccountRef> = listed.iter().map(AlgoListed::account).filter(|a| Part::of(a) == Part::Live).collect();
    accounts.sort_by(|a, b| (Part::of(a), a).cmp(&(Part::of(b), b)));
    accounts.dedup();
    accounts
}

/// A figure the drill-down states as a string, or does not state.
fn dec(v: &Value) -> Option<Decimal> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    }
}

/// Whether a drill-down row states an exposure: a factor with units or a
/// net, or a holding it could not value.
fn exposed(row: &Value) -> bool {
    let factor = |f: &Value| dec(&f["units"]).is_some_and(|u| !u.is_zero()) || dec(&f["net"]).is_some_and(|n| !n.is_zero());
    row["exposure"].as_object().is_some_and(|e| e.values().any(factor)) || row["unvalued"].as_array().is_some_and(|u| !u.is_empty())
}

/// The strategies of one account, from its drill-down for each of
/// [`PERIODS`]: in the order `all` names them, then 24 hours, then any only
/// another period names.
pub fn strategies(account: &AccountRef, answers: &[Value; 5]) -> Vec<Strategy> {
    let rows = |answer: &Value| -> Vec<Value> { answer["strategies"].as_array().cloned().unwrap_or_default() };
    let mut names: Vec<String> = Vec::new();
    for answer in [ALL, DAY, 0, 1, 3].map(|i| &answers[i]) {
        for row in rows(answer) {
            if let Some(name) = row["strategy"].as_str().filter(|n| !names.iter().any(|m| m == n)) {
                names.push(name.to_string());
            }
        }
    }
    names
        .into_iter()
        .map(|name| {
            let of = |answer: &Value| rows(answer).into_iter().find(|r| r["strategy"].as_str() == Some(name.as_str()));
            let windows = [0, 1, 2, 3, 4].map(|i| of(&answers[i]).and_then(|r| dec(&r["total"])));
            // Exposure is as of now whatever the period: any answer states it.
            let holds = answers.iter().any(|a| of(a).is_some_and(|r| exposed(&r)));
            // The start is the strategy's whatever the period.
            let from_us = answers.iter().find_map(|a| of(a).and_then(|r| r["pnl_from"].as_i64()));
            Strategy { part: Part::of(account), account: account.clone(), name, windows, from_us, holds, holdings: Vec::new() }
        })
        .collect()
}

/// A strategy's open positions, from its instruments: each with a size.
pub fn holdings(answer: &Value) -> Vec<Holding> {
    answer["instruments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| dec(&i["size"]).is_some_and(|s| !s.is_zero()))
        .filter_map(|i| {
            let nets: Option<Vec<Decimal>> = i["exposure"].as_object().filter(|e| !e.is_empty()).map(|e| e.values().filter_map(|f| dec(&f["net"])).collect());
            Some(Holding {
                market: i["ticker"].as_str()?.to_string(),
                value: nets.filter(|n| !n.is_empty()).map(|n| n.into_iter().sum()),
                unrealised: dec(&i["unrealised"]),
            })
        })
        .collect()
}

/// A strategy's trades, from its fills: an opening holding's fill is none.
pub fn trades(strategy: &Strategy, answer: &Value, n: usize) -> Vec<Trade> {
    let fills: Vec<Fill> = answer["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter_map(|row| Fill::of(&strategy.account, row))
        .filter(|f| !f.order_id.starts_with(OPENING_ORDER))
        .collect();
    pnl::last_trades(&fills, n).into_iter().map(|trade| Trade { strategy: strategy.name.clone(), trade }).collect()
}

/// The `n` newest of every strategy's trades, newest first.
pub fn newest(mut all: Vec<Trade>, n: usize) -> Vec<Trade> {
    all.sort_by_key(|t| std::cmp::Reverse(t.trade.time_ms));
    all.truncate(n);
    all
}

/// One path segment, escaped: a strategy's name is the owner's to choose.
fn segment(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// One account's strategies with their positions and trades: those named
/// for one of `algos`, the algos trading on it.
async fn account(client: &Client, account: &AccountRef, algos: &[&str], now_ms: u64) -> Result<(Vec<Strategy>, Vec<Trade>), ClientError> {
    let base = format!("/v1/strategies/{}/{}", segment(&account.venue), segment(&account.alias));
    let mut answers: [Value; 5] = Default::default();
    for (i, (answer, period)) in answers.iter_mut().zip(PERIODS).enumerate() {
        *answer = match client.get_json(&base, &[("period", period.to_string())]).await {
            Ok(answer) => answer,
            // A galata-markets from before the short periods: `n/a` there.
            Err(ClientError::Refused { status: 400, .. }) if i < SHORT => Value::Null,
            Err(e) => return Err(e),
        };
    }
    let mut found = strategies(account, &answers);
    found.retain(|s| algos.contains(&s.name.as_str()));
    let mut traded = Vec::new();
    let (from, to) = ((now_ms.saturating_sub(TRADES_MS) * 1_000).to_string(), ((now_ms + 1) * 1_000).to_string());
    for s in &mut found {
        let path = format!("{base}/{}", segment(&s.name));
        if s.holds {
            s.holdings = holdings(&client.get_json(&path, &[]).await?);
        }
        if s.is_idle() {
            continue;
        }
        let fills: Value = client.get_json(&format!("{path}/fills"), &[("from", from.clone()), ("to", to.clone())]).await?;
        traded.extend(trades(s, &fills, LAST_TRADES));
    }
    Ok((found, traded))
}

/// Every covered account's strategies. An account that cannot be read is
/// kept as unreadable, never a failed update; the registry is the caller's.
pub async fn read(client: &Client, listed: &[AlgoListed], zone: &str, now_ms: u64) -> Book {
    let mut book = Book { zone: zone.to_string(), ..Book::default() };
    let mut traded = Vec::new();
    for a in covered(listed) {
        let algos: Vec<&str> = listed.iter().filter(|l| l.account() == a).map(|l| l.name.as_str()).collect();
        match account(client, &a, &algos, now_ms).await {
            Ok((found, trades)) => {
                book.strategies.extend(found);
                traded.extend(trades);
            }
            Err(_) => book.unreadable.push(a),
        }
    }
    book.trades = newest(traded, LAST_TRADES);
    book
}

/// A grid figure in five characters or fewer, so that five periods fit the
/// phone: whole dollars below $1,000 (`+999`), then `+1.2k`, `+12k`, `+123k`,
/// `+1.2M`, `+12M`. The unit is chosen on the rounded figure.
pub fn cell(d: Decimal) -> String {
    use rust_decimal::RoundingStrategy::MidpointAwayFromZero as Away;
    let a = d.abs();
    let whole = a.round_dp_with_strategy(0, Away);
    let sign = if d.is_sign_negative() && !whole.is_zero() { "-" } else { "+" };
    let thousand = Decimal::from(1_000);
    if whole < thousand {
        return format!("{sign}{whole}");
    }
    let (k, m) = (a / thousand, a / Decimal::from(1_000_000));
    if k.round_dp_with_strategy(1, Away) < Decimal::TEN {
        format!("{sign}{:.1}k", k.round_dp_with_strategy(1, Away))
    } else if k.round_dp_with_strategy(0, Away) < thousand {
        format!("{sign}{}k", k.round_dp_with_strategy(0, Away))
    } else if m.round_dp_with_strategy(1, Away) < Decimal::TEN {
        format!("{sign}{:.1}M", m.round_dp_with_strategy(1, Away))
    } else {
        format!("{sign}{}M", m.round_dp_with_strategy(0, Away))
    }
}

/// A start as the update states it, in `zone` (UTC where it is unknown):
/// `16 Dec 04:33`.
pub fn start(from_us: i64, zone: &str) -> String {
    let tz = jiff::tz::TimeZone::get(zone).unwrap_or(jiff::tz::TimeZone::UTC);
    match jiff::Timestamp::from_microsecond(from_us) {
        Ok(t) => t.to_zoned_datetime(tz).strftime("%d %b %H:%M").to_string(),
        Err(_) => "n/a".into(),
    }
}

/// The update as it is sent, headed `time` (design D4). `display` names an
/// account that could not be read.
pub fn message(time: &str, book: &Book, display: &names::Display, now_ms: u64) -> Message {
    let short = |d: Option<Decimal>| d.map_or("n/a".into(), daypnl::short);
    let grid = |d: Option<Decimal>| d.map_or("n/a".into(), cell);
    let fit = Fit { width: WIDTH, shrink: 0 };
    let mut m = Message::new().icon("🤖").line(vec![bold(format!("Algo book, {time}"))]);

    let mut rows = vec![std::iter::once("PnL ($)".to_string()).chain(HEADS.map(String::from)).collect::<Vec<_>>()];
    for part in book.parts() {
        rows.push(std::iter::once(part.name().to_string()).chain((0..PERIODS.len()).map(|w| grid(book.total(part, w)))).collect());
        for s in book.stated().filter(|s| s.part == part) {
            rows.push(std::iter::once(format!(" {}", s.name)).chain(s.windows.map(grid)).collect());
        }
    }
    let mut align = vec![Align::Left];
    align.extend([Align::Right; 5]);
    m = m.table_fit(rows, &align, 1, fit);

    let holding: Vec<&Strategy> = book.stated().filter(|s| !s.holdings.is_empty()).collect();
    let shown = names::names(
        holding.iter().flat_map(|s| s.holdings.iter().map(|h| h.market.as_str())).chain(book.trades.iter().map(|t| t.trade.market.as_str())),
    );
    let named = |market: &str| {
        let name = shown.get(market).map_or(market, String::as_str);
        name.strip_prefix(pnl::XYZ).unwrap_or(name).to_string()
    };
    if holding.is_empty() {
        m = m.line(vec![words("No open positions.")]);
    } else {
        let mut rows = vec![vec!["Positions ($)".to_string(), "Δ".into(), "uPnL".into()]];
        for s in holding {
            rows.push(vec![s.name.clone()]);
            for h in &s.holdings {
                rows.push(vec![format!(" {}", named(&h.market)), short(h.value), short(h.unrealised)]);
            }
        }
        m = m.table_fit(rows, &[Align::Left, Align::Right, Align::Right], 1, fit);
    }

    // Newest first, each run of one strategy's trades under its name: a
    // name beside the trade would not fit the row.
    if !book.trades.is_empty() {
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut last: Option<&str> = None;
        for t in &book.trades {
            if last != Some(t.strategy.as_str()) {
                rows.push(vec![t.strategy.clone()]);
                last = Some(t.strategy.as_str());
            }
            rows.push(vec![
                format!(" {}", named(&t.trade.market)),
                pnl::age(t.trade.time_ms, now_ms),
                daypnl::short(t.trade.notional()),
                format!("@{}", amount(pnl::figures(t.trade.price, 5))),
            ]);
        }
        let align = [Align::Left, Align::Right, Align::Right, Align::Left];
        m = m.heading("Last trades ($)").table_fit(rows, &align, 1, fit);
    }

    if book.stated().next().is_some() {
        m = m.line(vec![words(FOOTNOTE)]);
    }
    for s in book.stated().filter(|s| s.from_us.is_some()) {
        m = m.line(vec![words(format!("{}: All from {}.", s.name, start(s.from_us.unwrap_or_default(), &book.zone)))]);
    }
    for a in &book.unreadable {
        m = m.line(vec![words(format!("{}: could not be read.", display.of(a)))]);
    }
    m
}

/// What the grid's figures are: every period but All is realised.
pub const FOOTNOTE: &str = "3h-30D realised; All with open.";

#[derive(Debug)]
pub struct Outcome {
    /// None where the hour has nothing to state: it is recorded, not sent.
    pub alert: Option<Alert>,
    pub sent: Sent,
}

/// The hour an update is due for at `now_ms`, if one is: none while the
/// update is switched off, or while no algos topic is configured, so that
/// none reaches General (design D6).
pub fn due(config: &crate::config::Config, sent: &Sent, now_ms: u64) -> Option<Slot> {
    if !config.algo_book || !config.telegram_topics.contains_key(&Topic::Algos) {
        return None;
    }
    pnl::slot_due(&config.digest.zone, EVERY_MIN, sent, now_ms)
}

/// The update, if one is due. Saves nothing; see [`commit`]. A registry
/// that cannot be read fails the run, so that the next ask within the hour's
/// grace tries again; a galata-markets without one counts as no algos.
pub async fn run(galata: &check::Markets, paths: &Paths, now_ms: u64) -> Result<Option<Outcome>, CheckError> {
    let config = check::load_config(paths)?;
    let sent: Sent = files::read_json(&paths.algo_book())?.unwrap_or_default();
    let Some(slot) = due(&config, &sent, now_ms) else {
        return Ok(None);
    };
    let client = &galata.client()?;
    let body = body(client, &slot.time, &config.digest.zone, &config.algo_book_hide, now_ms).await?;
    let alert = body.map(|body| {
        Alert {
            id: format!("algo-book-{}", slot.id),
            kind: Kind::AlgoBook,
            market: String::new(),
            side: None,
            size: None,
            price: None,
            event_ms: now_ms,
            detected_ms: now_ms,
            late: false,
            text: String::new(),
            html: None,
            account: None,
            standing: None,
        }
        .with_message(&body)
    });
    Ok(Some(Outcome { alert, sent: Sent { last_slot: Some(slot.id), last_ms: Some(now_ms) } }))
}

/// The update as it is sent at `now_ms`, headed `time`, a start's time in
/// `zone`, the algos named in `hide` left out: none where there is nothing
/// to state.
pub async fn body(client: &Client, time: &str, zone: &str, hide: &[String], now_ms: u64) -> Result<Option<Message>, CheckError> {
    let mut listed = match client.algos().await {
        Ok(listed) => listed,
        Err(ClientError::Refused { status: 404, .. }) => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    listed.retain(|a| !hide.contains(&a.name));
    let book = read(client, &listed, zone, now_ms).await;
    if !book.says_something() {
        return Ok(None);
    }
    // An account's label, where galata-markets serves one; else its alias.
    let display = client.accounts().await.map(|a| names::Display::from_listing(&a.accounts)).unwrap_or_default();
    Ok(Some(message(time, &book, &display, now_ms)))
}

/// Record the update as sent: the alert first, then `algo-book.json`.
pub fn commit(paths: &Paths, outcome: &Outcome) -> io::Result<()> {
    if let Some(alert) = &outcome.alert {
        files::append_line(&paths.alerts(), alert)?;
    }
    files::write_json(&paths.algo_book(), &outcome.sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alert::Side;
    use crate::config;
    use jiff::Timestamp;
    use serde_json::json;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn ms(rfc3339: &str) -> u64 {
        rfc3339.parse::<Timestamp>().unwrap().as_millisecond() as u64
    }

    fn live() -> AccountRef {
        AccountRef::new("hyperliquid", "shared")
    }

    fn paper(alias: &str) -> AccountRef {
        AccountRef::new("paper", alias)
    }

    fn algo(name: &str, alias: &str, account: Option<&str>) -> AlgoListed {
        serde_json::from_value(json!({"name": name, "alias": alias, "enabled": true, "account": account})).unwrap()
    }

    /// `windows`: 3h, 6h, 24h, 30d, all.
    fn strategy(account: AccountRef, name: &str, windows: [Option<&str>; 5], holdings: &[(&str, Option<&str>, Option<&str>)]) -> Strategy {
        Strategy {
            part: Part::of(&account),
            account,
            name: name.into(),
            windows: windows.map(|w| w.map(d)),
            from_us: None,
            holds: !holdings.is_empty(),
            holdings: holdings.iter().map(|(m, v, u)| Holding { market: m.to_string(), value: v.map(d), unrealised: u.map(d) }).collect(),
        }
    }

    fn trade(strategy: &str, market: &str, side: Side, size: &str, price: &str, time_ms: u64) -> Trade {
        Trade { strategy: strategy.into(), trade: pnl::Trade { market: market.into(), side, size: d(size), price: d(price), time_ms, mark: None } }
    }

    const NOW: u64 = 1_795_000_000_000;
    const HOUR: u64 = 60 * 60 * 1000;

    /// The design's example (D4).
    fn example() -> Book {
        Book {
            strategies: vec![
                strategy(live(), "a1", [Some("20"), Some("45"), Some("120"), Some("573.4"), Some("610")], &[("BTC", Some("12000"), Some("480"))]),
                strategy(paper("p2"), "a2", [Some("0"), Some("100"), Some("100"), Some("100"), Some("104")], &[("ETH", Some("-574"), Some("3"))]),
                strategy(paper("p3"), "a3", [Some("0"), Some("-30"), Some("-30"), Some("-30"), Some("-17")], &[]),
            ],
            unreadable: Vec::new(),
            zone: "UTC".into(),
            trades: vec![
                trade("a2", "ETH", Side::Sell, "0.3955", "1451.2", NOW - 2 * HOUR),
                trade("a1", "BTC", Side::Buy, "0.03266", "61240", NOW - 5 * HOUR),
            ],
        }
    }

    fn text(book: &Book) -> String {
        message("14:00", book, &names::Display::default(), NOW).plain()
    }

    #[test]
    fn only_the_real_accounts_the_algos_trade_on_are_covered_once_each() {
        let listed = [
            algo("a2", "p2", None),
            algo("a1", "p1", Some("hyperliquid/shared")),
            algo("a4", "p4", Some("hyperliquid/shared")),
            algo("a3", "p3", Some("paper/p3")),
        ];
        // Paper accounts are not covered: Telegram shows live algos only.
        assert_eq!(covered(&listed), [live()]);
        assert!(covered(&[]).is_empty());
    }

    #[test]
    fn a_strategy_has_its_total_in_each_window() {
        let row = |name: &str, total: Value, exposure: Value| json!({"strategy": name, "total": total, "exposure": exposure, "unvalued": []});
        let flat = json!({});
        let long = json!({"BTC": {"net": "12000", "units": 0.2}});
        let answers = [
            json!({"strategies": [row("a1", json!("20"), long.clone())]}),
            // A galata-markets from before the 6h period.
            Value::Null,
            json!({"strategies": [row("a1", json!("120"), long.clone()), row("hand", json!("15.5"), flat.clone())]}),
            json!({"strategies": [row("a1", json!("573.4"), long.clone())]}),
            json!({"strategies": [row("a1", json!("610"), long), row("opening", Value::Null, flat)]}),
        ];
        let found = strategies(&live(), &answers);
        assert_eq!(found.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["a1", "opening", "hand"], "as `all` names them, then the rest");
        assert_eq!(found[0].windows, [Some(d("20")), None, Some(d("120")), Some(d("573.4")), Some(d("610"))]);
        assert!(found[0].holds && found[0].part == Part::Live);
        // A total the drill-down does not state, and a window that does not
        // name the strategy.
        assert_eq!(found[1].windows, [None; 5]);
        assert_eq!(found[2].windows, [None, None, Some(d("15.5")), None, None]);
        assert!(!found[2].holds);
        assert!(found.iter().all(|s| s.from_us.is_none()));
        assert_eq!(strategies(&paper("p2"), &Default::default()), []);
    }

    #[test]
    fn a_holding_that_cannot_be_valued_still_counts_as_held() {
        let row = json!({"strategy": "a1", "total": "0", "exposure": {}, "unvalued": [{"ticker": "ZZZ"}]});
        let answers = [0; 5].map(|_| json!({"strategies": [row.clone()]}));
        let found = strategies(&live(), &answers);
        assert!(found[0].holds && !found[0].is_idle());
    }

    #[test]
    fn a_strategys_positions_are_its_instruments_with_a_size() {
        let answer = json!({"instruments": [
            {"ticker": "ETH", "size": "-0.4", "exposure": {"ETH": {"net": "-574.2", "units": -0.4}}, "unrealised": "3.1"},
            {"ticker": "BTC", "size": "0", "exposure": {}, "unrealised": "0"},
            {"ticker": "ZZZ", "size": "5", "exposure": {}, "unrealised": null},
            {"ticker": "ETH-20270129-1600-P", "size": "-2", "exposure": {"ETH": {"net": "400", "units": 0.3}, "USD": {"net": "10", "units": 10}}, "unrealised": "-7"},
        ]});
        assert_eq!(
            holdings(&answer),
            [
                Holding { market: "ETH".into(), value: Some(d("-574.2")), unrealised: Some(d("3.1")) },
                Holding { market: "ZZZ".into(), value: None, unrealised: None },
                Holding { market: "ETH-20270129-1600-P".into(), value: Some(d("410")), unrealised: Some(d("-7")) },
            ]
        );
        assert_eq!(holdings(&json!({})), []);
    }

    #[test]
    fn an_idle_strategy_has_no_row_and_still_counts_in_its_total() {
        let mut book = example();
        book.strategies.push(strategy(paper("p5"), "a5", [Some("0"), Some("0"), Some("0.001"), Some("40"), Some("-12")], &[]));
        let t = text(&book);
        assert!(!t.contains("a5"), "{t}");
        assert!(t.contains("\nPaper +0 +70 +70 +110 +75\n"), "{t}");
        // Nothing over 24 hours is not the same as a figure not stated.
        let unknown = strategy(paper("p6"), "a6", [None; 5], &[]);
        assert!(!unknown.is_idle());
    }

    #[test]
    fn a_total_with_an_unknown_part_reads_n_a() {
        let mut book = example();
        book.strategies.push(strategy(live(), "a4", [Some("0"), Some("0"), Some("0"), Some("0"), None], &[("SOL", Some("21900"), None)]));
        let t = text(&book);
        assert!(t.contains("\nLive +20 +45 +120 +573 n/a\n a1 +20 +45 +120 +573 +610\n a4 +0 +0 +0 +0 n/a\n"), "{t}");
        assert!(t.contains("\na4\n SOL +21.9k n/a\n"), "{t}");
    }

    #[test]
    fn a_side_with_no_account_is_left_out() {
        let mut book = example();
        book.strategies.retain(|s| s.part == Part::Paper);
        book.trades.retain(|t| t.strategy != "a1");
        let t = text(&book);
        assert!(!t.contains("Live") && t.contains("\nPaper +0 +70 +70 +70 +87\n"), "{t}");
    }

    #[test]
    fn fills_of_one_order_are_one_trade_and_an_opening_holding_is_none() {
        let s = strategy(paper("p2"), "a2", [Some("1"); 5], &[]);
        let fill = |order: &str, trade: &str, side: &str, size: &str, price: &str, at_ms: u64| {
            json!({"venue": "paper", "account": "p2", "dex": "xyz", "ticker": "SKHX", "side": side, "size": size, "price": price,
                "fee": "0.1", "order_id": order, "trade_id": trade, "at_micros": at_ms * 1_000})
        };
        let answer = json!({"rows": [
            fill("o-2", "o-2-2", "bid", "0.4", "982.5", NOW - 2 * HOUR),
            fill("o-2", "o-2-1", "bid", "0.5", "981.5", NOW - 2 * HOUR - 400),
            fill("o-1", "o-1-1", "ask", "1", "990", NOW - 9 * HOUR),
            fill("opening:SKHX", "", "bid", "3", "900", NOW - 40 * HOUR),
        ]});
        let found = trades(&s, &answer, LAST_TRADES);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!((found[0].strategy.as_str(), found[0].trade.market.as_str()), ("a2", "xyz:SKHX"));
        assert_eq!((found[0].trade.size, found[0].trade.price, found[0].trade.side), (d("0.9"), d("981.9"), Side::Buy));
        assert_eq!(trades(&s, &json!({"rows": []}), LAST_TRADES), []);
    }

    #[test]
    fn the_newest_trades_are_kept_whichever_strategy_made_them() {
        // The same order id under two strategies stays two trades.
        let all = vec![
            trade("a1", "BTC", Side::Buy, "1", "10", NOW - 5 * HOUR),
            trade("a2", "ETH", Side::Sell, "1", "10", NOW - 2 * HOUR),
            trade("a1", "SOL", Side::Buy, "1", "10", NOW - 30 * HOUR),
            trade("a3", "HYPE", Side::Buy, "1", "10", NOW - HOUR),
        ];
        let kept = newest(all, LAST_TRADES);
        assert_eq!(kept.iter().map(|t| t.strategy.as_str()).collect::<Vec<_>>(), ["a3", "a2", "a1"]);
        assert_eq!(kept[2].trade.market, "BTC");
    }

    #[test]
    fn the_update_reads_as_the_design_lays_it_out() {
        assert_eq!(
            text(&example()),
            "Algo book, 14:00\n\
             PnL ($) 3h 6h 24h 30D All\n\
             Live +20 +45 +120 +573 +610\n \
             a1 +20 +45 +120 +573 +610\n\
             Paper +0 +70 +70 +70 +87\n \
             a2 +0 +100 +100 +100 +104\n \
             a3 +0 -30 -30 -30 -17\n\
             Positions ($) Δ uPnL\n\
             a1\n \
             BTC +12.0k +480\n\
             a2\n \
             ETH -574 +3\n\
             Last trades ($):\n\
             a2\n \
             ETH 2h -574 @1,451.2\n\
             a1\n \
             BTC 5h +2,000 @61,240\n\
             3h-30D realised; All with open."
        );
        let html = message("14:00", &example(), &names::Display::default(), NOW).html();
        assert!(html.starts_with("🤖 <b>Algo book, 14:00</b>"), "{html}");
    }

    #[test]
    fn nothing_held_and_nothing_traded_is_said_in_one_line() {
        let mut book = example();
        for s in &mut book.strategies {
            s.holdings.clear();
            s.holds = false;
        }
        book.trades.clear();
        let t = text(&book);
        assert!(t.contains("\nNo open positions.\n3h-30D realised; All with open."), "{t}");
        assert!(!t.contains("Last trades") && !t.contains("Positions"), "{t}");
    }

    #[test]
    fn an_account_that_could_not_be_read_is_named_and_its_side_reads_n_a() {
        let mut book = example();
        book.strategies.retain(|s| s.part == Part::Paper);
        book.unreadable.push(live());
        let t = text(&book);
        assert!(t.contains("\nLive n/a n/a n/a n/a n/a\nPaper +0 +70 +70 +70 +87\n"), "{t}");
        assert!(t.ends_with("3h-30D realised; All with open.\nshared: could not be read."), "{t}");
        // Alone, it is still said.
        let alone = Book { unreadable: vec![live()], ..Book::default() };
        assert!(alone.says_something());
        assert_eq!(text(&alone), "Algo book, 14:00\nPnL ($) 3h 6h 24h 30D All\nLive n/a n/a n/a n/a n/a\nNo open positions.\nshared: could not be read.");
    }

    #[test]
    fn every_strategy_idle_says_nothing() {
        let book = Book { strategies: vec![strategy(paper("p2"), "a2", [Some("0"), Some("0"), Some("0"), Some("40"), Some("40")], &[])], ..Book::default() };
        assert!(!book.says_something());
        assert!(!Book::default().says_something());
        assert!(example().says_something());
    }

    #[test]
    fn every_row_fits_the_phone_and_a_long_name_is_shortened() {
        let long = "a-strategy-named-at-length";
        assert_eq!(long.len(), 26);
        let big = [Some("-1234567.8"), Some("-999999.4"), Some("-12345.6"), Some("98765.4"), Some("-99999")];
        let book = Book {
            strategies: vec![
                strategy(live(), long, big, &[("ETH-20270129-1600-P", Some("-123456.7"), Some("-12345.6")), ("ETH-20270429-1600-P", Some("98765"), Some("9876"))]),
                strategy(paper("p2"), "a2", big, &[("xyz:BRENTOIL", Some("-123456.7"), None)]),
            ],
            unreadable: Vec::new(),
            zone: String::new(),
            trades: vec![
                trade(long, "ETH-20270429-1600-P", Side::Sell, "12.345", "1234.56", NOW - 59 * 60_000),
                trade("a2", "xyz:BRENTOIL", Side::Buy, "1234.5678", "98765.4321", NOW - 29 * 24 * HOUR),
            ],
        };
        let html = message("14:00", &book, &names::Display::default(), NOW).html();
        let rows: Vec<&str> = html.lines().filter_map(|l| l.split("<code>").nth(1)?.split("</code>").next()).collect();
        assert!(rows.len() > 8, "{html}");
        for row in &rows {
            assert!(row.chars().count() <= WIDTH, "{row:?} in\n{html}");
        }
        // Five periods of millions leave a name a few characters.
        assert!(rows.iter().any(|r| r.starts_with(" a-") && r.contains('…')), "{html}");
        // Two trades running under one strategy share its name.
        let mut again = book.clone();
        again.trades.insert(1, trade(long, "BTC", Side::Buy, "1", "10", NOW - 2 * HOUR));
        let t = message("14:00", &again, &names::Display::default(), NOW).plain();
        assert_eq!(t.matches(long).count(), 2, "the positions and one run of trades: {t}");
        assert!(html.contains("BRENTOIL") && !html.contains("xyz:"), "{html}");
    }

    #[test]
    fn a_grid_figure_is_five_characters_or_fewer() {
        for (given, want) in [
            ("0", "+0"),
            ("-0.4", "+0"),
            ("-0.5", "-1"),
            ("999.4", "+999"),
            ("999.5", "+1.0k"),
            ("-1234", "-1.2k"),
            ("9949", "+9.9k"),
            ("9950", "+10k"),
            ("-99999", "-100k"),
            ("999499", "+999k"),
            ("999500", "+1.0M"),
            ("-1234567.8", "-1.2M"),
            ("98765432", "+99M"),
        ] {
            assert_eq!(cell(d(given)), want, "{given}");
            assert!(want.chars().count() <= 5);
        }
    }

    #[test]
    fn a_strategy_with_a_start_says_when_its_all_counts_from() {
        let mut book = example();
        // 2026-12-16 04:33:55 UTC.
        book.strategies[0].from_us = Some(1_797_395_635_856_030);
        let t = text(&book);
        assert!(t.ends_with("3h-30D realised; All with open.\na1: All from 16 Dec 04:33."), "{t}");
        assert_eq!(start(1_797_395_635_856_030, "Asia/Tokyo"), "16 Dec 13:33");
        assert_eq!(start(1_797_395_635_856_030, "nowhere"), "16 Dec 04:33", "UTC where the zone is unknown");
        // An idle strategy has no row, and no line of its own.
        book.strategies[0] = strategy(live(), "a1", [Some("0"); 5], &[]);
        book.strategies[0].from_us = Some(1_797_395_635_856_030);
        assert!(!text(&book).contains("All from"), "{}", text(&book));
        // The start is read from any period's row.
        let row = json!({"strategy": "a1", "total": "1", "exposure": {}, "unvalued": [], "pnl_from": 1_797_395_635_856_030i64});
        let answers = [0; 5].map(|_| json!({"strategies": [row.clone()]}));
        assert_eq!(strategies(&live(), &answers)[0].from_us, Some(1_797_395_635_856_030));
    }

    #[test]
    fn a_path_segment_is_escaped() {
        assert_eq!(segment("a-1_b.x~"), "a-1_b.x~");
        assert_eq!(segment("a b/c?"), "a%20b%2Fc%3F");
    }

    fn cfg(extra: Value) -> config::Config {
        let mut doc = json!({"telegram_chat": "1", "telegram_topics": {"algos": 77}, "digest": {"time": "07:00", "zone": "Asia/Tokyo"}});
        for (k, v) in extra.as_object().unwrap() {
            doc[k] = v.clone();
        }
        config::check(&doc).unwrap().config
    }

    fn due_id(c: &config::Config, sent: &Sent, at: &str) -> Option<String> {
        due(c, sent, ms(at)).map(|s| s.id)
    }

    #[test]
    fn an_update_is_due_at_the_start_of_every_hour_once() {
        let c = cfg(json!({}));
        let none = Sent::default();
        // 14:01 in Tokyo.
        assert_eq!(due_id(&c, &none, "2026-11-18T05:01:00Z"), Some("2026-11-18T14:00".into()));
        assert_eq!(due(&c, &none, ms("2026-11-18T05:01:00Z")).unwrap().time, "14:00");
        let sent = Sent { last_slot: Some("2026-11-18T14:00".into()), last_ms: None };
        assert_eq!(due_id(&c, &sent, "2026-11-18T05:06:00Z"), None, "asked again within the hour");
        assert_eq!(due_id(&c, &none, "2026-11-18T05:21:00Z"), None, "an hour missed is not sent late");
        assert_eq!(due_id(&c, &none, "2026-11-18T05:30:00Z"), None, "not on the half hour");
        assert_eq!(due_id(&c, &sent, "2026-11-18T06:00:30Z"), Some("2026-11-18T15:00".into()));
        assert_eq!(due_id(&c, &none, "2026-11-17T18:00:00Z"), Some("2026-11-18T03:00".into()), "at night");
    }

    #[test]
    fn no_update_is_due_while_switched_off_or_without_the_algos_topic() {
        let at = "2026-11-18T05:01:00Z";
        assert_eq!(due_id(&cfg(json!({"algo_book": false})), &Sent::default(), at), None);
        assert_eq!(due_id(&cfg(json!({"telegram_topics": {"risk": 42}})), &Sent::default(), at), None);
        assert_eq!(due_id(&cfg(json!({"telegram_topics": null})), &Sent::default(), at), None);
        assert!(due_id(&cfg(json!({})), &Sent::default(), at).is_some());
    }
}
