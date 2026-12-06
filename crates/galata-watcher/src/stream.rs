//! Alerts from galata-markets' account stream (`move-watcher-onto-markets`,
//! design D1 to D3), decided without a network: [`StreamState::handle`] takes
//! one event's rows, [`StreamState::tick`] what time alone settles.
//!
//! - **A fill is classified by its order's update** (D2), which the fill's
//!   order id names: a trigger order whose type is a take-profit or a stop is
//!   alerted; an ordinary order's fill is not. Hyperliquid words the type
//!   (`Stop Market`, `Take Profit Limit`); Derive states a `trigger_type`
//!   (`stoploss`, `takeprofit`).
//! - **An order's fills are one alert.** They are held until the order says it
//!   is filled and they account for all of it, or until [`COMBINE_MS`] pass
//!   without another, so fills of one order arriving within ten seconds of
//!   each other are combined.
//! - **A fill whose order no update has named** waits [`HOLD_MS`] for one,
//!   then is alerted unclassified rather than dropped.
//! - **A liquidation** (D3, D9) is a fill marked `liquidated`, alerted per
//!   account and market, or a Derive subaccount's margin stated
//!   `under_liquidation`, alerted once until it is no longer stated so.
//! - **A recorded liquidation** (`capture-liquidations-and-transfers`) is the
//!   ledger's own row of one, alerted once by its identity: each taking of a
//!   Derive subaccount, which no fill and often no flag states, and an
//!   auction's opening unless the subaccount is already alerted as under
//!   liquidation. Hyperliquid's names its fills, and is dropped where those
//!   fills are alerted. One whose venue time precedes the watcher's first
//!   start with this behaviour is history, and raises nothing.
//! - **Near liquidation** (D3) of a Derive subaccount is its net maintenance
//!   margin within the configured share of its value, rate-limited as
//!   [`nearliq::due`] says. A Hyperliquid position's is the minute check's
//!   (`check`, `hyperliquid-marks-from-market-prices`): its row carries no
//!   mark, and a position event comes only when the position changes, not
//!   when the price moves.
//!
//! The state is kept in `stream.json` with the last event it handled, so a
//! restart resumes after that event, and anything held is held across it.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::alert::{self, AlgoBook, AlgoLastTrade, AlgoPosition, Alert, Kind, LATE_MS, Side, StandingKey};
use crate::client::{self, AccountRef, LiveEvent, Row};
use crate::config::Config;
use crate::files;
use crate::nearliq::{self, NearSent};

/// An order's fills arriving within this of each other are one alert.
pub const COMBINE_MS: u64 = 10_000;
/// A liquidation's fills arrive together; they are held this long for the
/// rest of them.
pub const LIQUIDATION_MS: u64 = 2_000;
/// How long a fill waits for its order's update before it is alerted
/// unclassified.
pub const HOLD_MS: u64 = 10 * 60 * 1000;
/// How long an order's update is remembered: a stop rests for days before it
/// fills, and its fill's own update comes with the fill.
pub const ORDER_MEMORY_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// How long a handled fill is remembered, so history read again after a
/// restart does not alert it twice.
pub const FILL_MEMORY_MS: u64 = 2 * 24 * 60 * 60 * 1000;
/// How long a recorded liquidation, and the fills a liquidation alert
/// covered, are remembered: longer than the longest history galata-markets
/// answers, so one read again is never alerted again.
pub const LIQUIDATION_MEMORY_MS: u64 = 35 * 24 * 60 * 60 * 1000;

/// The kinds the stream follows. Derive's subaccount margin is the state its
/// near-liquidation is read from; Hyperliquid's positions are not followed,
/// since the minute check judges them against their markets' marks.
///
/// `liquidations` is the ledger's record of each one. A galata-markets that
/// predates the kind refuses a stream naming it, so the ledger and
/// galata-markets are deployed before a watcher that follows it.
pub const KINDS: [&str; 4] = ["fills", "order_updates", "margin_state", "liquidations"];

/// The alert kind for a fill of a Hyperliquid trigger order of this type:
/// a type starting `Take Profit` is a take-profit, any other containing
/// `Stop` (`Trailing Stop Market` among them) a stop-loss, and any other is
/// reported unclassified rather than dropped.
pub fn trigger_kind(order_type: &str) -> Kind {
    if order_type.starts_with("Take Profit") {
        Kind::TakeProfit
    } else if order_type.contains("Stop") {
        Kind::StopLoss
    } else {
        Kind::TriggerUnclassified
    }
}

/// What an order is, as far as alerts care.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Ordinary,
    TakeProfit,
    StopLoss,
    Unclassified,
}

