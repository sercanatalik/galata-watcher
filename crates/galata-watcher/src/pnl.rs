//! The PnL summary: every quarter of an hour, day and night, each watched
//! account's PnL over rolling 24h, 30D and all-time windows, then each open
//! position's 24-hour PnL, then the last three trades as a reminder of what
//! was done, then the algos' positions and the net position across book and
//! algos ([`crate::algobook`]).
//!
//! **Each account's windows** (`pnl-summary`, design D7): Hyperliquid's as
//! the venue states them; Derive's as the change in the subaccount's
//! recorded value over each window, labelled a value change. All from
//! galata-markets' history of the account's `pnl_history`.
//!
//! The lane asks at :00, :15, :30 and :45. A summary is due when the
//! local time (in the digest's zone) is within [`GRACE_MS`] of a slot's
//! start and `pnl.json` does not already record it. A slot missed is never sent late.
//!
//! It keeps its own `pnl.json`, so it never writes another mode's state.

use std::collections::HashMap;
use std::io;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::alert::{Alert, Kind, Side, amount};
use crate::check::{self, CheckError};
use crate::client::{AccountRef, Client};
use crate::config::Config;
use crate::daypnl::{self, DAY_MS, day_pnl};
use crate::files::{self, Paths};
use crate::message::{Align, Fit, Message, bold, text as words};
use crate::names;
use crate::source::{self, Fill, PnlPoint, Position};
use crate::stream;

/// How long after a slot's start it may still be sent.
pub const GRACE_MS: u64 = 10 * 60 * 1000;
/// A summary is due every this many minutes of the local hour.
pub const EVERY_MIN: i8 = 15;

/// When the last summary went, by `pnl.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sent {
    /// The local slot it was for: `2026-11-20T14:30`.
    pub last_slot: Option<String>,
    pub last_ms: Option<u64>,
}

/// A slot, local: a quarter hour for the summary, ten minutes for the
/// market update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    /// `2026-11-20T14:30`: the alert's id and `pnl.json`'s record.
    pub id: String,
    /// `14:30`: what the text shows.
    pub time: String,
}

#[derive(Debug)]
pub struct Outcome {
    pub alert: Alert,
    pub sent: Sent,
}

/// The slot a summary is due for at `now_ms`, if one is due. None while
/// the summary is switched off.
pub fn due(config: &Config, sent: &Sent, now_ms: u64) -> Option<Slot> {
    if !config.pnl_summary {
        return None;
    }
    slot_due(&config.digest.zone, EVERY_MIN, sent, now_ms)
}

/// The slot due at `now_ms` for something sent every `every_min` minutes
/// of the local hour, in `zone`: one that began less than [`GRACE_MS`] ago,
/// day or night, and is not the one `sent` records. Shared with the
/// market update, so both keep the same hours.
pub fn slot_due(zone: &str, every_min: i8, sent: &Sent, now_ms: u64) -> Option<Slot> {
    let tz = TimeZone::get(zone).ok()?;
    let local = Timestamp::from_millisecond(now_ms as i64).ok()?.to_zoned_datetime(tz);
    let (h, m) = (local.hour(), local.minute());
    let start = m - m % every_min;
    let into = (m % every_min) as u64 * 60_000 + local.second() as u64 * 1000 + local.millisecond() as u64;
    if into >= GRACE_MS {
        return None;
    }
    let time = format!("{h:02}:{start:02}");
    let id = format!("{}T{time}", local.date());
    (sent.last_slot.as_deref() != Some(id.as_str())).then_some(Slot { id, time })
}

/// One account's PnL over the rolling 24h, 30D and all-time windows.
/// `None` where it has no history.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Windows {
    pub day: Option<Decimal>,
    pub month: Option<Decimal>,
    pub all_time: Option<Decimal>,
    /// Derive's: the change in the subaccount's recorded value over each
    /// window, deposits and withdrawals in it included (design D7).
    pub value_change: bool,
}

impl Windows {
    /// Hyperliquid's, as the venue states them: the newest point of its
    /// `day`, `month` and `allTime` windows, perps, spot and vaults together.
    pub fn stated(points: &[PnlPoint]) -> Self {
        let last = |window: &str| points.iter().filter(|p| p.window == window).max_by_key(|p| p.time_ms).and_then(|p| p.pnl);
        Windows {
            day: last("day"),
            month: last("month"),
            all_time: last("allTime"),
            value_change: false,
        }
    }

    /// Derive's, from its recorded value: the newest value less the value at
    /// the window's start, the newest point at or before it. A window that
    /// began before the first point, or holds no point, reads `n/a`; all time
    /// is since the first point.
    pub fn value_changes(points: &[PnlPoint], now_ms: u64) -> Self {
        let mut valued: Vec<(u64, Decimal)> = points.iter().filter_map(|p| Some((p.time_ms, p.account_value?))).collect();
        valued.sort_by_key(|(t, _)| *t);
        let newest = valued.last().copied();
        let over = |start: u64| {
            let (newest_at, now) = newest?;
            let then = valued.iter().rev().find(|(t, _)| *t <= start)?.1;
            (newest_at > start).then_some(now - then)
        };
        Windows {
            day: over(now_ms.saturating_sub(DAY_MS)),
            month: over(now_ms.saturating_sub(30 * DAY_MS)),
            all_time: newest.zip(valued.first()).map(|((_, now), (_, first))| now - first),
            value_change: true,
        }
    }

    /// A paper account's, from the PnL it states since its last reset
    /// (`summary-algo-windows-usd-trades`, design D1): its PnL now less the
    /// PnL at the window's start, the newest point at or before it. A window
    /// that began before the first point counts from zero, as the account did
    /// not trade before its reset. All is its PnL now: `live_value`, the
    /// account's value as its positions are marked now, less its starting
    /// balance as the newest point states it (value less PnL), so that it
    /// agrees with the positions beside it; the newest point's PnL where
    /// either is missing, since points lag the marks by minutes. Never a value
    /// change: a paper account takes no deposits.
    pub fn since_reset(points: &[PnlPoint], live_value: Option<Decimal>, now_ms: u64) -> Self {
        let mut stated: Vec<(u64, Decimal)> = points.iter().filter_map(|p| Some((p.time_ms, p.pnl?))).collect();
        stated.sort_by_key(|(t, _)| *t);
        let start = points.iter().filter_map(|p| Some((p.time_ms, p.account_value? - p.pnl?))).max_by_key(|(t, _)| *t).map(|(_, s)| s);
        let newest = match (live_value, start) {
            (Some(value), Some(start)) => Some(value - start),
            _ => stated.last().map(|(_, p)| *p),
        };
        let over = |start: u64| {
            let then = stated.iter().rev().find(|(t, _)| *t <= start).map_or(Decimal::ZERO, |(_, p)| *p);
            newest.map(|now| now - then)
        };
        Windows {
            day: over(now_ms.saturating_sub(DAY_MS)),
            month: over(now_ms.saturating_sub(30 * DAY_MS)),
            all_time: newest,
            value_change: false,
        }
    }
}

impl Windows {
    /// Whether the account is left out of the summary (`pnl-summary`, "Idle
    /// accounts are left out"): no position held and nothing gained or lost
    /// over 24 hours, whatever its balance. An account emptied today is
    /// still shown, with the day's change.
    pub fn is_idle(&self, holds_positions: bool) -> bool {
        !holds_positions && self.day.is_none_or(|d| d.round_dp(2).is_zero())
    }
}


