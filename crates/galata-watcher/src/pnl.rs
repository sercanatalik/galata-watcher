//! The PnL summary: every half hour outside the night, each watched
//! account's PnL over rolling 24h, 30D and all-time windows, then each open
//! position's 24-hour PnL, then the last three trades as a reminder of what
//! was done.
//!
//! **Each account's windows** (`pnl-summary`, design D7): Hyperliquid's as
//! the venue states them; Derive's as the change in the subaccount's
//! recorded value over each window, labelled a value change. All from
//! galata-markets' history of the account's `pnl_history`.
//!
//! The lane asks on the hour and the half hour. A summary is due when the
//! local time (in the digest's zone) is within [`GRACE_MS`] of a slot's
//! start, the slot starts outside [`QUIET_FROM`]..[`QUIET_UNTIL`], and
//! `pnl.json` does not already record it. A slot missed is never sent late.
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
use crate::daypnl::{self, DAY_MS, day_pnl, usd};
use crate::digest::label;
use crate::files::{self, Paths};
use crate::message::{Align, Message, bold, text as words};
use crate::source::{self, Fill, PnlPoint, Position};
use crate::stream;

/// Quiet hours, local, in minutes after midnight: no slot starting at or
/// after 01:00 and before 04:30.
pub const QUIET_FROM: i16 = 60;
pub const QUIET_UNTIL: i16 = 4 * 60 + 30;
/// How long after a slot's start it may still be sent.
pub const GRACE_MS: u64 = 10 * 60 * 1000;

/// When the last summary went, by `pnl.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sent {
    /// The local slot it was for: `2026-11-20T14:30`.
    pub last_slot: Option<String>,
    pub last_ms: Option<u64>,
}

/// A half-hour slot, local.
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
    slot_due(&config.digest.zone, 30, sent, now_ms)
}

/// The slot due at `now_ms` for something sent every `every_min` minutes
/// of the local hour, in `zone`: one that began less than [`GRACE_MS`] ago,
/// outside quiet hours, and is not the one `sent` records. Shared with the
/// market update, so both keep the same hours.
pub fn slot_due(zone: &str, every_min: i8, sent: &Sent, now_ms: u64) -> Option<Slot> {
    let tz = TimeZone::get(zone).ok()?;
    let local = Timestamp::from_millisecond(now_ms as i64).ok()?.to_zoned_datetime(tz);
    let (h, m) = (local.hour(), local.minute());
    let start = m - m % every_min;
    if (QUIET_FROM..QUIET_UNTIL).contains(&(i16::from(h) * 60 + i16::from(start))) {
        return None;
    }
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
}

fn or_na(d: Option<Decimal>) -> String {
    d.map_or("n/a".into(), usd)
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
            }
        })
        .collect()
}

/// A trade's time in the digest's zone, short enough for a phone: `14:21`
/// today, `Fri 23:41` within the last six days, `13 Nov` before.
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