impl Trigger {
    /// From an order update's row. Derive states a trigger type apart from
    /// the order type; Hyperliquid's order type is the trigger's.
    pub fn of(row: &Row) -> Trigger {
        if let Some(t) = client::text(row, "trigger_type").map(str::to_ascii_lowercase) {
            return if t.contains("take") {
                Trigger::TakeProfit
            } else if t.contains("stop") {
                Trigger::StopLoss
            } else {
                Trigger::Unclassified
            };
        }
        // Hyperliquid's type names the trigger whatever `is_trigger` says: a
        // stop that has triggered is stated filled with `is_trigger` false
        // (measured in Hyperliquid's recorded order history).
        let order_type = client::text(row, "order_type").unwrap_or("");
        if order_type.starts_with("Take Profit") || order_type.contains("Stop") {
            return Trigger::from_kind(trigger_kind(order_type));
        }
        match client::flag(row, "is_trigger") {
            Some(true) => Trigger::Unclassified,
            _ => Trigger::Ordinary,
        }
    }

    /// What an order is, from what it was and its newest update: an order
    /// once stated a trigger stays one.
    fn merged(self, before: Option<Trigger>) -> Trigger {
        match (self, before) {
            (Trigger::Ordinary, Some(earlier)) => earlier,
            (now, _) => now,
        }
    }

    fn from_kind(kind: Kind) -> Trigger {
        match kind {
            Kind::TakeProfit => Trigger::TakeProfit,
            Kind::StopLoss => Trigger::StopLoss,
            _ => Trigger::Unclassified,
        }
    }

    fn kind(self) -> Option<Kind> {
        match self {
            Trigger::Ordinary => None,
            Trigger::TakeProfit => Some(Kind::TakeProfit),
            Trigger::StopLoss => Some(Kind::StopLoss),
            Trigger::Unclassified => Some(Kind::TriggerUnclassified),
        }
    }
}

/// An order as its newest update stated it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderSeen {
    pub trigger: Trigger,
    #[serde(default, with = "opt_dec")]
    pub size: Option<Decimal>,
    #[serde(default, with = "opt_dec")]
    pub remaining: Option<Decimal>,
    /// When the update was handled.
    pub seen_ms: u64,
    /// The venue's time for the change it states: an older update handled
    /// later does not replace a newer one.
    #[serde(default)]
    pub at_ms: u64,
    /// How far along its life the status is, which orders two updates of
    /// one time: Hyperliquid states a stop triggered and filled at the same
    /// millisecond.
    #[serde(default)]
    pub stage: u8,
    /// The algo number its client id carries, on a real account an algo
    /// trades on (`algo-client-ids`); `None` for anyone else's order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algo: Option<u16>,
}

/// `open` before `triggered` before anything final (`filled`, `canceled`…).
fn stage(status: Option<&str>) -> u8 {
    match status.map(str::to_ascii_lowercase).as_deref() {
        None | Some("open" | "untriggered" | "resting" | "new") => 0,
        Some("triggered") => 1,
        Some(_) => 2,
    }
}

impl OrderSeen {
    /// The whole order has filled and `filled` accounts for all of it.
    fn accounted_by(&self, filled: Decimal) -> bool {
        match (self.size, self.remaining) {
            (Some(size), Some(remaining)) => size > Decimal::ZERO && remaining.is_zero() && filled >= size,
            _ => false,
        }
    }
}

/// Fills not yet alerted: one order's, or one market's liquidation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Held {
    pub account: AccountRef,
    /// The order id, or `None` for a liquidation.
    pub order_id: Option<String>,
    pub market: String,
    pub side: Side,
    /// Whether the position the fills closed or reduced was long.
    pub long: bool,
    #[serde(with = "rust_decimal::serde::str")]
    pub size: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub notional: Decimal,
    /// The newest fill's venue time.
    pub event_ms: u64,
    /// The first fill's trade id: a stable part of the alert's id.
    pub first_trade_id: String,
    /// When the first and newest fills were handled.
    pub first_handled_ms: u64,
    pub last_handled_ms: u64,
    /// The position before the first fill, where the fill states it: an
    /// algo's message says where the order left it (`add-algo-trade-alerts`).
    #[serde(default, with = "rust_decimal::serde::str_option", skip_serializing_if = "Option::is_none")]
    pub start_position: Option<Decimal>,
    /// The venue the instrument trades on, where the fill states it: a paper
    /// account's do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrument_venue: Option<String>,
    /// Every fill's trade id: what a recorded liquidation naming them is
    /// matched by.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trade_ids: Vec<String>,
}

impl Held {
    fn price(&self) -> Decimal {
        if self.size.is_zero() {
            Decimal::ZERO
        } else {
            (self.notional / self.size).round_dp(8).normalize()
        }
    }
}