/// How many trades the summary ends with.
pub const LAST_TRADES: usize = 3;

/// One order's fills, together: what the trader thinks of as a trade.
#[derive(Debug, Clone, PartialEq)]
pub struct Trade {
    pub market: String,
    pub side: Side,
    pub size: Decimal,
    /// The average price, weighted by size.
    pub price: Decimal,
    /// The latest fill's time.
    pub time_ms: u64,
    /// Its market's mark now, where known.
    pub mark: Option<Decimal>,
}

impl Trade {
    /// Its dollar notional, signed: bought positive, sold negative.
    pub fn notional(&self) -> Decimal {
        match self.side {
            Side::Buy => self.size * self.price,
            Side::Sell => -(self.size * self.price),
        }
    }

    /// What the trade has made since, at the mark: bought below it or sold
    /// above it is a gain. `None` without a mark.
    pub fn pnl(&self) -> Option<Decimal> {
        let mark = self.mark?;
        let per_unit = match self.side {
            Side::Buy => mark - self.price,
            Side::Sell => self.price - mark,
        };
        Some(per_unit * self.size)
    }
}

/// The last `n` trades, newest first. Fills of one order of one account
/// make one trade; a fill without an order id stands alone.
pub fn last_trades(fills: &[Fill], n: usize) -> Vec<Trade> {
    let mut sorted: Vec<&Fill> = fills.iter().collect();
    sorted.sort_by(|a, b| (b.time_ms, &b.trade_id).cmp(&(a.time_ms, &a.trade_id)));
    let key = |f: &Fill| {
        if f.order_id.is_empty() || f.order_id == "0" {
            (false, f.account.path(), f.trade_id.clone())
        } else {
            (true, f.account.path(), f.order_id.clone())
        }
    };
    let mut keys = Vec::new();
    for f in &sorted {
        if !keys.contains(&key(f)) {
            keys.push(key(f));
            if keys.len() == n {
                break;
            }
        }
    }
    keys.iter()
        .map(|k| {
            let own: Vec<&&Fill> = sorted.iter().filter(|f| key(f) == *k).collect();
            let size: Decimal = own.iter().map(|f| f.size).sum();
            let paid: Decimal = own.iter().map(|f| f.size * f.price).sum();
            let dp = own.iter().map(|f| f.price.scale()).max().unwrap_or(0);
            let price = if size.is_zero() { own[0].price } else { (paid / size).round_dp(dp) };
            Trade {
                market: own[0].market.clone(),
                side: own[0].side,
                size: size.normalize(),
                price: price.normalize(),
                time_ms: own[0].time_ms,
                mark: None,
            }
        })
        .collect()
}

/// A time in the digest's zone, short enough for a phone: `14:21` today,
/// `Fri 23:41` within the last six days, `13 Nov` before. The previews'
/// headers use it; the summary's trades give their [`age`] instead.
pub fn trade_time(ms: u64, now_ms: u64, zone: &str) -> String {
    let Ok(tz) = TimeZone::get(zone) else {
        return crate::alert::utc(ms);
    };
    let at = |ms: u64| Timestamp::from_millisecond(ms as i64).map(|t| t.to_zoned_datetime(tz.clone()));
    match (at(ms), at(now_ms)) {
        (Ok(t), Ok(now)) if t.date() == now.date() => t.strftime("%H:%M").to_string(),
        (Ok(t), Ok(now)) if now.date().since(t.date()).is_ok_and(|d| d.get_days() < 7) => t.strftime("%a %H:%M").to_string(),
        (Ok(t), _) => t.strftime("%d %b").to_string(),
        _ => crate::alert::utc(ms),
    }
}

/// How wide, in characters, every table row of the summary may be: what a
/// phone shows on one line of a quote block, with room to spare.
pub const WIDTH: usize = 32;

/// A trade's age at `now_ms`, rounded down: `12m` under an hour, `9h` under
/// a day, `2d` beyond.
pub fn age(ms: u64, now_ms: u64) -> String {
    let min = now_ms.saturating_sub(ms) / 60_000;
    match min {
        0..60 => format!("{min}m"),
        60..1440 => format!("{}h", min / 60),
        _ => format!("{}d", min / 1440),
    }
}

/// The dex prefix the trades table leaves off a market's name.
pub const XYZ: &str = "xyz:";

/// `d` to `n` significant figures, never rounding its whole part:
/// `1234.5678` to 4 is `1235`, `0.012345` is `0.01235`.
pub fn figures(d: Decimal, n: u32) -> Decimal {
    let whole = d.abs().trunc();
    let dp = if whole.is_zero() {
        // Leading zeros after the point do not count.
        let mut x = d.abs();
        let mut zeros = 0;
        while !x.is_zero() && x < Decimal::ONE / Decimal::TEN && zeros < 20 {
            x *= Decimal::TEN;
            zeros += 1;
        }
        zeros + n
    } else {
        n.saturating_sub(whole.to_string().len() as u32)
    };
    d.round_dp_with_strategy(dp, rust_decimal::RoundingStrategy::MidpointAwayFromZero).normalize()
}

/// The summary (`pnl-summary`; `redesign-pnl-summary-message`, design D5).
///
/// `windows` are each account's, in the order watched. Accounts that are
/// idle ([`Windows::is_idle`]) are left out; the rest are one grid, a row
/// each, and the accounts whose windows are value changes are named under
/// it. `pnl` is each position's 24-hour PNL by [`daypnl::key`]; a position
/// missing from it reads `n/a`. Positions are grouped under their account's
/// name, and an account's group ends with a "closed / other" row when every
/// position in it has a figure: what the 24h window holds that open
/// positions do not. `trades` come with their ages already written, newest
/// first: each is its signed size (bought positive), its average price and
/// what it has made since at its mark ([`Trade::pnl`]), `n/a` without one;
/// a trade's market drops its `xyz:` dex prefix, for room. Markets are named
/// over positions and trades together ([`names::names`]), and every table
/// row fits [`WIDTH`]. Each position
/// states its dollar risk, `Δ$` ([`daypnl::delta_usd`]); an option's needs
/// its underlying's price, which [`message_with`] is given and this is not.
pub fn message(time: &str, windows: &[(AccountRef, Windows)], positions: &[Position], pnl: &HashMap<String, Decimal>, trades: &[(String, Trade)]) -> Message {
    message_with(time, windows, positions, pnl, trades, &HashMap::new())
}

/// [`message`], with options' underlyings' prices, by underlying (`ETH`),
/// for their `Δ$`.
pub fn message_with(
    time: &str,
    windows: &[(AccountRef, Windows)],
    positions: &[Position],
    pnl: &HashMap<String, Decimal>,
    trades: &[(String, Trade)],
    underlying_marks: &HashMap<String, Decimal>,
) -> Message {
    message_named(time, windows, positions, pnl, trades, underlying_marks, &names::Display::default())
}

/// What the summary states beyond the book's accounts
/// (`summary-algo-windows-usd-trades`): each algo's windows, and the spot
/// pairs that name and price spot markets.
#[derive(Debug, Clone, Default)]
pub struct Extras {
    /// Each algo's name, its windows and whether it holds a position, in the
    /// registry's order.
    pub algos: Vec<(String, Windows, bool)>,
    /// Hyperliquid's spot pairs, by the venue's name for each.
    pub spot: names::SpotPairs,
}