/// The summary. `windows` are each account's, in the order watched; one
/// account's are shown bare, several each under its alias. `pnl` is each
/// position's 24-hour PNL by [`daypnl::key`]; a position missing from it
/// reads `n/a`. `trades` come with their times already written, newest
/// first.
///
/// An account's positions are reconciled against its 24h window with a
/// "Closed / other" row when every one of them has a figure: what the window
/// holds that open positions do not.
pub fn message(time: &str, windows: &[(AccountRef, Windows)], positions: &[Position], pnl: &HashMap<String, Decimal>, trades: &[(String, Trade)]) -> Message {
    let money = [Align::Left, Align::Right, Align::Right];
    let several = windows.len() > 1;
    let mut m = Message::new().icon("📊").line(vec![bold(format!("PnL summary, {time}"))]);
    for (account, w) in windows {
        if several || w.value_change {
            let what = if w.value_change { format!("{}, value change", account.alias) } else { account.alias.clone() };
            m = m.heading(what);
        }
        m = m.table(
            vec![
                vec!["24h".into(), or_na(w.day)],
                vec!["30D".into(), or_na(w.month)],
                vec!["All-time".into(), or_na(w.all_time)],
            ],
            &money,
        );
    }
    if positions.is_empty() {
        m = m.line(vec![words("No open positions.")]);
    } else {
        let mut rows: Vec<Vec<String>> = positions
            .iter()
            .map(|p| {
                let side = if p.long() { "long" } else { "short" };
                vec![label(p, positions), side.into(), or_na(pnl.get(&daypnl::key(p)).copied())]
            })
            .collect();
        for (account, w) in windows {
            let own: Vec<&Position> = positions.iter().filter(|p| &p.account == account).collect();
            if own.is_empty() || w.value_change {
                continue;
            }
            let listed: Option<Decimal> = own.iter().map(|p| pnl.get(&daypnl::key(p)).copied()).sum();
            if let (Some(day), Some(listed)) = (w.day, listed) {
                let what = if several { format!("{} closed / other", account.alias) } else { "Closed / other".into() };
                rows.push(vec![what, String::new(), usd(day - listed)]);
            }
        }
        m = m.heading("Open positions").table(rows, &[Align::Left, Align::Left, Align::Right]);
    }
    if !trades.is_empty() {
        let rows = trades
            .iter()
            .map(|(when, t)| {
                let side = match t.side {
                    Side::Buy => "B",
                    Side::Sell => "S",
                };
                vec![when.clone(), t.market.clone(), side.into(), amount(t.size), format!("@{}", amount(t.price))]
            })
            .collect();
        // One space apart, so a row fits a phone's width.
        m = m.heading("Last trades").table_spaced(rows, &[Align::Left, Align::Left, Align::Left, Align::Right, Align::Left], 1);
    }
    m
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

/// The summary, if one is due. Saves nothing; see [`commit`].
pub async fn run(galata: &check::Markets, paths: &Paths, now_ms: u64) -> Result<Option<Outcome>, CheckError> {
    let config = check::load_config(paths)?;
    let sent: Sent = files::read_json(&paths.pnl())?.unwrap_or_default();
    let Some(slot) = due(&config, &sent, now_ms) else {
        return Ok(None);
    };
    let client = &galata.client()?;
    let accounts = stream::watched(&config, client).await?;
    let mut all_windows = Vec::new();
    let mut fills = Vec::new();
    for a in &accounts {
        all_windows.push((a.clone(), windows(client, a, now_ms).await?));
        fills.extend(source::fills(client, a, now_ms.saturating_sub(TRADES_MS), now_ms + 1).await?);
    }
    let positions = source::positions(client, &accounts).await?;
    let pnl = day_pnl(client, &positions, now_ms).await?;
    let trades: Vec<(String, Trade)> = last_trades(&fills, LAST_TRADES)
        .into_iter()
        .map(|t| (trade_time(t.time_ms, now_ms, &config.digest.zone), t))
        .collect();
    // The book's risk across every venue (add-risk-controls): asked once,
    // and an answer that cannot be had is said, never a failed summary.
    let book_risk = crate::risk::fetch(client, now_ms).await;
    let body = crate::risk::with_risk(message(&slot.time, &all_windows, &positions, &pnl, &trades), &book_risk);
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
        }
        .with_message(&body),
        sent: Sent {
            last_slot: Some(slot.id),
            last_ms: Some(now_ms),
        },
    }))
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

    fn main() -> AccountRef {
        AccountRef::new("hyperliquid", "main")
    }

    fn position(coin: &str, szi: &str) -> Position {
        Position {
            account: main(),
            market: coin.into(),
            size: szi.parse().unwrap(),
            mark: Some(Decimal::ONE_HUNDRED),
            liquidation: None,
        }
    }

    /// One account's windows, as the summary takes them.
    fn one(w: Windows) -> Vec<(AccountRef, Windows)> {
        vec![(main(), w)]
    }

    fn by_key(pairs: &[(&str, &str)]) -> HashMap<String, Decimal> {
        pairs.iter().map(|(m, v)| (format!("hyperliquid/main/{m}"), d(v))).collect()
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
    fn slots_fall_on_the_hour_and_half_hour_outside_quiet_hours() {
        // London is UTC+0 in November.
        let c = cfg("Europe/London");
        let none = Sent::default();
        assert_eq!(due_id(&c, &none, "2026-11-20T23:30:05Z"), slot("2026-11-20T23:30"), "23:30 is sent");
        assert_eq!(due_id(&c, &none, "2026-11-21T00:30:05Z"), slot("2026-11-21T00:30"), "the last of the night");
        assert_eq!(due_id(&c, &none, "2026-11-21T01:00:05Z"), None, "01:00 is quiet");
        assert_eq!(due_id(&c, &none, "2026-11-21T04:00:05Z"), None, "04:00 is quiet");
        assert_eq!(due_id(&c, &none, "2026-11-21T04:30:05Z"), slot("2026-11-21T04:30"), "the first of the morning");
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
        assert_eq!(due_id(&c, &sent, "2026-11-20T14:30:00Z"), slot("2026-11-20T14:30"));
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
    fn slots_and_quiet_hours_follow_the_configured_zone() {
        // New York is UTC-5 in November: 03:30 UTC is 22:30 there.
        let c = cfg("America/New_York");
        let none = Sent::default();
        assert_eq!(due_id(&c, &none, "2026-11-21T03:30:00Z"), slot("2026-11-20T22:30"));
        assert_eq!(due_id(&c, &none, "2026-11-21T06:00:00Z"), None, "01:00 in New York");
        assert_eq!(due_id(&c, &none, "2026-11-21T09:00:00Z"), None, "04:00 in New York");
        assert_eq!(due_id(&c, &none, "2026-11-21T09:30:00Z"), slot("2026-11-21T04:30"));
    }

    #[test]
    fn three_windows_are_signed_and_rounded() {
        let t = text("14:30", &one(windows("1234.6", "-4102.2", "18870")), &[], &HashMap::new(), &[]);
        assert_eq!(t, "PnL summary, 14:30\n24h +$1,235\n30D -$4,102\nAll-time +$18,870\nNo open positions.");
    }

    #[test]
    fn a_window_without_history_reads_n_a() {
        let w = Windows {
            all_time: None,
            ..windows("10", "20", "0")
        };
        let t = text("09:00", &one(w), &[], &HashMap::new(), &[]);
        assert!(t.contains("All-time n/a"), "{t}");
    }

    #[test]
    fn positions_are_listed_with_side_and_day_pnl_and_reconciled() {
        let pnl = by_key(&[("BTC", "912"), ("ETH", "-140")]);
        let t = text(
            "14:30",
            &one(windows("1235", "-4102", "18870")),
            &[position("BTC", "0.5"), position("ETH", "-2")],
            &pnl,
            &[],
        );
        assert_eq!(
            t,
            "PnL summary, 14:30\n24h +$1,235\n30D -$4,102\nAll-time +$18,870\n\
             Open positions:\nBTC long +$912\nETH short -$140\nClosed / other +$463"
        );
    }

    fn fill(coin: &str, side: &str, sz: &str, px: &str, time: u64, tid: u64, oid: u64) -> Fill {
        Fill {
            account: main(),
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
    fn trade_times_are_local_and_dated_before_today() {
        let now = ms("2026-11-20T14:30:00Z");
        assert_eq!(trade_time(ms("2026-11-20T14:21:00Z"), now, "Europe/London"), "14:21");
        assert_eq!(trade_time(ms("2026-11-20T14:21:00Z"), now, "Europe/Istanbul"), "17:21");
        assert_eq!(trade_time(ms("2026-11-19T09:05:00Z"), now, "Europe/London"), "Thu 09:05");
        assert_eq!(trade_time(ms("2026-11-13T09:05:00Z"), now, "Europe/London"), "13 Nov");
    }

    #[test]
    fn the_summary_ends_with_the_last_trades() {
        let trades = vec![
            ("14:21".to_string(), Trade { market: "BTC".into(), side: Side::Sell, size: d("0.05"), price: d("59300"), time_ms: 0 }),
            ("Thu 09:05".to_string(), Trade { market: "ETH".into(), side: Side::Buy, size: d("1.2"), price: d("3012.5"), time_ms: 0 }),
        ];
        let m = message("14:30", &one(windows("1235", "-4102", "18870")), &[], &HashMap::new(), &trades);
        assert_eq!(
            m.plain(),
            "PnL summary, 14:30\n24h +$1,235\n30D -$4,102\nAll-time +$18,870\nNo open positions.\n\
             Last trades:\n14:21 BTC S 0.05 @59,300\nThu 09:05 ETH B 1.2 @3,012.5"
        );
        assert_eq!(
            m.html(),
            "📊 <b>PnL summary, 14:30</b>\n\
             <blockquote><code>24h        +$1,235</code>\n<code>30D        -$4,102</code>\n<code>All-time  +$18,870</code></blockquote>\n\
             No open positions.\n\
             <b>Last trades</b>\n\
             <blockquote><code>14:21     BTC S 0.05 @59,300</code>\n<code>Thu 09:05 ETH B  1.2 @3,012.5</code></blockquote>"
        );
    }

    #[test]
    fn a_position_without_a_day_old_price_reads_n_a_and_drops_the_reconciliation() {
        let pnl = by_key(&[("BTC", "912")]);
        let t = text("14:30", &one(windows("1235", "0", "0")), &[position("BTC", "1"), position("ETH", "-1")], &pnl, &[]);
        assert!(t.contains("ETH short n/a"), "{t}");
        assert!(!t.contains("Closed / other"), "{t}");
    }

    #[test]
    fn no_day_figure_drops_the_reconciliation() {
        let pnl = by_key(&[("BTC", "912")]);
        let w = Windows {
            day: None,
            ..windows("0", "1", "2")
        };
        let t = text("14:30", &one(w), &[position("BTC", "1")], &pnl, &[]);
        assert!(t.contains("24h n/a") && !t.contains("Closed / other"), "{t}");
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
        let derive = (AccountRef::new("derive-xyz", "owner_s3"), w);
        let t = text("14:30", std::slice::from_ref(&derive), &[], &HashMap::new(), &[]);
        assert!(t.starts_with("PnL summary, 14:30\nowner_s3, value change:\n24h +$450\n"), "{t}");
        // A subaccount newer than the window has none for it.
        let young = Windows::value_changes(&[point("3600", now - 60_000, None, Some("9450"))], now);
        assert_eq!((young.day, young.month, young.all_time), (None, None, Some(Decimal::ZERO)));
        // Nor does a window holding no point: nothing was recorded in it.
        let stale = Windows::value_changes(&[point("3600", now - 35 * DAY_MS, None, Some("8000")), point("3600", now - 3 * DAY_MS, None, Some("9000"))], now);
        assert_eq!((stale.day, stale.month), (None, Some(d("1000"))));
    }

    #[test]
    fn several_accounts_each_have_their_windows_and_reconciliation() {
        let derive = AccountRef::new("derive-xyz", "owner_s3");
        let mut eth = position("ETH-PERP", "1");
        eth.account = derive.clone();
        let mut dw = windows("450", "1450", "1450");
        dw.value_change = true;
        let t = text(
            "14:30",
            &[(main(), windows("1235", "-4102", "18870")), (derive, dw)],
            &[position("BTC", "0.5"), eth],
            &by_key(&[("BTC", "912")]),
            &[],
        );
        assert_eq!(
            t,
            "PnL summary, 14:30\nmain:\n24h +$1,235\n30D -$4,102\nAll-time +$18,870\n\
             owner_s3, value change:\n24h +$450\n30D +$1,450\nAll-time +$1,450\n\
             Open positions:\nmain BTC long +$912\nowner_s3 ETH-PERP long n/a\nmain closed / other +$323"
        );
    }
}