/// What the stream remembers, in `stream.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StreamState {
    /// The account stream position of the last event handled: the stream is
    /// resumed after it.
    pub last_id: Option<u64>,
    /// When galata-markets received that event: history is read from here
    /// after downtime.
    pub last_event_ms: Option<u64>,
    /// Orders by `venue/alias/order_id`.
    #[serde(default)]
    pub orders: BTreeMap<String, OrderSeen>,
    /// Fills held, by `venue/alias/order_id` or `liq/venue/alias/market`.
    #[serde(default)]
    pub held: BTreeMap<String, Held>,
    /// Fills handled, by `venue/alias/order_id/trade_id`, with their time.
    #[serde(default)]
    pub fills: BTreeMap<String, u64>,
    /// Derive subaccounts stated under liquidation and alerted, by
    /// `venue/alias`.
    #[serde(default)]
    pub under_liquidation: BTreeSet<String>,
    /// The last near-liquidation alert per Derive subaccount (`venue/alias`).
    /// An entry by `venue/alias/market` is from before Hyperliquid positions
    /// moved to the minute check, and is inert.
    #[serde(default)]
    pub near: BTreeMap<String, NearSent>,
    /// Recorded liquidations handled, by `venue/alias/phase/id`, with when.
    #[serde(default)]
    pub liquidations: BTreeMap<String, u64>,
    /// Fills a liquidation alert covered, by `venue/alias/trade_id`, with
    /// when: a recorded liquidation naming only these says nothing new.
    #[serde(default)]
    pub liquidation_trades: BTreeMap<String, u64>,
    /// When the watcher first ran following recorded liquidations. One whose
    /// venue time is not after it is the record's history, backfilled when
    /// the ledger first read it, and is not alerted.
    #[serde(default)]
    pub liquidations_from_ms: Option<u64>,
    /// How each account is named in an alert, from the latest account
    /// listing (`show-venue-account-labels`). Not saved: asked again with
    /// the accounts every minute.
    #[serde(skip)]
    pub display: crate::names::Display,
    /// Each algo's paper account (`venue/alias`) and the algo's name, from
    /// the registry (`add-algo-trade-alerts`). Asked again every minute.
    /// An algo on a real account is not here: that account is shared, and
    /// its orders are told apart by [`StreamState::algo_numbers`].
    #[serde(skip)]
    pub algos: BTreeMap<String, String>,
    /// Each real-account algo's number and name: an order whose client id
    /// carries the number is that algo's trade (`algo-client-ids`).
    #[serde(skip)]
    pub algo_numbers: BTreeMap<u16, String>,
    /// Each algo's enabled flag as last read: `None` before the first read
    /// since the watcher started, which announces nothing.
    #[serde(skip)]
    pub algo_enabled: Option<BTreeMap<String, bool>>,
    /// Each paper algo's positions and last trade, by algo name
    /// (`edit-algo-position-message`): what its standing message states.
    #[serde(default)]
    pub algo_books: BTreeMap<String, AlgoBook>,
    /// The last standing message's number: each one made is numbered after
    /// it, so the sender never lets an older replace a newer.
    #[serde(default)]
    pub standing_seq: u64,
}

impl StreamState {
    pub fn load(path: &Path) -> io::Result<Self> {
        Ok(files::read_json(path)?.unwrap_or_default())
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        files::write_json(path, self)
    }

    /// One event off the live stream. An event at or before the last one
    /// handled is not handled again.
    pub fn handle_event(&mut self, event: &LiveEvent, config: &Config, now_ms: u64) -> Vec<Alert> {
        if self.last_id.is_some_and(|last| event.id <= last) {
            return Vec::new();
        }
        let alerts = self.handle(&event.account, &event.kind, &event.rows, config, now_ms);
        self.last_id = Some(event.id);
        self.last_event_ms = Some((event.recv_micros.max(0) / 1_000) as u64);
        alerts
    }

    /// One kind's rows of one account, from the stream or from history.
    pub fn handle(&mut self, account: &AccountRef, kind: &str, rows: &[Row], config: &Config, now_ms: u64) -> Vec<Alert> {
        let mut out = Vec::new();
        self.liquidations_from_ms.get_or_insert(now_ms);
        match kind {
            "order_updates" => {
                for row in rows {
                    let Some(order_id) = client::text(row, "order_id") else { continue };
                    let key = order_key(account, order_id);
                    let (at_ms, stage) = (client::time_ms(row), stage(client::text(row, "status")));
                    let before = self.orders.get(&key).cloned();
                    let trigger = Trigger::of(row).merged(before.as_ref().map(|o| o.trigger));
                    let algo = client::text(row, "client_id")
                        .and_then(client::algo_number)
                        .or_else(|| before.as_ref().and_then(|o| o.algo));
                    let seen = match before {
                        // An older update: only what kind of order it was counts.
                        Some(newer) if (newer.at_ms, newer.stage) > (at_ms, stage) => OrderSeen { trigger, seen_ms: now_ms, algo, ..newer },
                        _ => OrderSeen {
                            trigger,
                            size: client::dec(row, "size"),
                            remaining: client::dec(row, "remaining"),
                            seen_ms: now_ms,
                            at_ms,
                            stage,
                            algo,
                        },
                    };
                    self.orders.insert(key.clone(), seen);
                    out.extend(self.settle(&key, config, now_ms, false));
                }
            }
            "fills" => {
                for row in rows {
                    if let Some(key) = self.hold_fill(account, row, now_ms) {
                        out.extend(self.settle(&key, config, now_ms, false));
                    }
                }
            }
            // An algo's paper account has no subaccount to liquidate.
            "margin_state" if !self.algos.contains_key(&account.path()) => {
                out.extend(self.subaccounts(account, rows, config, now_ms))
            }
            "liquidations" if !self.algos.contains_key(&account.path()) => out.extend(self.recorded_liquidations(account, rows, now_ms)),
            // A kind this build does not read: nothing, and nothing kept.
            _ => {}
        }
        out
    }