/// [`message_with`], naming each account as `display` says: by its venue
/// label where it has one (`show-venue-account-labels`).
pub fn message_named(
    time: &str,
    windows: &[(AccountRef, Windows)],
    positions: &[Position],
    pnl: &HashMap<String, Decimal>,
    trades: &[(String, Trade)],
    underlying_marks: &HashMap<String, Decimal>,
    display: &names::Display,
) -> Message {
    message_full(time, windows, positions, pnl, trades, underlying_marks, display, &Extras::default())
}

/// [`message_named`], with each algo's row in the grid after the accounts,
/// under the idle rule, and a line saying the algos' windows count from
/// their last reset; and with spot pairs named as `extras` names them.
#[allow(clippy::too_many_arguments)]
pub fn message_full(
    time: &str,
    windows: &[(AccountRef, Windows)],
    positions: &[Position],
    pnl: &HashMap<String, Decimal>,
    trades: &[(String, Trade)],
    underlying_marks: &HashMap<String, Decimal>,
    display: &names::Display,
    extras: &Extras,
) -> Message {
    let name_fit = Fit { width: WIDTH, shrink: 0 };
    let mut m = Message::new().icon("📊").line(vec![bold(format!("PnL summary, {time}"))]);

    let holds = |a: &AccountRef| positions.iter().any(|p| &p.account == a);
    let shown: Vec<&(AccountRef, Windows)> = windows.iter().filter(|(a, w)| !w.is_idle(holds(a))).collect();
    let algos: Vec<&(String, Windows, bool)> = extras.algos.iter().filter(|(_, w, held)| !w.is_idle(*held)).collect();
    if shown.is_empty() && algos.is_empty() {
        m = m.line(vec![words("No account has positions or a change over 24 hours.")]);
    } else {
        let short = |d: Option<Decimal>| d.map_or("n/a".into(), daypnl::usd_short);
        let row = |name: &str, w: &Windows| vec![name.to_string(), short(w.day), short(w.month), short(w.all_time)];
        let mut rows = vec![vec![String::new(), "24h".into(), "30D".into(), "All".into()]];
        rows.extend(shown.iter().map(|(a, w)| row(display.of(a), w)));
        rows.extend(algos.iter().map(|(name, w, _)| row(name, w)));
        m = m.table_fit(rows, &[Align::Left, Align::Right, Align::Right, Align::Right], 1, name_fit);
        let changes: Vec<&str> = shown.iter().filter(|(_, w)| w.value_change).map(|(a, _)| display.of(a)).collect();
        if !changes.is_empty() {
            m = m.line(vec![words(format!("Value change: {}", changes.join(", ")))]);
        }
        if !algos.is_empty() {
            m = m.line(vec![words("Algos: since last reset.")]);
        }
    }

    let names = names::names_with(positions.iter().map(|p| p.market.as_str()).chain(trades.iter().map(|(_, t)| t.market.as_str())), &extras.spot);
    if positions.is_empty() {
        m = m.line(vec![words("No open positions.")]);
    } else {
        // Accounts in the order watched, then any account not watched.
        let mut accounts: Vec<&AccountRef> = windows.iter().map(|(a, _)| a).collect();
        for p in positions {
            if !accounts.contains(&&p.account) {
                accounts.push(&p.account);
            }
        }
        // `Open positions ($)`: dollars without their `$`, no side column (Δ's
        // sign is the direction), one space apart, so names of 17 fit.
        let short = |d: Option<Decimal>| d.map_or("n/a".into(), daypnl::short);
        let mut rows: Vec<Vec<String>> = vec![vec![String::new(), "Δ".into(), "24h".into()]];
        for account in accounts {
            let own: Vec<&Position> = positions.iter().filter(|p| &p.account == account).collect();
            if own.is_empty() {
                continue;
            }
            rows.push(vec![display.of(account).to_string()]);
            for p in &own {
                // Without its `xyz:` dex prefix, as a trade is named.
                let name = &names[&p.market];
                rows.push(vec![
                    format!(" {}", name.strip_prefix(XYZ).unwrap_or(name)),
                    short(daypnl::delta_usd(p, underlying_marks)),
                    short(pnl.get(&daypnl::key(p)).copied()),
                ]);
            }
            let w = windows.iter().find(|(a, _)| a == account).map(|(_, w)| w);
            if let Some(w) = w.filter(|w| !w.value_change) {
                let listed: Option<Decimal> = own.iter().map(|p| pnl.get(&daypnl::key(p)).copied()).sum();
                if let (Some(day), Some(listed)) = (w.day, listed) {
                    rows.push(vec![" closed / other".into(), String::new(), daypnl::short(day - listed)]);
                }
            }
        }
        m = m.heading("Open positions ($)").table_fit(rows, &[Align::Left, Align::Right, Align::Right], 1, name_fit);
    }

    with_trades(m, trades, &names)
}

/// The last trades, as a table headed `Last trades ($)`; nothing where none.
pub fn with_trades(mut m: Message, trades: &[(String, Trade)], names: &HashMap<String, String>) -> Message {
    if !trades.is_empty() {
        let rows = trades
            .iter()
            .map(|(age, t)| {
                let name = &names[&t.market];
                vec![
                    age.clone(),
                    name.strip_prefix(XYZ).unwrap_or(name).to_string(),
                    daypnl::short(t.notional()),
                    format!("@{}", amount(figures(t.price, 5))),
                    t.pnl().map_or("n/a".into(), daypnl::short),
                ]
            })
            .collect();
        let align = [Align::Right, Align::Left, Align::Right, Align::Left, Align::Right];
        m = m.heading("Last trades ($)").table_fit(rows, &align, 1, Fit { width: WIDTH, shrink: 1 });
    }
    m
}

/// Each held option's underlying's Hyperliquid mark, fresh, by underlying
/// (`ETH`), for its `Δ$` (`position-risk-and-derive-day-pnl`, D2). One ask
/// of the prices; none when no option is held.
pub async fn underlying_marks(client: &Client, positions: &[Position], now_ms: u64) -> Result<HashMap<String, Decimal>, CheckError> {
    let underlyings: Vec<String> = positions
        .iter()
        .filter_map(|p| names::option_underlying(&p.market))
        .map(str::to_string)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if underlyings.is_empty() {
        return Ok(HashMap::new());
    }
    let prices = source::prices(client, &underlyings, None).await?;
    Ok(prices.iter().filter_map(|(u, p)| Some((u.clone(), source::fresh_mark(p, now_ms)?))).collect())
}

/// The summary's plain text; see [`message`].
pub fn text(time: &str, windows: &[(AccountRef, Windows)], positions: &[Position], pnl: &HashMap<String, Decimal>, trades: &[(String, Trade)]) -> String {
    message(time, windows, positions, pnl, trades).plain()
}

/// How far back the last trades are looked for.
const TRADES_MS: u64 = 30 * DAY_MS;
/// How far back Derive's value history is read for all time: two years.
const VALUE_HISTORY_MS: u64 = 730 * DAY_MS;

