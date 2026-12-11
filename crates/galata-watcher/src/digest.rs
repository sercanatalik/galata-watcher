//! The daily digest: a report whose arrival says the watcher is alive.
//!
//! The lane asks every few minutes; a digest is due once the configured
//! local time has passed on a local date without one. It lists each open
//! position with its PNL over the last 24 hours, whether it has a stop-loss
//! and a take-profit, and its distance to liquidation, then the armed levels and the alerts since the
//! last digest, with how many were not delivered.
//!
//! Positions and resting orders are each watched account's newest, from
//! galata-markets; when they span more than one account, each position is
//! named with its account. It keeps its own `digest.json`, so it never writes
//! the check's state.

use std::collections::{BTreeSet, HashMap};
use std::io;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::alert::{Alert, Kind};
use crate::check::{self, CheckError};
use crate::config::Config;
use crate::daypnl::{self, day_pnl, usd};
use crate::files::{self, Paths};
use crate::message::{Align, Message, bold, text as words};
use crate::names;
use crate::source::{self, OpenOrder, Position};
use crate::state::State;
use crate::stream::{self, Trigger};

/// When the last digest went, by `digest.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sent {
    pub last_ms: Option<u64>,
    /// The local date it was for: `2026-11-19`.
    pub last_date: Option<String>,
}

/// One delivery outcome, as galata-notify appends it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Delivery {
    pub alert_id: String,
    pub delivered: bool,
    pub at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Composed while the lane was silent: neither delivered nor not
    /// delivered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
}

#[derive(Debug)]
pub struct Outcome {
    pub alert: Alert,
    pub sent: Sent,
}

/// The local date a digest is due for at `now_ms`, if one is due.
pub fn due(config: &Config, sent: &Sent, now_ms: u64) -> Option<String> {
    let tz = TimeZone::get(&config.digest.zone).ok()?;
    let local = Timestamp::from_millisecond(now_ms as i64).ok()?.to_zoned_datetime(tz);
    let date = local.date().to_string();
    let (h, m) = config.digest.hour_minute();
    let reached = (local.hour(), local.minute()) >= (h, m);
    (reached && sent.last_date.as_deref() != Some(date.as_str())).then_some(date)
}

struct Covered {
    stop: bool,
    take_profit: bool,
}

/// Which positions a resting stop-loss or take-profit covers, by
/// [`daypnl::key`].
fn coverage(orders: &[OpenOrder]) -> HashMap<String, Covered> {
    let mut out: HashMap<String, Covered> = HashMap::new();
    for o in orders {
        let c = out
            .entry(format!("{}/{}", o.account.path(), o.market))
            .or_insert(Covered { stop: false, take_profit: false });
        match o.trigger {
            Trigger::StopLoss => c.stop = true,
            Trigger::TakeProfit => c.take_profit = true,
            _ => {}
        }
    }
    out
}

/// How a position is named in a table: its market, named compactly as the
/// PnL summary names it among these positions ([`names::names`]: `ETH` for
/// `ETH-PERP`, `ETH 1600P` for an option), and its account's alias when the
/// positions span more than one account.
pub fn label(p: &Position, positions: &[Position], display: &names::Display) -> String {
    let names = names::names(positions.iter().map(|q| q.market.as_str()));
    let market = &names[&p.market];
    let accounts: BTreeSet<&str> = positions.iter().map(|q| q.account.alias.as_str()).collect();
    if accounts.len() > 1 { format!("{} {market}", display.of(&p.account)) } else { market.clone() }
}

/// A distance in percent, rounded: whole percent from 10% up, one decimal below.
fn pct(d: Decimal) -> String {
    let dp = if d >= Decimal::TEN { 0 } else { 1 };
    format!("{}%", d.round_dp(dp).normalize())
}

/// The digest. `pnl` is each position's 24-hour PNL by [`daypnl::key`]; a
/// position missing from it reads `n/a`.
///
/// Positions are a table: market, side, dollar risk (`Δ`,
/// [`daypnl::delta_usd`]), 24-hour PnL, whether a stop-loss and a
/// take-profit rest (`✓` or `✗`), and the distance to liquidation.
/// Positions without a stop-loss are then named again on a line of their own.
/// An option's `Δ` needs its underlying's price, which [`message_with`] is
/// given and this is not.
pub fn message(
    date: &str,
    positions: &[Position],
    pnl: &HashMap<String, Decimal>,
    orders: &[OpenOrder],
    armed: usize,
    alerts: usize,
    undelivered: usize,
) -> Message {
    message_with(date, positions, pnl, orders, armed, alerts, undelivered, &HashMap::new())
}