    /// **The registry as read now** (`add-algo-trade-alerts`, design D2 and
    /// D4): which accounts are algos', and one [`Kind::AlgoSwitch`] alert for
    /// each algo whose enabled flag changed since the last read. The first
    /// read since the watcher started only records the flags.
    pub fn take_algos(&mut self, listed: &[client::AlgoListed], now_ms: u64) -> Vec<Alert> {
        self.algos = listed.iter().filter(|a| a.on_paper()).map(|a| (a.account().path(), a.name.clone())).collect();
        self.algo_numbers = listed
            .iter()
            .filter(|a| !a.on_paper())
            .filter_map(|a| a.number.map(|n| (n, a.name.clone())))
            .collect();
        let now: BTreeMap<String, bool> = listed.iter().map(|a| (a.name.clone(), a.enabled)).collect();
        let mut out = Vec::new();
        if let Some(before) = &self.algo_enabled {
            for a in listed {
                if before.get(&a.name).is_some_and(|was| *was != a.enabled) {
                    let event_ms = (a.changed_at.max(0) / 1_000) as u64;
                    out.push(
                        Alert {
                            id: format!("algo-{}-{}", a.name, a.changed_at),
                            kind: Kind::AlgoSwitch,
                            market: String::new(),
                            side: None,
                            size: None,
                            price: None,
                            event_ms,
                            detected_ms: now_ms,
                            late: false,
                            text: String::new(),
                            html: None,
                            account: Some(a.account().path()),
                            standing: None,
                        }
                        .with_message(&alert::algo_switch_message(&a.name, a.enabled, &a.changed_by)),
                    );
                }
            }
        }
        self.algo_enabled = Some(now);
        let named: BTreeSet<&String> = self.algos.values().collect();
        self.algo_books.retain(|algo, _| named.contains(algo));
        out
    }

    /// **A paper algo's trade as its standing message**
    /// (`edit-algo-position-message`): the trade applied to the algo's book,
    /// the alert's Telegram form replaced by the book, and the alert keyed
    /// and numbered. Its plain `text`, which the history keeps, stays the
    /// trade.
    fn stand(&mut self, mut alert: Alert, held: &Held, algo: &str) -> Alert {
        let book = self.algo_books.entry(algo.to_string()).or_default();
        let signed = if held.side == Side::Buy { held.size } else { -held.size };
        let before = book.positions.get(&held.market).cloned().unwrap_or_default();
        let size = match held.start_position {
            Some(start) => Some(start + signed),
            None => before.size.map(|p| p + signed),
        }
        .map(|d| d.normalize());
        if size.is_some_and(|s| s.is_zero()) {
            book.positions.remove(&held.market);
        } else {
            let venue = held.instrument_venue.clone().or(before.venue);
            book.positions.insert(held.market.clone(), AlgoPosition { venue, size });
        }
        book.last = Some(AlgoLastTrade {
            market: held.market.clone(),
            side: held.side,
            size: held.size.normalize(),
            price: held.price(),
            event_ms: held.event_ms,
            late: alert.late,
        });
        alert.html = Some(alert::algo_standing_message(algo, book).html());
        self.standing_seq += 1;
        alert.standing = Some(StandingKey { key: format!("algo/{algo}"), seq: self.standing_seq });
        alert
    }

    /// What time settles: fills whose wait is over. Forgets orders and fills
    /// older than their memory.
    pub fn tick(&mut self, config: &Config, now_ms: u64) -> Vec<Alert> {
        self.liquidations_from_ms.get_or_insert(now_ms);
        let keys: Vec<String> = self.held.keys().cloned().collect();
        let mut out = Vec::new();
        for key in keys {
            out.extend(self.settle(&key, config, now_ms, true));
        }
        self.liquidations.retain(|_, t| now_ms.saturating_sub(*t) < LIQUIDATION_MEMORY_MS);
        self.liquidation_trades.retain(|_, t| now_ms.saturating_sub(*t) < LIQUIDATION_MEMORY_MS);
        self.orders.retain(|_, o| now_ms.saturating_sub(o.seen_ms) < ORDER_MEMORY_MS);
        self.fills.retain(|_, t| now_ms.saturating_sub(*t) < FILL_MEMORY_MS);
        out
    }