/// One account's windows, from galata-markets: Hyperliquid's newest stated
/// points, Derive's value history.
pub async fn windows(client: &Client, account: &AccountRef, now_ms: u64) -> Result<Windows, CheckError> {
    if account.venue == source::DERIVE {
        let points = source::pnl_points(client, account, now_ms.saturating_sub(VALUE_HISTORY_MS), now_ms + 1).await?;
        Ok(Windows::value_changes(&points, now_ms))
    } else {
        // The venue states each window afresh on every read: its newest
        // points are within the last two days.
        let points = source::pnl_points(client, account, now_ms.saturating_sub(2 * DAY_MS), now_ms + 1).await?;
        Ok(Windows::stated(&points))
    }
}

/// Each trade's mark: a held position's where it has one, else a fresh
/// Hyperliquid mark, asked once for the markets still without one. A Derive
/// market not held has none.
pub async fn trade_marks(client: &Client, mut trades: Vec<Trade>, fills: &[Fill], positions: &[Position], now_ms: u64) -> Result<Vec<Trade>, CheckError> {
    for t in trades.iter_mut() {
        t.mark = positions.iter().find(|p| p.market == t.market).and_then(|p| p.mark);
    }
    // A spot pair is priced from galata-markets' spot pairs ([`spot_marks`]),
    // never from its prices.
    let on_hyperliquid =
        |market: &str| !names::is_spot_index(market) && fills.iter().any(|f| f.market == market && f.account.venue == source::MARKETS_VENUE);
    let markets: Vec<String> = trades
        .iter()
        .filter(|t| t.mark.is_none() && on_hyperliquid(&t.market))
        .map(|t| t.market.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if markets.is_empty() {
        return Ok(trades);
    }
    let prices = source::prices(client, &markets, None).await?;
    for t in trades.iter_mut().filter(|t| t.mark.is_none()) {
        t.mark = prices.get(&t.market).and_then(|p| source::fresh_mark(p, now_ms));
    }
    Ok(trades)
}

/// How old a spot pair's mark may be and still price a trade: twice the spot
/// listing's five-minute refresh (`summary-algo-windows-usd-trades`, D4).
pub const SPOT_MARK_MS: u64 = 10 * 60 * 1000;

/// Each spot trade still without a mark takes its pair's, where `spot` states
/// one read no more than [`SPOT_MARK_MS`] before `now_ms`.
pub fn spot_marks(mut trades: Vec<Trade>, spot: &names::SpotPairs, now_ms: u64) -> Vec<Trade> {
    for t in trades.iter_mut().filter(|t| t.mark.is_none()) {
        if let Some(pair) = spot.get(&t.market).filter(|p| now_ms.saturating_sub(p.read_ms) <= SPOT_MARK_MS) {
            t.mark = pair.mark;
        }
    }
    trades
}

/// The venue whose spot pairs are named and priced.
const SPOT_VENUE: &str = "hyperliquid";

/// Hyperliquid's spot pairs, asked once and only where a trade or position is
/// in one: none where they cannot be had, never a failed summary.
async fn spot_pairs<'a>(client: &Client, mut markets: impl Iterator<Item = &'a str>) -> names::SpotPairs {
    if !markets.any(names::is_spot_index) {
        return names::SpotPairs::new();
    }
    client.spot_pairs(SPOT_VENUE).await.unwrap_or_default()
}