/// [`message`], with options' underlyings' prices, by underlying (`ETH`),
/// for their `Δ`.
#[allow(clippy::too_many_arguments)]
pub fn message_with(
    date: &str,
    positions: &[Position],
    pnl: &HashMap<String, Decimal>,
    orders: &[OpenOrder],
    armed: usize,
    alerts: usize,
    undelivered: usize,
    underlying_marks: &HashMap<String, Decimal>,
) -> Message {
    message_named(date, positions, pnl, orders, armed, alerts, undelivered, underlying_marks, &names::Display::default())
}

/// [`message_with`], naming each account as `display` says: by its venue
/// label where it has one (`show-venue-account-labels`).
#[allow(clippy::too_many_arguments)]
pub fn message_named(
    date: &str,
    positions: &[Position],
    pnl: &HashMap<String, Decimal>,
    orders: &[OpenOrder],
    armed: usize,
    alerts: usize,
    undelivered: usize,
    underlying_marks: &HashMap<String, Decimal>,
    display: &names::Display,
) -> Message {
    let cover = coverage(orders);
    let mark = |yes: bool| if yes { "✓" } else { "✗" }.to_string();
    let mut m = Message::new().icon("🗓").line(vec![bold(format!("Daily digest, {date}"))]);
    if positions.is_empty() {
        m = m.line(vec![words("No open positions.")]);
    } else {
        // As the PnL summary lays them out: under each account's name, in
        // the order held, with no long/short column (Δ's sign says it),
        // one space apart so a phone wraps fewer rows.
        let names = names::names(positions.iter().map(|p| p.market.as_str()));
        let mut accounts: Vec<&crate::client::AccountRef> = Vec::new();
        for p in positions {
            if !accounts.contains(&&p.account) {
                accounts.push(&p.account);
            }
        }
        let mut rows = vec![vec![String::new(), "Δ".into(), "24h".into(), "SL".into(), "TP".into(), "Liq".into()]];
        for account in accounts {
            rows.push(vec![display.of(account).to_string()]);
            for p in positions.iter().filter(|p| &p.account == account) {
                let c = cover.get(&daypnl::key(p));
                rows.push(vec![
                    format!(" {}", names[&p.market]),
                    daypnl::delta_usd(p, underlying_marks).map_or("n/a".into(), daypnl::usd_short),
                    pnl.get(&daypnl::key(p)).map_or("n/a".into(), |d| usd(*d)),
                    mark(c.is_some_and(|c| c.stop)),
                    mark(c.is_some_and(|c| c.take_profit)),
                    daypnl::liquidation_distance(p, underlying_marks).map_or("–".into(), pct),
                ]);
            }
        }
        m = m.heading("Open positions").table_spaced(
            rows,
            &[Align::Left, Align::Right, Align::Right, Align::Left, Align::Left, Align::Right],
            1,
        );
        let unstopped: Vec<String> = positions
            .iter()
            .filter(|p| !cover.get(&daypnl::key(p)).is_some_and(|c| c.stop))
            .map(|p| label(p, positions, display))
            .collect();
        if !unstopped.is_empty() {
            m = m.line(vec![words("⚠️ "), bold(format!("No stop-loss: {}", unstopped.join(", ")))]);
        }
    }
    m = m.line(vec![words(format!("Armed call levels: {armed}"))]);
    if undelivered > 0 {
        m.line(vec![
            words(format!("Alerts since the last digest: {alerts} (")),
            bold(format!("{undelivered} not delivered")),
            words(")"),
        ])
    } else {
        m.line(vec![words(format!("Alerts since the last digest: {alerts}"))])
    }
}