    /// Add one fill to what is held. `None` for a fill handled before.
    fn hold_fill(&mut self, account: &AccountRef, row: &Row, now_ms: u64) -> Option<String> {
        let order_id = client::text(row, "order_id")?;
        let trade_id = client::text(row, "trade_id")?;
        let (size, price) = (client::dec(row, "size")?, client::dec(row, "price")?);
        let fill_key = format!("{}/{trade_id}", order_key(account, order_id));
        let time = client::time_ms(row);
        if self.fills.contains_key(&fill_key) {
            return None;
        }
        self.fills.insert(fill_key, now_ms);
        let market = client::market(row);
        let side = if client::text(row, "side") == Some("bid") { Side::Buy } else { Side::Sell };
        let liquidated = client::flag(row, "liquidated") == Some(true);
        // A liquidation the record already raised the alert for.
        if liquidated && self.liquidation_trades.contains_key(&format!("{}/{trade_id}", account.path())) {
            return None;
        }
        let key = if liquidated {
            format!("liq/{}/{market}", account.path())
        } else {
            order_key(account, order_id)
        };
        // A fill that reduces a long sells; Hyperliquid also words it.
        let long = match client::text(row, "direction") {
            Some(d) if d.contains("Long") => true,
            Some(d) if d.contains("Short") => false,
            _ => side == Side::Sell,
        };
        let held = self.held.entry(key.clone()).or_insert_with(|| Held {
            account: account.clone(),
            order_id: (!liquidated).then(|| order_id.to_string()),
            market: market.clone(),
            side,
            long,
            size: Decimal::ZERO,
            notional: Decimal::ZERO,
            event_ms: time,
            first_trade_id: trade_id.to_string(),
            first_handled_ms: now_ms,
            last_handled_ms: now_ms,
            start_position: client::dec(row, "start_position"),
            instrument_venue: client::text(row, "instrument_venue").map(str::to_string),
            trade_ids: Vec::new(),
        });
        held.trade_ids.push(trade_id.to_string());
        held.size += size;
        held.notional += size * price;
        held.event_ms = held.event_ms.max(time);
        held.last_handled_ms = now_ms;
        Some(key)
    }

    /// Alert what is held under `key` if it is settled, or drop it if it is
    /// not worth an alert. `waited` is whether the time to wait is judged.
    fn settle(&mut self, key: &str, config: &Config, now_ms: u64, waited: bool) -> Vec<Alert> {
        let Some(held) = self.held.get(key) else { return Vec::new() };
        let quiet = now_ms.saturating_sub(held.last_handled_ms);
        let order = held.order_id.as_ref().and_then(|id| self.orders.get(&order_key(&held.account, id)));
        // An algo's paper account: every order is its trade, never a risk
        // alert (`add-algo-trade-alerts`, design D3). On a real account, an
        // order whose client id carries an algo's number is that algo's.
        let paper = self.algos.get(&held.account.path()).cloned();
        let algo = paper.clone().or_else(|| {
            order.and_then(|o| o.algo).and_then(|n| self.algo_numbers.get(&n).cloned())
        });
        if let Some(algo) = algo {
            let settled = order.is_some_and(|o| o.accounted_by(held.size)) || (waited && quiet >= COMBINE_MS);
            if !settled {
                return Vec::new();
            }
            let held = self.held.remove(key).expect("present");
            let alert = algo_trade_alert(&held, &algo, now_ms);
            // Only a paper algo's trade stands; a real account's is real
            // money and its position is the shared account's.
            return vec![if paper.is_some() { self.stand(alert, &held, &algo) } else { alert }];
        }
        let Some(order_id) = held.order_id.clone() else {
            // A liquidation: once the rest of its fills have had time to come.
            if waited && quiet >= LIQUIDATION_MS {
                let held = self.held.remove(key).expect("present");
                for trade in &held.trade_ids {
                    self.liquidation_trades.insert(format!("{}/{trade}", held.account.path()), now_ms);
                }
                let name = self.display.of(&held.account).to_string();
                return vec![liquidation_alert(&held, &name, now_ms)];
            }
            return Vec::new();
        };
        let kind = match self.orders.get(&order_key(&held.account, &order_id)) {
            Some(order) => match order.trigger.kind() {
                None => {
                    // An ordinary order: nothing to say.
                    self.held.remove(key);
                    return Vec::new();
                }
                Some(kind) if order.accounted_by(held.size) => kind,
                Some(kind) if waited && quiet >= COMBINE_MS => kind,
                Some(_) => return Vec::new(),
            },
            None if waited && now_ms.saturating_sub(held.first_handled_ms) >= HOLD_MS => Kind::FillUnclassified,
            None => return Vec::new(),
        };
        let held = self.held.remove(key).expect("present");
        if matches!(kind, Kind::TakeProfit | Kind::StopLoss) && !config.stop_alerts {
            return Vec::new();
        }
        let name = self.display.of(&held.account).to_string();
        vec![fill_alert(kind, &order_id, &held, &name, now_ms)]
    }