/// The summary, if one is due. Saves nothing; see [`commit`].
pub async fn run(galata: &check::Markets, paths: &Paths, now_ms: u64) -> Result<Option<Outcome>, CheckError> {
    let config = check::load_config(paths)?;
    let sent: Sent = files::read_json(&paths.pnl())?.unwrap_or_default();
    let Some(slot) = due(&config, &sent, now_ms) else {
        return Ok(None);
    };
    let client = &galata.client()?;
    let body = body(client, &config, &slot.time, now_ms).await?;
    Ok(Some(Outcome {
        alert: Alert {
            id: format!("pnl-{}", slot.id),
            kind: Kind::PnlSummary,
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
        .with_message(&body),
        sent: Sent {
            last_slot: Some(slot.id),
            last_ms: Some(now_ms),
        },
    }))
}

/// The summary as it is sent at `now_ms`, headed `time`: what [`run`] sends
/// and the preview prints, so the two never differ.
pub async fn body(client: &Client, config: &Config, time: &str, now_ms: u64) -> Result<Message, CheckError> {
    let (accounts, display) = stream::watched_named(config, client).await?;
    let mut all_windows = Vec::new();
    let mut fills = Vec::new();
    for a in &accounts {
        all_windows.push((a.clone(), windows(client, a, now_ms).await?));
        fills.extend(source::fills(client, a, now_ms.saturating_sub(TRADES_MS), now_ms + 1).await?);
    }
    // Hyperliquid rows carry no mark: take it from market prices.
    let positions = source::with_marks(client, source::positions(client, &accounts).await?, now_ms).await?;
    let pnl = day_pnl(client, &positions, now_ms).await?;
    let underlying_marks = underlying_marks(client, &positions, now_ms).await?;
    let trades = trade_marks(client, last_trades(&fills, LAST_TRADES), &fills, &positions, now_ms).await?;
    let spot = spot_pairs(client, trades.iter().map(|t| t.market.as_str()).chain(positions.iter().map(|p| p.market.as_str()))).await;
    let trades = spot_marks(trades, &spot, now_ms);
    let trades: Vec<(String, Trade)> = trades.into_iter().map(|t| (age(t.time_ms, now_ms), t)).collect();
    // The book's risk across every venue (add-risk-controls): asked once,
    // and an answer that cannot be had is said, never a failed summary.
    let risk_answer = client.get_json::<serde_json::Value>("/v1/risk", &[]).await.ok();
    let book_risk = crate::risk::read(risk_answer.as_ref(), now_ms);
    // Laid out by the owner's sub-books where galata-risk states them
    // (`summary-by-book`).
    let books = crate::bookview::read(risk_answer.as_ref());
    if !books.is_empty() {
        let algos = crate::bookview::algo_rows(client, &books).await;
        return Ok(crate::bookview::message(&crate::bookview::View {
            time,
            windows: &all_windows,
            positions: &positions,
            pnl: &pnl,
            trades: &trades,
            underlying_marks: &underlying_marks,
            display: &display,
            spot: &spot,
            books: &books,
            algos: &algos,
            risk: &book_risk,
        }));
    }
    // The algos' positions and the net across book and algos
    // (summary-algos-net): unreadable is said, never a failed summary.
    let algos = crate::algobook::fetch(client, now_ms).await;
    let extras = Extras {
        algos: algos
            .iter()
            .flat_map(|book| book.windows.iter().map(|(name, w)| (name.clone(), w.clone(), book.holds(name))))
            .collect(),
        spot,
    };
    let body = message_full(time, &all_windows, &positions, &pnl, &trades, &underlying_marks, &display, &extras);
    let body = crate::algobook::with_algos(body, &algos, &positions, &underlying_marks, WIDTH);
    Ok(crate::risk::with_risk(body, &book_risk))
}

/// Record the summary as sent: the alert first, then `pnl.json`.
pub fn commit(paths: &Paths, outcome: &Outcome) -> io::Result<()> {
    files::append_line(&paths.alerts(), &outcome.alert)?;
    files::write_json(&paths.pnl(), &outcome.sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;
    use serde_json::json;

    fn cfg(zone: &str) -> Config {
        config::check(&json!({
            "telegram_chat": "1",
            "digest": {"time": "07:00", "zone": zone}
        }))
        .unwrap()
        .config
    }

    fn ms(rfc3339: &str) -> u64 {
        rfc3339.parse::<Timestamp>().unwrap().as_millisecond() as u64
    }

    fn slot(id: &str) -> Option<String> {
        Some(id.to_string())
    }

    fn due_id(c: &Config, sent: &Sent, at: &str) -> Option<String> {
        due(c, sent, ms(at)).map(|s| s.id)
    }

    fn acct() -> AccountRef {
        AccountRef::new("hyperliquid", "acct")
    }

    fn position(coin: &str, szi: &str) -> Position {
        Position {
            account: acct(),
            market: coin.into(),
            size: szi.parse().unwrap(),
            mark: Some(Decimal::ONE_HUNDRED),
            liquidation: None,
            delta: None,
        }
    }

    /// One account's windows, as the summary takes them.
    fn one(w: Windows) -> Vec<(AccountRef, Windows)> {
        vec![(acct(), w)]
    }

    fn by_key(pairs: &[(&str, &str)]) -> HashMap<String, Decimal> {
        pairs.iter().map(|(m, v)| (format!("hyperliquid/acct/{m}"), d(v))).collect()
    }

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn windows(day: &str, month: &str, all: &str) -> Windows {
        Windows {
            day: Some(d(day)),
            month: Some(d(month)),
            all_time: Some(d(all)),
            value_change: false,
        }
    }

    #[test]
    fn a_missing_pnl_json_reads_as_nothing_sent() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let sent: Sent = files::read_json(&paths.pnl()).unwrap().unwrap_or_default();
        assert_eq!(sent, Sent::default());
    }

    #[test]
    fn slots_fall_every_quarter_hour_day_and_night() {
        // London is UTC+0 in November.
        let c = cfg("Europe/London");
        let none = Sent::default();
        assert_eq!(due_id(&c, &none, "2026-11-20T23:30:05Z"), slot("2026-11-20T23:30"), "23:30 is sent");
        assert_eq!(due_id(&c, &none, "2026-11-20T14:15:05Z"), slot("2026-11-20T14:15"));
        assert_eq!(due_id(&c, &none, "2026-11-20T14:45:05Z"), slot("2026-11-20T14:45"));
        assert_eq!(due_id(&c, &none, "2026-11-21T00:45:05Z"), slot("2026-11-21T00:45"));
        assert_eq!(due_id(&c, &none, "2026-11-21T01:00:05Z"), slot("2026-11-21T01:00"), "no quiet hours");
        assert_eq!(due_id(&c, &none, "2026-11-21T04:15:05Z"), slot("2026-11-21T04:15"));
        assert_eq!(due(&c, &none, ms("2026-11-20T14:30:05Z")).unwrap().time, "14:30");
    }

    #[test]
    fn nothing_is_due_while_switched_off() {
        let mut c = cfg("Europe/London");
        assert!(due(&c, &Sent::default(), ms("2026-11-20T14:00:05Z")).is_some());
        c.pnl_summary = false;
        assert_eq!(due_id(&c, &Sent::default(), "2026-11-20T14:00:05Z"), None);
    }

    #[test]
    fn a_slot_is_sent_once() {
        let c = cfg("Europe/London");
        let sent = Sent {
            last_slot: slot("2026-11-20T14:00"),
            last_ms: Some(0),
        };
        assert_eq!(due_id(&c, &sent, "2026-11-20T14:03:00Z"), None, "already sent");
        assert_eq!(due_id(&c, &sent, "2026-11-20T14:15:00Z"), slot("2026-11-20T14:15"));
    }

    #[test]
    fn a_slot_is_not_sent_past_its_grace() {
        let c = cfg("Europe/London");
        let none = Sent::default();
        assert_eq!(due_id(&c, &none, "2026-11-20T14:09:59Z"), slot("2026-11-20T14:00"));
        assert_eq!(due_id(&c, &none, "2026-11-20T14:11:00Z"), None, "14:11 is past the grace");
        assert_eq!(due_id(&c, &none, "2026-11-20T14:29:00Z"), None);
    }

    #[test]
    fn slots_follow_the_configured_zone() {
        // New York is UTC-5 in November: 03:30 UTC is 22:30 there.
        let c = cfg("America/New_York");
        let none = Sent::default();
        assert_eq!(due_id(&c, &none, "2026-11-21T03:30:00Z"), slot("2026-11-20T22:30"));
        assert_eq!(due_id(&c, &none, "2026-11-21T06:00:00Z"), slot("2026-11-21T01:00"));
        assert_eq!(due_id(&c, &none, "2026-11-21T09:00:00Z"), slot("2026-11-21T04:00"));
        assert_eq!(due_id(&c, &none, "2026-11-21T09:30:00Z"), slot("2026-11-21T04:30"));
    }

    #[test]
    fn three_windows_are_one_grid_row() {
        let m = message("14:30", &one(windows("1234.6", "-4102.2", "18870")), &[], &HashMap::new(), &[]);
        assert_eq!(m.plain(), "PnL summary, 14:30\n24h 30D All\nacct +$1,235 -$4,102 +$18.9k\nNo open positions.");
        assert_eq!(
            m.html(),
            "📊 <b>PnL summary, 14:30</b>\n\
             <blockquote><code>         24h     30D     All</code>\n<code>acct +$1,235 -$4,102 +$18.9k</code></blockquote>\n\
             No open positions."
        );
    }

    #[test]
    fn a_window_without_history_reads_n_a() {
        let w = Windows {
            all_time: None,
            ..windows("10", "20", "0")
        };
        let t = text("09:00", &one(w), &[position("BTC", "1")], &HashMap::new(), &[]);
        assert!(t.contains("acct +$10 +$20 n/a"), "{t}");
    }

    #[test]
    fn idle_accounts_are_left_out_and_all_idle_is_said() {
        let never_funded = (AccountRef::new("derive-xyz", "sub_a"), Windows { value_change: true, ..Windows::default() });
        let idle = (AccountRef::new("derive-xyz", "sub_b"), Windows { all_time: Some(Decimal::ZERO), value_change: true, ..Windows::default() });
        let emptied = (AccountRef::new("derive-xyz", "sub_c"), Windows { day: Some(d("-500")), value_change: true, ..Windows::default() });
        let t = text("14:30", &[(acct(), windows("1", "2", "3")), never_funded.clone(), idle, emptied], &[], &HashMap::new(), &[]);
        assert!(!t.contains("sub_a") && !t.contains("sub_b"), "{t}");
        assert!(t.contains("sub_c -$500 n/a n/a") && t.contains("Value change: sub_c"), "{t}");
        let t = text("14:30", std::slice::from_ref(&never_funded), &[], &HashMap::new(), &[]);
        assert_eq!(t, "PnL summary, 14:30\nNo account has positions or a change over 24 hours.\nNo open positions.");
    }

    #[test]
    fn an_account_holding_a_position_is_shown_without_a_days_change() {
        let w = Windows::default();
        let t = text("14:30", &one(w), &[position("BTC", "1")], &HashMap::new(), &[]);
        assert!(t.contains("acct n/a n/a n/a"), "{t}");
    }

    #[test]
    fn positions_are_grouped_with_side_and_day_pnl_and_reconciled() {
        let pnl = by_key(&[("BTC", "912"), ("ETH", "-140")]);
        let m = message("14:30", &one(windows("1235", "-4102", "18870")), &[position("BTC", "0.5"), position("ETH", "-2")], &pnl, &[]);
        assert_eq!(
            m.plain(),
            "PnL summary, 14:30\n24h 30D All\nacct +$1,235 -$4,102 +$18.9k\n\
             Open positions ($):\nΔ 24h\nacct\n BTC +50 +912\n ETH -200 -140\n closed / other +463"
        );
        assert!(
            m.html().ends_with(
                "<b>Open positions ($)</b>\n<blockquote><code>                   Δ  24h</code>\n<code>acct</code>\n\
                 <code> BTC             +50 +912</code>\n<code> ETH            -200 -140</code>\n\
                 <code> closed / other      +463</code></blockquote>"
            ),
            "{}",
            m.html()
        );
    }

    fn fill(coin: &str, side: &str, sz: &str, px: &str, time: u64, tid: u64, oid: u64) -> Fill {
        Fill {
            account: acct(),
            market: coin.into(),
            side: if side == "B" { Side::Buy } else { Side::Sell },
            size: d(sz),
            price: d(px),
            fee: Decimal::ZERO,
            time_ms: time,
            order_id: oid.to_string(),
            trade_id: tid.to_string(),
        }
    }

    #[test]
    fn the_last_three_trades_join_an_orders_fills_newest_first() {
        let fills = [
            fill("BTC", "B", "0.1", "60000", 1_000, 1, 7),
            fill("ETH", "A", "1", "3000", 2_000, 2, 8),
            // Order 9 filled in two parts, around an unrelated fill.
            fill("SOL", "B", "3", "150", 3_000, 3, 9),
            fill("HYPE", "A", "10", "40", 3_500, 4, 10),
            fill("SOL", "B", "1", "154", 4_000, 5, 9),
        ];
        let t = last_trades(&fills, 3);
        assert_eq!(t.iter().map(|t| t.market.as_str()).collect::<Vec<_>>(), ["SOL", "HYPE", "ETH"]);
        assert_eq!((t[0].size, t[0].price, t[0].time_ms), (d("4"), d("151"), 4_000));
        assert_eq!(last_trades(&[], 3), vec![]);
    }

    #[test]
    fn the_headers_clock_time_is_local() {
        let now = ms("2026-11-20T14:30:00Z");
        assert_eq!(trade_time(ms("2026-11-20T14:21:00Z"), now, "Europe/London"), "14:21");
        assert_eq!(trade_time(ms("2026-11-20T14:21:00Z"), now, "Europe/Istanbul"), "17:21");
    }

    #[test]
    fn a_trades_age_is_rounded_down_to_its_unit() {
        let now = ms("2026-11-20T14:30:00Z");
        assert_eq!(age(now - 40_000, now), "0m");
        assert_eq!(age(now - (12 * 60 + 40) * 1000, now), "12m");
        assert_eq!(age(now - 59 * 60_000, now), "59m");
        assert_eq!(age(now - 60 * 60_000, now), "1h");
        assert_eq!(age(ms("2026-11-20T05:29:00Z"), now), "9h");
        // Yesterday's 09:05, from the 14:30 summary.
        assert_eq!(age(ms("2026-11-19T09:05:00Z"), now), "1d");
        assert_eq!(age(ms("2026-11-13T09:05:00Z"), now), "7d");
        assert_eq!(age(now + 5_000, now), "0m", "a clock a little ahead is now");
    }

    #[test]
    fn the_summary_ends_with_the_last_trades() {
        let trades = vec![
            ("9m".to_string(), Trade { market: "BTC".into(), side: Side::Sell, size: d("0.05"), price: d("59300"), time_ms: 0, mark: Some(d("60100")) }),
            ("1d".to_string(), Trade { market: "ETH-PERP".into(), side: Side::Buy, size: d("1.2"), price: d("3012.5"), time_ms: 0, mark: None }),
        ];
        let m = message("14:30", &one(windows("1235", "-4102", "18870")), &[], &HashMap::new(), &trades);
        assert_eq!(
            m.plain(),
            "PnL summary, 14:30\n24h 30D All\nacct +$1,235 -$4,102 +$18.9k\nNo open positions.\n\
             Last trades ($):\n9m BTC -2,965 @59,300 -40\n1d ETH +3,615 @3,012.5 n/a"
        );
        assert!(
            m.html().ends_with("<b>Last trades ($)</b>\n<blockquote><code>9m BTC -2,965 @59,300  -40</code>\n<code>1d ETH +3,615 @3,012.5 n/a</code></blockquote>"),
            "{}",
            m.html()
        );
    }

    #[test]
    fn a_trades_pnl_is_its_move_to_the_mark() {
        let t = |side, mark: Option<&str>| Trade { market: "xyz:CL".into(), side, size: d("60"), price: d("83.05"), time_ms: 0, mark: mark.map(d) };
        assert_eq!(t(Side::Buy, Some("84.05")).pnl(), Some(d("60")));
        assert_eq!(t(Side::Sell, Some("84.05")).pnl(), Some(d("-60")));
        assert_eq!(t(Side::Buy, None).pnl(), None);
    }

    #[test]
    fn a_trade_drops_the_xyz_prefix_and_keeps_its_name_whole() {
        let trades = [
            ("5h".to_string(), Trade { market: "xyz:BRENTOIL".into(), side: Side::Buy, size: d("12.5"), price: d("71.234"), time_ms: 0, mark: Some(d("71.634")) }),
            ("5h".to_string(), Trade { market: "xyz:CL".into(), side: Side::Buy, size: d("40.125"), price: d("64.051"), time_ms: 0, mark: Some(d("63.951")) }),
        ];
        let t = text("14:30", &one(windows("1", "2", "3")), &[], &HashMap::new(), &trades);
        assert!(t.ends_with("Last trades ($):\n5h BRENTOIL +890 @71.234 +5\n5h CL +2,570 @64.051 -4"), "{t}");
    }

    fn stated(time_ms: u64, pnl: &str) -> PnlPoint {
        PnlPoint { window: "paper".into(), time_ms, pnl: Some(d(pnl)), account_value: None }
    }

    #[test]
    fn an_algo_reset_within_the_day_counts_every_window_from_zero() {
        let now = ms("2026-11-20T14:30:00Z");
        let reset = now - 10 * 3_600_000;
        let w = Windows::since_reset(&[stated(reset, "0"), stated(reset + 3_600_000, "90"), stated(now - 60_000, "250")], None, now);
        assert_eq!(w, Windows { day: Some(d("250")), month: Some(d("250")), all_time: Some(d("250")), value_change: false });
    }

    #[test]
    fn an_algo_with_a_longer_history_counts_each_window_from_its_start() {
        let now = ms("2026-11-20T14:30:00Z");
        let points = [stated(now - 30 * DAY_MS - 1_800_000, "-100"), stated(now - DAY_MS - 60_000, "400"), stated(now - 60_000, "550")];
        let w = Windows::since_reset(&points, None, now);
        assert_eq!((w.day, w.month, w.all_time), (Some(d("150")), Some(d("650")), Some(d("550"))));
        assert_eq!(Windows::since_reset(&[], None, now), Windows::default(), "no history is n/a throughout");
        assert_eq!(Windows::since_reset(&[], Some(d("100555")), now), Windows::default(), "no starting balance to measure from");
    }

    #[test]
    fn an_algos_pnl_now_is_its_live_value_less_its_starting_balance() {
        let now = ms("2026-11-20T14:30:00Z");
        // The newest point, two minutes old: value 100,550 at PnL 550, so a
        // starting balance of 100,000. Marked now, the account is 100,553.
        let mut newest = stated(now - 120_000, "550");
        newest.account_value = Some(d("100550"));
        let points = [stated(now - DAY_MS - 60_000, "400"), newest];
        let w = Windows::since_reset(&points, Some(d("100553")), now);
        assert_eq!((w.day, w.all_time), (Some(d("153")), Some(d("553"))));
    }

    fn algo_extras(rows: &[(&str, Windows, bool)]) -> Extras {
        Extras { algos: rows.iter().map(|(n, w, h)| (n.to_string(), w.clone(), *h)).collect(), ..Extras::default() }
    }

    fn full(w: &[(AccountRef, Windows)], extras: &Extras) -> String {
        message_full("14:30", w, &[], &HashMap::new(), &[], &HashMap::new(), &names::Display::default(), extras).plain()
    }

    #[test]
    fn each_algo_has_a_row_after_the_accounts_and_its_windows_are_said_to_count_from_its_reset() {
        let extras = algo_extras(&[("a1", windows("250", "250", "250"), true), ("idle", windows("0", "40", "40"), false)]);
        let t = full(&one(windows("1235", "-4102", "18870")), &extras);
        assert!(
            t.starts_with("PnL summary, 14:30\n24h 30D All\nacct +$1,235 -$4,102 +$18.9k\na1 +$250 +$250 +$250\nAlgos: since last reset.\n"),
            "{t}"
        );
        assert!(!t.contains("idle"), "an idle algo is left out: {t}");
        let html = message_full("14:30", &one(windows("1235", "-4102", "18870")), &[], &HashMap::new(), &[], &HashMap::new(), &names::Display::default(), &extras).html();
        assert!(html.lines().filter(|l| l.contains("<code>")).all(|l| l.replace("<blockquote>", "").replace("<code>", "").replace("</code>", "").replace("</blockquote>", "").chars().count() <= 32), "{html}");
    }

    #[test]
    fn an_algo_alone_makes_the_grid_and_an_unread_history_is_n_a() {
        let extras = algo_extras(&[("a1", Windows::default(), true)]);
        let t = full(&[], &extras);
        assert!(t.starts_with("PnL summary, 14:30\n24h 30D All\na1 n/a n/a n/a\nAlgos: since last reset.\n"), "{t}");
        assert!(!t.contains("No account has positions"), "{t}");
    }

    #[test]
    fn a_trade_states_its_dollar_notional() {
        let t = |side, size: &str, price: &str, mark: &str| {
            let trade = Trade { market: "xyz:CL".into(), side, size: d(size), price: d(price), time_ms: 0, mark: Some(d(mark)) };
            text("14:30", &one(windows("1", "2", "3")), &[], &HashMap::new(), &[("1h".into(), trade)])
        };
        assert!(t(Side::Buy, "60", "83.05", "84.05").ends_with("\n1h CL +4,983 @83.05 +60"), "{}", t(Side::Buy, "60", "83.05", "84.05"));
        assert!(t(Side::Sell, "250", "64", "64").ends_with("\n1h CL -16.0k @64 +0"), "{}", t(Side::Sell, "250", "64", "64"));
    }

    #[test]
    fn a_position_drops_the_xyz_prefix_as_a_trade_does() {
        let t = text("14:30", &one(windows("1", "2", "3")), &[position("xyz:GOLD", "2")], &HashMap::new(), &[]);
        assert!(t.contains("\nacct\n GOLD +200 n/a"), "{t}");
        assert!(!t.contains("xyz:"), "{t}");
    }

    #[test]
    fn a_trades_figures_are_cut_to_significant_ones() {
        assert_eq!(figures(d("1234.5678"), 4), d("1235"));
        assert_eq!(figures(d("98765.4321"), 5), d("98765"));
        assert_eq!(figures(d("71.234"), 5), d("71.234"));
        assert_eq!(figures(d("40.125"), 4), d("40.13"));
        assert_eq!(figures(d("0.012345"), 4), d("0.01235"));
        assert_eq!(figures(d("123456"), 4), d("123456"), "whole digits stay");
    }

    #[test]
    fn an_option_reads_alike_in_positions_and_trades() {
        let mut held = position("ETH-20270319-2400-P", "-5");
        held.account = AccountRef::new("derive-xyz", "purse_s3");
        let traded = Trade { market: "ETH-20270226-2400-P".into(), side: Side::Sell, size: d("3"), price: d("88"), time_ms: 0, mark: None };
        let solo = Trade { market: "ETH-20270319-2800-C".into(), side: Side::Sell, size: d("5"), price: d("40"), time_ms: 0, mark: None };
        let w = Windows { value_change: true, ..windows("1", "2", "3") };
        let t = text("14:30", &[(held.account.clone(), w)], &[held], &HashMap::new(), &[("2h".into(), traded), ("3h".into(), solo)]);
        assert!(t.contains("\n ETH 2400P 19 n/a n/a\n"), "no delta, no underlying price: {t}");
        assert!(t.contains("\n2h ETH 2400P 26 -264 @88 n/a\n3h ETH 2800C -200 @40 n/a"), "{t}");
    }

    #[test]
    fn every_row_of_a_crowded_summary_fits_the_phone() {
        let s3 = AccountRef::new("derive-xyz", "purse_s3");
        let long = AccountRef::new("hyperliquid", "a_rather_long_alias");
        let on = |a: &AccountRef, market: &str, size: &str| Position { account: a.clone(), ..position(market, size) };
        let positions = [
            position("xyz:BRENTOIL", "-120"),
            on(&s3, "ETH-PERP", "2"),
            on(&s3, "ETH-20270319-2400-P", "-5"),
            on(&s3, "ETH-20270619-2400-P", "-5"),
            on(&long, "HYPE", "1500"),
        ];
        let pnl: HashMap<String, Decimal> = positions.iter().map(|p| (daypnl::key(p), d("-123456.78"))).collect();
        let big = windows("-1234567", "98765432", "-99999");
        let windows = [(acct(), big.clone()), (s3.clone(), Windows { value_change: true, ..big.clone() }), (long.clone(), big)];
        let trade = |market: &str, size: &str, price: &str| Trade { market: market.into(), side: Side::Sell, size: d(size), price: d(price), time_ms: 0, mark: Some(d(price)) };
        let trades = [
            ("59m".to_string(), trade("ETH-20270619-2400-P", "12.345", "1234.56")),
            ("23h".to_string(), trade("xyz:BRENTOIL", "1234.5678", "98765.4321")),
            ("29d".to_string(), trade("ETH-PERP", "0.75", "2210.5")),
        ];
        let html = crate::risk::with_risk(message("14:30", &windows, &positions, &pnl, &trades), &crate::risk::BookRisk::Unavailable).html();
        for row in html.lines().filter_map(|l| l.split("<code>").nth(1)?.split("</code>").next()) {
            assert!(row.chars().count() <= WIDTH, "{row:?} in\n{html}");
        }
        assert!(html.contains("ETH 2400P 19Mar") && html.contains("ETH 2400P 19Jun"), "{html}");
    }

    #[test]
    fn a_labelled_account_is_named_by_its_label_and_escaped() {
        let s3 = AccountRef::new("derive-xyz", "purse_s3");
        let listed = [crate::client::Listed { venue: s3.venue.clone(), alias: s3.alias.clone(), name: Some("vol <book>".into()), kinds: Default::default() }];
        let display = names::Display::from_listing(&listed);
        let held = Position { account: s3.clone(), ..position("ETH-PERP", "1") };
        let w = [(acct(), windows("1", "2", "3")), (s3.clone(), Windows { value_change: true, ..windows("4", "5", "6") })];
        let m = message_named("14:30", &w, &[held], &HashMap::new(), &[], &HashMap::new(), &display);
        let t = m.plain();
        assert!(t.contains("\nvol <book> +$4 +$5 +$6\n"), "the grid row: {t}");
        assert!(t.contains("Value change: vol <book>"), "{t}");
        assert!(t.contains("Open positions ($):\nΔ 24h\nvol <book>\n ETH"), "the group: {t}");
        assert!(!t.contains("purse_s3"), "{t}");
        assert!(m.html().contains("vol &lt;book&gt;") && !m.html().contains("vol <book>"), "escaped: {}", m.html());
    }

    #[test]
    fn the_longest_option_names_fit_beside_six_character_figures() {
        let s3 = AccountRef::new("derive-xyz", "purse_s3");
        let opt = |market: &str| Position { account: s3.clone(), delta: Some(d("-0.41")), ..position(market, "-30") };
        let positions = [opt("ETH-20270129-1600-P"), opt("ETH-20270429-1600-P")];
        let pnl: HashMap<String, Decimal> = positions.iter().map(|p| (daypnl::key(p), d("-1234"))).collect();
        let eth = HashMap::from([("ETH".to_string(), d("1000"))]);
        let w = [(s3.clone(), Windows { value_change: true, ..windows("1", "2", "3") })];
        let m = message_with("14:30", &w, &positions, &pnl, &[], &eth);
        let html = m.html();
        for row in html.lines().filter_map(|l| l.split("<code>").nth(1)?.split("</code>").next()) {
            assert!(row.chars().count() <= WIDTH, "{row:?} in\n{html}");
        }
        // -30 × -0.41 × 1,000 = +12,300: short puts, long delta.
        assert!(m.plain().contains("\n ETH 1600P 29Jan +12.3k -1,234\n ETH 1600P 29Apr +12.3k -1,234"), "{}", m.plain());
        assert!(!html.contains('…'), "no name cut: {html}");
    }

    #[test]
    fn a_position_without_a_day_old_price_reads_n_a_and_drops_the_reconciliation() {
        let pnl = by_key(&[("BTC", "912")]);
        let t = text("14:30", &one(windows("1235", "0", "0")), &[position("BTC", "1"), position("ETH", "-1")], &pnl, &[]);
        assert!(t.contains(" ETH -100 n/a"), "{t}");
        assert!(!t.contains("closed / other"), "{t}");
    }

    #[test]
    fn no_day_figure_drops_the_reconciliation() {
        let pnl = by_key(&[("BTC", "912")]);
        let w = Windows {
            day: None,
            ..windows("0", "1", "2")
        };
        let t = text("14:30", &one(w), &[position("BTC", "1")], &pnl, &[]);
        assert!(t.contains("acct n/a") && !t.contains("closed / other"), "{t}");
    }

    fn point(window: &str, time_ms: u64, pnl: Option<&str>, value: Option<&str>) -> PnlPoint {
        PnlPoint { window: window.into(), time_ms, pnl: pnl.map(d), account_value: value.map(d) }
    }

    #[test]
    fn hyperliquids_windows_are_the_newest_points_it_states() {
        let w = Windows::stated(&[
            point("day", 1, Some("5"), None),
            point("day", 2, Some("1234.6"), None),
            point("month", 2, Some("-4102.2"), None),
            point("perpDay", 3, Some("9"), None),
        ]);
        assert_eq!((w.day, w.month, w.all_time, w.value_change), (Some(d("1234.6")), Some(d("-4102.2")), None, false));
    }

    #[test]
    fn an_account_is_idle_with_no_position_and_no_days_change() {
        assert!(Windows::default().is_idle(false), "never funded");
        assert!(windows("0", "5", "2500").is_idle(false), "funded but idle: whatever its balance");
        assert!(!Windows { day: Some(d("-500")), ..Windows::default() }.is_idle(false), "shown the day it is emptied");
        assert!(!Windows::default().is_idle(true), "a position held keeps it");
        assert!(Windows { day: Some(d("0.004")), ..Windows::default() }.is_idle(false), "less than a cent is nothing");
    }

    #[test]
    fn a_derive_subaccounts_windows_are_its_value_change() {
        let now = 40 * DAY_MS;
        let w = Windows::value_changes(
            &[
                point("3600", now - 35 * DAY_MS, None, Some("8000")),
                point("3600", now - DAY_MS - 1, None, Some("9000")),
                point("3600", now - 60_000, None, Some("9450")),
            ],
            now,
        );
        assert_eq!((w.day, w.month, w.all_time), (Some(d("450")), Some(d("1450")), Some(d("1450"))));
        let derive = (AccountRef::new("derive-xyz", "purse_s3"), w);
        let t = text("14:30", std::slice::from_ref(&derive), &[], &HashMap::new(), &[]);
        assert!(t.starts_with("PnL summary, 14:30\n24h 30D All\npurse_s3 +$450 +$1,450 +$1,450\nValue change: purse_s3\n"), "{t}");
        // A subaccount newer than the window has none for it.
        let young = Windows::value_changes(&[point("3600", now - 60_000, None, Some("9450"))], now);
        assert_eq!((young.day, young.month, young.all_time), (None, None, Some(Decimal::ZERO)));
        // Nor does a window holding no point: nothing was recorded in it.
        let stale = Windows::value_changes(&[point("3600", now - 35 * DAY_MS, None, Some("8000")), point("3600", now - 3 * DAY_MS, None, Some("9000"))], now);
        assert_eq!((stale.day, stale.month), (None, Some(d("1000"))));
    }

    #[test]
    fn several_accounts_each_have_their_windows_and_reconciliation() {
        let derive = AccountRef::new("derive-xyz", "purse_s3");
        let mut eth = position("ETH-PERP", "1");
        eth.account = derive.clone();
        let mut dw = windows("450", "1450", "1450");
        dw.value_change = true;
        let t = text(
            "14:30",
            &[(acct(), windows("1235", "-4102", "18870")), (derive, dw)],
            &[position("BTC", "0.5"), eth],
            &by_key(&[("BTC", "912")]),
            &[],
        );
        // purse_s3's are value changes: no closed / other row for it.
        assert_eq!(
            t,
            "PnL summary, 14:30\n24h 30D All\nacct +$1,235 -$4,102 +$18.9k\npurse_s3 +$450 +$1,450 +$1,450\n\
             Value change: purse_s3\n\
             Open positions ($):\nΔ 24h\nacct\n BTC +50 +912\n closed / other +323\npurse_s3\n ETH +100 n/a"
        );
    }
}