/// The digest's plain text; see [`message`].
pub fn text(
    date: &str,
    positions: &[Position],
    pnl: &HashMap<String, Decimal>,
    orders: &[OpenOrder],
    armed: usize,
    alerts: usize,
    undelivered: usize,
) -> String {
    message(date, positions, pnl, orders, armed, alerts, undelivered).plain()
}

/// Alerts detected after `since_ms` (digests and PnL summaries excluded), and how many of
/// those have no successful delivery. One held by a silent lane is not counted as undelivered.
pub fn counts(paths: &Paths, since_ms: u64) -> io::Result<(usize, usize)> {
    let alerts: Vec<Alert> = files::read_lines(&paths.alerts())?;
    let delivered: BTreeSet<String> = files::read_lines::<Delivery>(&paths.deliveries())?
        .into_iter()
        .filter(|d| d.delivered || d.held)
        .map(|d| d.alert_id)
        .collect();
    let recent: Vec<&Alert> = alerts
        .iter()
        .filter(|a| !matches!(a.kind, Kind::Digest | Kind::PnlSummary | Kind::OptionsDigest) && a.detected_ms > since_ms)
        .collect();
    let undelivered = recent.iter().filter(|a| !delivered.contains(&a.id)).count();
    Ok((recent.len(), undelivered))
}

/// The digest, if one is due. Saves nothing; see [`commit`].
pub async fn run(galata: &check::Markets, paths: &Paths, now_ms: u64) -> Result<Option<Outcome>, CheckError> {
    let config = check::load_config(paths)?;
    let sent: Sent = files::read_json(&paths.digest())?.unwrap_or_default();
    let Some(date) = due(&config, &sent, now_ms) else {
        return Ok(None);
    };
    let state = State::load(&paths.state())?;
    let client = &galata.client()?;
    let (accounts, display) = stream::watched_named(&config, client).await?;
    // Hyperliquid rows carry no mark: take it from market prices.
    let positions = source::with_marks(client, source::positions(client, &accounts).await?, now_ms).await?;
    let orders = source::open_orders(client, &accounts).await?;
    let pnl = day_pnl(client, &positions, now_ms).await?;
    let underlying_marks = crate::pnl::underlying_marks(client, &positions, now_ms).await?;
    let armed = config.levels.iter().filter(|l| state.is_armed(l)).count();
    let since = sent.last_ms.unwrap_or(now_ms.saturating_sub(24 * 60 * 60 * 1000));
    let (alerts, undelivered) = counts(paths, since)?;
    let body = message_named(&date, &positions, &pnl, &orders, armed, alerts, undelivered, &underlying_marks, &display);
    Ok(Some(Outcome {
        alert: Alert {
            id: format!("digest-{date}"),
            kind: Kind::Digest,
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
            last_ms: Some(now_ms),
            last_date: Some(date),
        },
    }))
}