    fn subaccounts(&mut self, account: &AccountRef, rows: &[Row], config: &Config, now_ms: u64) -> Vec<Alert> {
        let mut out = Vec::new();
        let key = account.path();
        for row in rows {
            let event_ms = client::time_ms(row);
            match client::flag(row, "under_liquidation") {
                Some(true) if self.under_liquidation.insert(key.clone()) => {
                    let late = now_ms.saturating_sub(event_ms) > LATE_MS;
                    out.push(
                        Alert {
                            id: format!("liq-{}-{}-{event_ms}", account.venue, account.alias),
                            kind: Kind::Liquidation,
                            market: String::new(),
                            side: None,
                            size: None,
                            price: None,
                            event_ms,
                            detected_ms: now_ms,
                            late,
                            text: String::new(),
                            html: None,
                            account: Some(key.clone()),
                            standing: None,
                        }
                        .with_message(&alert::subaccount_liquidation_message(self.display.of(account), late, event_ms)),
                    );
                }
                Some(false) => {
                    self.under_liquidation.remove(&key);
                }
                _ => {}
            }
            // Under liquidation, the liquidation alert says it all.
            if self.under_liquidation.contains(&key) {
                continue;
            }
            let (Some(value), Some(maintenance)) = (client::dec(row, "value"), client::dec(row, "maintenance_margin")) else {
                continue;
            };
            if value <= Decimal::ZERO {
                continue;
            }
            let pct = maintenance / value * Decimal::ONE_HUNDRED;
            if !nearliq::due(&mut self.near, &key, pct, config.near_liquidation_pct, now_ms) {
                continue;
            }
            out.push(
                Alert {
                    id: format!("near-{}-{}-{now_ms}", account.venue, account.alias),
                    kind: Kind::NearLiquidation,
                    market: String::new(),
                    side: None,
                    size: None,
                    price: None,
                    event_ms: now_ms,
                    detected_ms: now_ms,
                    late: false,
                    text: String::new(),
                    html: None,
                    account: Some(key.clone()),
                    standing: None,
                }
                .with_message(&alert::near_subaccount_message(self.display.of(account), value, maintenance, pct)),
            );
        }
        out
    }
}

/// One recorded liquidation, from its rows: the stream's one row holds its
/// balances as lists, and history's rows are one per balance.
struct Recorded {
    phase: String,
    id: String,
    event_ms: u64,
    share: Option<Decimal>,
    /// Each instrument taken and the signed change in its position.
    positions: Vec<(String, Option<Decimal>)>,
    trade_ids: Vec<String>,
}

/// The recorded liquidations a set of rows states, in the order first met.
fn recorded(rows: &[Row]) -> Vec<Recorded> {
    let mut out: Vec<Recorded> = Vec::new();
    for row in rows {
        let (Some(phase), Some(id)) = (client::text(row, "phase"), client::text(row, "id")) else { continue };
        let at = match out.iter().position(|r| r.phase == phase && r.id == id) {
            Some(at) => at,
            None => {
                out.push(Recorded {
                    phase: phase.to_string(),
                    id: id.to_string(),
                    event_ms: client::time_ms(row),
                    share: client::dec(row, "share"),
                    positions: Vec::new(),
                    trade_ids: Vec::new(),
                });
                out.len() - 1
            }
        };
        let found = &mut out[at];
        // The stream's row: the lists as the ledger recorded them.
        for entry in row.get("positions").and_then(|v| v.as_array()).into_iter().flatten() {
            let Some(market) = entry.get("market").and_then(|m| m.as_str()) else { continue };
            let market = match entry.get("dex").and_then(|d| d.as_str()) {
                Some(dex) if !dex.is_empty() => format!("{dex}:{market}"),
                _ => market.to_string(),
            };
            let amount = entry.get("amount").and_then(|a| a.as_str()).and_then(|a| a.parse().ok());
            found.positions.push((market, amount));
        }
        // History's row: one balance, named by the projection's columns.
        if client::text(row, "entry") == Some("position") {
            found.positions.push((client::market(row), client::dec(row, "amount")));
        }
        let ids: Vec<String> = match row.get("trade_ids") {
            Some(serde_json::Value::Array(ids)) => ids.iter().filter_map(|i| i.as_str().map(str::to_string)).collect(),
            Some(serde_json::Value::String(ids)) => ids.split(',').filter(|i| !i.is_empty()).map(str::to_string).collect(),
            _ => Vec::new(),
        };
        for id in ids {
            if !found.trade_ids.contains(&id) {
                found.trade_ids.push(id);
            }
        }
    }
    out
}

impl StreamState {
    /// **The ledger's recorded liquidations**, each alerted once by its
    /// identity (`capture-liquidations-and-transfers`, design D8).
    fn recorded_liquidations(&mut self, account: &AccountRef, rows: &[Row], now_ms: u64) -> Vec<Alert> {
        let mut out = Vec::new();
        let path = account.path();
        let from = self.liquidations_from_ms.unwrap_or(now_ms);
        for found in recorded(rows) {
            let key = format!("{path}/{}/{}", found.phase, found.id);
            if self.liquidations.insert(key, now_ms).is_some() {
                continue;
            }
            // The record's history, from before the watcher followed it.
            if found.event_ms <= from {
                continue;
            }
            let late = now_ms.saturating_sub(found.event_ms) > LATE_MS;
            let name = self.display.of(account).to_string();
            let alert = |id: String, market: String, side: Option<Side>, size: Option<Decimal>| Alert {
                id,
                kind: Kind::Liquidation,
                market,
                side,
                size,
                price: None,
                event_ms: found.event_ms,
                detected_ms: now_ms,
                late,
                text: String::new(),
                html: None,
                account: Some(path.clone()),
                standing: None,
            };
            match found.phase.as_str() {
                // An auction opened: said unless the subaccount is already
                // alerted as under liquidation, and it stands for that alert
                // until a snapshot says the liquidation is over.
                "opened" => {
                    if self.under_liquidation.insert(path.clone()) {
                        out.push(
                            alert(format!("liq-{}-{}-open-{}", account.venue, account.alias, found.id), String::new(), None, None)
                                .with_message(&alert::liquidation_opened_message(&name, late, found.event_ms)),
                        );
                    }
                }
                // Carried out by fills (Hyperliquid): the fills' own alert
                // says it, where they are held for one or have raised it.
                "taken" if !found.trade_ids.is_empty() => {
                    let covered = found.trade_ids.iter().all(|trade| {
                        self.liquidation_trades.contains_key(&format!("{path}/{trade}"))
                            || self.held.values().any(|h| h.order_id.is_none() && h.account == *account && h.trade_ids.contains(trade))
                    });
                    if covered {
                        continue;
                    }
                    // Its fills, should they come after it, say nothing new.
                    for trade in &found.trade_ids {
                        self.liquidation_trades.insert(format!("{path}/{trade}"), now_ms);
                    }
                    let Some((market, amount)) = found.positions.first().cloned() else { continue };
                    // A position that fell was a long.
                    let long = amount.is_none_or(|a| a.is_sign_negative());
                    let size = amount.map(|a| a.abs().normalize());
                    out.push(
                        alert(
                            format!("liq-{}-{}-{}", account.venue, account.alias, found.id),
                            market.clone(),
                            Some(if long { Side::Sell } else { Side::Buy }),
                            size,
                        )
                        .with_message(&alert::market_liquidated_message(&name, &market, long, size.unwrap_or_default(), late, found.event_ms)),
                    );
                }
                // A share of the account taken (Derive), with no fill.
                "taken" => {
                    let instruments: Vec<String> = found.positions.iter().map(|(market, _)| market.clone()).collect();
                    out.push(
                        alert(format!("liq-{}-{}-{}", account.venue, account.alias, found.id), String::new(), None, None)
                            .with_message(&alert::liquidation_taken_message(&name, found.share, &instruments, late, found.event_ms)),
                    );
                }
                _ => {}
            }
        }
        out
    }
}

fn order_key(account: &AccountRef, order_id: &str) -> String {
    format!("{}/{order_id}", account.path())
}

/// `name` is how the account is named in the words (`names::Display`); the
/// id keeps its alias.
fn fill_alert(kind: Kind, order_id: &str, held: &Held, name: &str, now_ms: u64) -> Alert {
    let late = now_ms.saturating_sub(held.event_ms) > LATE_MS;
    let prefix = match kind {
        Kind::TakeProfit => "tp",
        Kind::StopLoss => "sl",
        Kind::TriggerUnclassified => "trigger",
        _ => "fill",
    };
    let a = &held.account;
    Alert {
        id: format!("{prefix}-{}-{}-{order_id}", a.venue, a.alias),
        kind,
        market: held.market.clone(),
        side: Some(held.side),
        size: Some(held.size.normalize()),
        price: Some(held.price()),
        event_ms: held.event_ms,
        detected_ms: now_ms,
        late,
        text: String::new(),
        html: None,
        account: Some(a.path()),
        standing: None,
    }
    .with_message(&alert::order_fill_message(kind, name, &held.market, held.side, held.size, held.price(), late, held.event_ms))
}

/// **An algo's filled order** (`add-algo-trade-alerts`, design D3): the
/// position after it is where its first fill started plus what it traded.
fn algo_trade_alert(held: &Held, algo: &str, now_ms: u64) -> Alert {
    let late = now_ms.saturating_sub(held.event_ms) > LATE_MS;
    let a = &held.account;
    let signed = if held.side == Side::Buy { held.size } else { -held.size };
    let after = held.start_position.map(|p| (p + signed).normalize());
    let order = held.order_id.clone().unwrap_or_else(|| held.first_trade_id.clone());
    Alert {
        id: format!("algo-{}-{}-{order}", a.venue, a.alias),
        kind: Kind::AlgoTrade,
        market: held.market.clone(),
        side: Some(held.side),
        size: Some(held.size.normalize()),
        price: Some(held.price()),
        event_ms: held.event_ms,
        detected_ms: now_ms,
        late,
        text: String::new(),
        html: None,
        account: Some(a.path()),
        standing: None,
    }
    .with_message(&alert::algo_trade_message(
        algo,
        &held.market,
        held.instrument_venue.as_deref(),
        held.side,
        held.size,
        held.price(),
        after,
        late,
        held.event_ms,
    ))
}