/// Record the digest as sent: the alert first, then `digest.json`.
pub fn commit(paths: &Paths, outcome: &Outcome) -> io::Result<()> {
    files::append_line(&paths.alerts(), &outcome.alert)?;
    files::write_json(&paths.digest(), &outcome.sent)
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

    fn acct() -> crate::client::AccountRef {
        crate::client::AccountRef::new("hyperliquid", "acct")
    }

    fn position(coin: &str, szi: &str, liq: Option<&str>) -> Position {
        Position {
            account: acct(),
            market: coin.into(),
            size: szi.parse().unwrap(),
            mark: Some(Decimal::ONE_HUNDRED),
            liquidation: liq.map(|l| l.parse().unwrap()),
            delta: None,
        }
    }

    fn trigger(coin: &str, order_type: &str) -> OpenOrder {
        let row = json!({"ticker": coin, "dex": null, "order_type": order_type, "is_trigger": true});
        OpenOrder {
            account: acct(),
            market: coin.into(),
            trigger: Trigger::of(row.as_object().unwrap()),
        }
    }

    fn btc_pnl() -> HashMap<String, Decimal> {
        HashMap::from([("hyperliquid/acct/BTC".to_string(), Decimal::new(123456, 2))])
    }

    #[test]
    fn a_digest_is_due_once_a_day_after_its_local_time() {
        let c = cfg("Europe/Istanbul"); // UTC+3
        let none = Sent::default();
        assert_eq!(due(&c, &none, ms("2026-11-19T03:59:00Z")), None, "06:59 local");
        assert_eq!(due(&c, &none, ms("2026-11-19T04:00:00Z")).as_deref(), Some("2026-11-19"));
        let sent = Sent {
            last_ms: Some(0),
            last_date: Some("2026-11-19".into()),
        };
        assert_eq!(due(&c, &sent, ms("2026-11-19T15:00:00Z")), None, "already sent today");
        assert_eq!(due(&c, &sent, ms("2026-11-20T04:05:00Z")).as_deref(), Some("2026-11-20"));
    }

    #[test]
    fn a_position_without_a_stop_is_marked() {
        let pnl = btc_pnl();
        let t = text(
            "2026-11-19",
            &[position("BTC", "1", Some("80")), position("ETH", "-1", Some("120"))],
            &pnl,
            &[trigger("BTC", "Stop Market")],
            2,
            3,
            1,
        );
        assert_eq!(
            t,
            "Daily digest, 2026-11-19\n\
             Open positions:\n\
             Δ 24h SL TP Liq\n\
             acct\n BTC +$100 +$1,235 ✓ ✗ 20%\n ETH -$100 n/a ✗ ✗ 20%\n\
             ⚠️ No stop-loss: ETH\n\
             Armed call levels: 2\n\
             Alerts since the last digest: 3 (1 not delivered)"
        );
    }

    #[test]
    fn the_digest_is_a_table_in_telegram() {
        let pnl = btc_pnl();
        let m = message(
            "2026-11-19",
            &[position("BTC", "1", Some("80")), position("ETH", "-1", Some("120"))],
            &pnl,
            &[trigger("BTC", "Stop Market")],
            2,
            3,
            0,
        );
        assert_eq!(
            m.html(),
            "🗓 <b>Daily digest, 2026-11-19</b>\n\
             <b>Open positions</b>\n\
             <blockquote><code>         Δ     24h SL TP Liq</code>\n\
             <code>acct</code>\n\
             <code> BTC +$100 +$1,235 ✓  ✗  20%</code>\n\
             <code> ETH -$100     n/a ✗  ✗  20%</code></blockquote>\n\
             ⚠️ <b>No stop-loss: ETH</b>\n\
             Armed call levels: 2\n\
             Alerts since the last digest: 3"
        );
    }

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn distances_are_rounded() {
        assert_eq!(pct(d("54.73")), "55%");
        assert_eq!(pct(d("4.26")), "4.3%");
    }

    #[test]
    fn an_options_dollar_risk_is_delta_adjusted_against_its_underlying() {
        // Short 15 puts with a -0.40 delta, ETH at 2,000: long delta.
        let put = Position { delta: Some(d("-0.40")), ..position("ETH-20270129-1600-P", "-15", None) };
        let eth = HashMap::from([("ETH".to_string(), d("2000"))]);
        let t = message_with("2026-11-19", std::slice::from_ref(&put), &HashMap::new(), &[], 0, 0, 0, &eth).plain();
        assert!(t.contains("\n ETH 1600P +$12.0k n/a"), "an option named compactly, no side: {t}");
        // Without its underlying's price, its Δ is n/a.
        let t = text("2026-11-19", std::slice::from_ref(&put), &HashMap::new(), &[], 0, 0, 0);
        assert!(t.contains("\n ETH 1600P n/a n/a"), "{t}");
        // Its distance to liquidation is from ETH's price, in whose terms
        // Derive states it: 2,000 to a 1,500 liquidation is 25%.
        let held = Position { liquidation: Some(d("1500")), ..put.clone() };
        let t = message_with("2026-11-19", std::slice::from_ref(&held), &HashMap::new(), &[], 0, 0, 0, &eth).plain();
        assert!(t.contains("\n ETH 1600P +$12.0k n/a ✗ ✗ 25%"), "{t}");
        // Two expiries of one strike: the day tells them apart.
        let other = Position { market: "ETH-20270226-1600-P".into(), ..put.clone() };
        let t = text("2026-11-19", &[put, other], &HashMap::new(), &[], 0, 0, 0);
        assert!(t.contains("\n ETH 1600P 29 ") && t.contains("\n ETH 1600P 26 "), "{t}");
        assert!(t.contains("No stop-loss: ETH 1600P 29, ETH 1600P 26"), "{t}");
    }

    #[test]
    fn a_labelled_account_heads_its_group_and_names_its_unstopped_positions() {
        let s3 = crate::client::AccountRef::new("derive-xyz", "purse_s3");
        let listed = [crate::client::Listed { venue: s3.venue.clone(), alias: s3.alias.clone(), name: Some("hedge book".into()), kinds: Default::default() }];
        let display = names::Display::from_listing(&listed);
        let eth = Position { account: s3, ..position("ETH-PERP", "2", None) };
        let t = message_named("2026-11-19", &[position("BTC", "1", Some("80")), eth], &btc_pnl(), &[trigger("BTC", "Stop Market")], 0, 0, 0, &HashMap::new(), &display).plain();
        assert!(t.contains("\nhedge book\n ETH +$200 "), "{t}");
        assert!(t.contains("\nacct\n BTC "), "{t}");
        assert!(t.contains("No stop-loss: hedge book ETH"), "{t}");
        assert!(!t.contains("purse_s3"), "{t}");
    }

    #[test]
    fn positions_are_grouped_under_their_accounts() {
        let mut eth = position("ETH-PERP", "2", None);
        eth.account = crate::client::AccountRef::new("derive-xyz", "purse_s3");
        let mut sol = position("SOL", "-3", None);
        sol.account = eth.account.clone();
        let t = text("2026-11-19", &[position("BTC", "1", Some("80")), eth, sol], &btc_pnl(), &[trigger("BTC", "Stop Market")], 0, 0, 0);
        assert!(
            t.contains("Δ 24h SL TP Liq\nacct\n BTC +$100 +$1,235 ✓ ✗ 20%\npurse_s3\n ETH +$200 n/a ✗ ✗ –\n SOL -$300 n/a ✗ ✗ –\n"),
            "each account's positions under its name, a perpetual named by its underlying: {t}"
        );
        assert!(t.contains("No stop-loss: purse_s3 ETH, purse_s3 SOL"), "named with their accounts on their own line: {t}");
    }

    #[test]
    fn no_positions_still_makes_a_digest() {
        let t = text("2026-11-19", &[], &HashMap::new(), &[], 0, 0, 0);
        assert!(t.contains("No open positions."));
    }

    #[test]
    fn counts_exclude_digests_and_summaries_and_read_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let mk = |id: &str, kind: Kind, at: u64| Alert {
            id: id.into(),
            kind,
            market: "BTC".into(),
            side: None,
            size: None,
            price: None,
            event_ms: at,
            detected_ms: at,
            late: false,
            text: String::new(),
            html: None,
            account: None,
            standing: None,
        };
        for a in [mk("old", Kind::StopLoss, 5), mk("a", Kind::StopLoss, 20), mk("b", Kind::Level, 30), mk("digest-x", Kind::Digest, 40), mk("pnl-x", Kind::PnlSummary, 50), mk("options-x", Kind::OptionsDigest, 60)] {
            files::append_line(&paths.alerts(), &a).unwrap();
        }
        files::append_line(&paths.deliveries(), &Delivery { alert_id: "a".into(), delivered: true, at_ms: 21, error: None, held: false }).unwrap();
        files::append_line(&paths.deliveries(), &Delivery { alert_id: "b".into(), delivered: false, at_ms: 31, error: Some("x".into()), held: false }).unwrap();
        assert_eq!(counts(&paths, 10).unwrap(), (2, 1));
    }

    #[test]
    fn a_held_alert_is_not_counted_undelivered() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let alert = Alert {
            id: "h".into(),
            kind: Kind::StopLoss,
            market: "BTC".into(),
            side: None,
            size: None,
            price: None,
            event_ms: 20,
            detected_ms: 20,
            late: false,
            text: String::new(),
            html: None,
            account: None,
            standing: None,
        };
        files::append_line(&paths.alerts(), &alert).unwrap();
        files::append_line(&paths.deliveries(), &Delivery { alert_id: "h".into(), delivered: false, at_ms: 21, error: None, held: true }).unwrap();
        assert_eq!(counts(&paths, 10).unwrap(), (1, 0));
    }
}