fn liquidation_alert(held: &Held, name: &str, now_ms: u64) -> Alert {
    let late = now_ms.saturating_sub(held.event_ms) > LATE_MS;
    let a = &held.account;
    Alert {
        id: format!("liq-{}-{}-{}-{}", a.venue, a.alias, held.market, held.first_trade_id),
        kind: Kind::Liquidation,
        market: held.market.clone(),
        side: Some(held.side),
        size: Some(held.size.normalize()),
        price: Some(held.price()),
        event_ms: held.event_ms,
        detected_ms: now_ms,
        late,
        text: String::new(),
        html: None,
        account: Some(a.path()),
        standing: None,
    }
    .with_message(&alert::position_liquidated_message(name, &held.market, held.long, held.size, held.price(), late, held.event_ms))
}

mod opt_dec {
    use rust_decimal::Decimal;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Decimal>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(d) => s.serialize_str(&d.normalize().to_string()),
            None => s.serialize_none(),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Decimal>, D::Error> {
        let v: Option<String> = Option::deserialize(d)?;
        Ok(v.and_then(|s| s.parse().ok()))
    }
}

// ---- what the stream follows, and what it missed ----------------------------

/// The accounts to follow: those named, or every account galata-markets
/// serves the watcher.
pub async fn watched(config: &Config, client: &client::Client) -> Result<Vec<AccountRef>, client::ClientError> {
    match &config.accounts {
        Some(named) => Ok(named.clone()),
        None => Ok(client.accounts().await?.accounts.iter().map(|a| a.account()).collect()),
    }
}

/// [`watched`], with how each account is named in a message
/// (`show-venue-account-labels`): galata-markets' listing is always asked,
/// for its names, even when the configuration names the accounts.
pub async fn watched_named(
    config: &Config,
    client: &client::Client,
) -> Result<(Vec<AccountRef>, crate::names::Display), client::ClientError> {
    let listed = client.accounts().await?.accounts;
    let display = crate::names::Display::from_listing(&listed);
    // Paper accounts are followed only as algos' (`algos`), never as the
    // owner's: they are not in the book's checks, digest or PnL summary.
    let accounts = match &config.accounts {
        Some(named) => named.clone(),
        None => listed.iter().filter(|a| a.venue != "paper").map(|a| a.account()).collect(),
    };
    Ok((accounts, display))
}

/// **The algos the registry holds** (`add-algo-trade-alerts`); none where it
/// cannot be read, as from a galata-markets that predates it.
pub async fn algos(client: &client::Client) -> Result<Vec<client::AlgoListed>, client::ClientError> {
    client.algos().await
}

/// How far before the last event handled history is read again, for an event
/// galata-markets received late.
pub const CATCH_UP_OVERLAP_MS: u64 = 5 * 60 * 1000;
/// The longest window galata-markets answers.
pub const CATCH_UP_MAX_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// **Everything since the last event handled, from galata-markets' history**
/// (`watcher-liveness`): each account's order updates, then its fills, then
/// its recorded liquidations, in time order. A fill handled before is not alerted again, and an event from
/// more than three minutes ago is alerted late. Returns the alerts and the
/// stream position the live stream continues after: never before the last
/// event handled.
///
/// Nothing is read before a first start: the stream begins at its own time
/// and reports nothing older, as the minute check always has.
pub async fn catch_up(
    state: &mut StreamState,
    client: &client::Client,
    accounts: &[AccountRef],
    config: &Config,
    now_ms: u64,
) -> Result<(Vec<Alert>, Option<u64>), client::ClientError> {
    let Some(last) = state.last_event_ms else {
        return Ok((Vec::new(), state.last_id));
    };
    let from = last.saturating_sub(CATCH_UP_OVERLAP_MS).max(now_ms.saturating_sub(CATCH_UP_MAX_MS));
    let (from_us, to_us) = ((from * 1_000) as i64, ((now_ms + 1) * 1_000) as i64);
    let mut position: Option<u64> = None;
    let mut read = Vec::new();
    for kind in ["order_updates", "fills", "liquidations"] {
        for account in accounts {
            let h = match client.history(account, kind, from_us, to_us).await {
                Ok(h) => h,
                // An account no source holds anything of yet.
                Err(client::ClientError::Refused { status: 404, .. }) => continue,
                // A galata-markets that does not serve the kind.
                Err(client::ClientError::Refused { .. }) if kind == "liquidations" => continue,
                Err(e) => return Err(e),
            };
            position = Some(position.map_or(h.position, |p| p.min(h.position)));
            read.push((account.clone(), kind, h.rows));
        }
    }
    let mut alerts = Vec::new();
    for (account, kind, mut rows) in read {
        rows.sort_by_key(client::time_ms);
        alerts.extend(state.handle(&account, kind, &rows, config, now_ms));
    }
    let after = match (state.last_id, position) {
        (Some(last), Some(p)) => Some(last.max(p)),
        (last, p) => last.or(p),
    };
    Ok((alerts, after))
}
