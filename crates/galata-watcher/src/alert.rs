//! An alert, and the words it is sent in.
//!
//! The text names the market, the event, side, size and prices, and for a
//! level the trader's own note. The digest adds each position's 24-hour PnL,
//! and the PnL summary the account's PnL over 24h, 30D and all time. Nothing
//! else reaches it: no account value, balance, address, key or token, because
//! nothing else is passed in.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::message::{Message, bold, code, italic, text};

/// An event older than this when it is found was missed while the watcher
/// was down, and says so.
pub const LATE_MS: u64 = 3 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    TakeProfit,
    StopLoss,
    /// A trigger order of a type this build does not recognise filled.
    TriggerUnclassified,
    /// A fill whose order the venue never listed.
    FillUnclassified,
    Liquidation,
    NearLiquidation,
    Level,
    Digest,
    /// The quarter-hourly PnL summary.
    PnlSummary,
    /// The eight-hourly options risk digest (`add-options-risk-digest`).
    OptionsDigest,
    /// The ten-minute market update: watched markets' prices.
    MarketUpdate,
    /// Watched markets that moved the set step from their pinned price.
    PriceMove,
    /// A service of the deployment is unwell (`add-service-health-monitoring`).
    HealthFinding,
    /// A finding alerted before is no longer in the judgement.
    HealthRecovered,
    /// The deployment's health could not be read three asks in a row.
    HealthUnreadable,
    /// It can be read again.
    HealthReadable,
    /// The three-hourly report on the Mac the deployment runs on
    /// (`add-host-status-report`).
    HostStatus,
    /// The host crossed a threshold, or is no longer being measured.
    HostFinding,
    /// A host finding alerted before no longer holds.
    HostRecovered,
    /// The host booted, and whether the deployment came back after it
    /// (`unattended-restart`).
    HostRebooted,
    /// An algo's order filled on its paper account (`add-algo-trade-alerts`).
    AlgoTrade,
    /// An algo was enabled or disabled.
    AlgoSwitch,
    /// The hourly algo book update: PnL by strategy, live and paper
    /// (`add-algo-book-update`).
    AlgoBook,
    /// An algo's position in an instrument only it trades was set to the
    /// venue's, after a hand trade there (`alert-on-algo-resync`).
    AlgoResync,
    /// A set risk limit of the book became breached
    /// (`alert-risk-limit-changes`).
    RiskLimitBreached,
    /// A set risk limit can no longer be judged: the book is not measured.
    RiskLimitUnmeasured,
    /// A set risk limit is within again.
    RiskLimitRecovered,
}

impl Kind {
    /// The event name the lane emits: `account.stop_loss`.
    pub fn event_name(self) -> String {
        let v = serde_json::to_value(self).expect("a unit enum serialises");
        format!("account.{}", v.as_str().expect("as a string"))
    }

    /// The Telegram topic a message of this kind is sent into. Fixed here,
    /// not configured, so a liquidation can never be routed somewhere muted;
    /// a new kind does not compile until it is given one.
    pub fn topic(self) -> Topic {
        match self {
            Kind::TakeProfit
            | Kind::StopLoss
            | Kind::TriggerUnclassified
            | Kind::FillUnclassified
            | Kind::Liquidation
            | Kind::NearLiquidation
            | Kind::Level
            | Kind::RiskLimitBreached
            | Kind::RiskLimitUnmeasured
            | Kind::RiskLimitRecovered => Topic::Risk,
            Kind::MarketUpdate | Kind::PriceMove => Topic::Markets,
            Kind::Digest | Kind::PnlSummary | Kind::OptionsDigest => Topic::Book,
            Kind::HealthFinding | Kind::HealthRecovered | Kind::HealthUnreadable | Kind::HealthReadable => Topic::Ops,
            Kind::HostStatus | Kind::HostFinding | Kind::HostRecovered | Kind::HostRebooted => Topic::Ops,
            Kind::AlgoTrade | Kind::AlgoSwitch | Kind::AlgoBook | Kind::AlgoResync => Topic::Algos,
        }
    }
}

/// Where in the Telegram chat a message goes: one of the forum topics the
/// configuration's `telegram_topics` names by thread id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Topic {
    /// Fills, liquidations, near liquidation, call levels: wake the trader.
    Risk,
    /// The market update and move alerts.
    Markets,
    /// The PnL summary and the daily digest.
    Book,
    /// The deployment's health, the host's, and the watcher's own.
    Ops,
    /// What the algos trade, and when one is enabled or disabled.
    Algos,
}

impl Topic {
    pub const ALL: [Topic; 5] = [Topic::Risk, Topic::Markets, Topic::Book, Topic::Ops, Topic::Algos];

    pub fn name(self) -> &'static str {
        match self {
            Topic::Risk => "risk",
            Topic::Markets => "markets",
            Topic::Book => "book",
            Topic::Ops => "ops",
            Topic::Algos => "algos",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Topic::ALL.into_iter().find(|t| t.name() == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    /// The venue's letter: `B` bid, `A` ask.
    pub fn from_venue(letter: &str) -> Self {
        if letter == "B" { Side::Buy } else { Side::Sell }
    }
    fn past(self) -> &'static str {
        match self {
            Side::Buy => "bought",
            Side::Sell => "sold",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    /// Stable for the event it describes, so a re-detected event has the
    /// same id: `tp-<oid>`, `liq-<coin>-<tid>`, `level-<id>-<generation>`.
    pub id: String,
    pub kind: Kind,
    pub market: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_dec")]
    pub size: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_dec")]
    pub price: Option<Decimal>,
    /// When it happened, milliseconds since the epoch.
    pub event_ms: u64,
    /// When the watcher found it.
    pub detected_ms: u64,
    pub late: bool,
    /// The message, final, as plain text: what the history keeps and the
    /// desk shows.
    pub text: String,
    /// The same message in Telegram's HTML, which is what is sent. Absent
    /// in alerts recorded before messages were formatted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    /// The account it is about, `venue/alias`, for an account alert from
    /// galata-markets. Never an address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// For a message that stands and is edited in place rather than posted
    /// anew (`edit-algo-position-message`): its key and its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<StandingKey>,
}

/// What makes an alert's message a standing one: the key galata-notify
/// remembers its message under, and the order in which the stream made it,
/// so an older one never replaces a newer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingKey {
    pub key: String,
    pub seq: u64,
}

impl Alert {
    /// The alert as the binaries print it for the lane: its fields and its
    /// `topic`, which the lane hands to galata-notify. The topic is not
    /// stored, since it follows from the kind.
    pub fn line(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).expect("an alert serialises");
        v["topic"] = serde_json::Value::from(self.kind.topic().name());
        v
    }

    /// Sets `text` and `html` from one message.
    pub fn with_message(mut self, m: &Message) -> Self {
        self.text = m.plain();
        self.html = Some(m.html());
        self
    }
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
        let v: Option<serde_json::Value> = Option::deserialize(d)?;
        Ok(v.and_then(|v| match v {
            serde_json::Value::String(s) => s.parse().ok(),
            serde_json::Value::Number(n) => n.to_string().parse().ok(),
            _ => None,
        }))
    }
}

/// A number as a person reads it: no trailing zeros, thousands grouped.
/// `61240.0` reads `61,240`; `0.50` reads `0.5`.
pub fn amount(d: Decimal) -> String {
    let s = d.normalize().to_string();
    let (sign, s) = s.strip_prefix('-').map_or(("", s.as_str()), |r| ("-", r));
    let (int, frac) = s.split_once('.').map_or((s, None), |(i, f)| (i, Some(f)));
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    match frac {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

/// A UTC time as `2026-11-19 03:12 UTC`.
pub fn utc(ms: u64) -> String {
    match jiff::Timestamp::from_millisecond(ms as i64) {
        Ok(t) => t.strftime("%Y-%m-%d %H:%M UTC").to_string(),
        Err(_) => format!("{ms} ms"),
    }
}

fn late_line(late: bool, event_ms: u64) -> Option<crate::message::Span> {
    late.then(|| italic(format!("[late: happened {}] ", utc(event_ms))))
}

fn with_late(late: bool, event_ms: u64, mut spans: Vec<crate::message::Span>) -> Vec<crate::message::Span> {
    if let Some(l) = late_line(late, event_ms) {
        spans.insert(0, l);
    }
    spans
}

/// A filled order: a take-profit, a stop-loss, or a fill the watcher could
/// not classify.
pub fn fill_message(kind: Kind, market: &str, side: Side, size: Decimal, price: Decimal, late: bool, event_ms: u64) -> Message {
    let (what, icon) = match kind {
        Kind::TakeProfit => ("take-profit filled", "🟢"),
        Kind::StopLoss => ("stop-loss filled", "🔴"),
        Kind::TriggerUnclassified => ("trigger fill (unclassified)", "⚪"),
        _ => ("fill (unclassified)", "⚪"),
    };
    Message::new().icon(icon).line(with_late(
        late,
        event_ms,
        vec![
            bold(format!("{market} {what}")),
            text(format!(": {} ", side.past())),
            code(amount(size)),
            text(" at "),
            code(amount(price)),
        ],
    ))
}

pub fn fill_text(kind: Kind, market: &str, side: Side, size: Decimal, price: Decimal, late: bool, event_ms: u64) -> String {
    fill_message(kind, market, side, size, price, late, event_ms).plain()
}

/// `long` when the liquidated position was long.
pub fn liquidation_message(market: &str, long: bool, size: Decimal, price: Decimal, late: bool, event_ms: u64) -> Message {
    Message::new().icon("🚨").line(with_late(
        late,
        event_ms,
        vec![
            bold(format!("{market} {} LIQUIDATED", if long { "long" } else { "short" })),
            text(": "),
            code(amount(size)),
            text(" at "),
            code(amount(price)),
        ],
    ))
}

pub fn liquidation_text(market: &str, long: bool, size: Decimal, price: Decimal, late: bool, event_ms: u64) -> String {
    liquidation_message(market, long, size, price, late, event_ms).plain()
}

pub fn near_message(market: &str, mark: Decimal, liquidation: Decimal, distance_pct: Decimal) -> Message {
    Message::new().icon("⚠️").line(vec![
        bold(format!("{market} near liquidation")),
        text(": mark "),
        code(amount(mark.round_dp(6))),
        text(", liquidation "),
        code(amount(liquidation.round_dp(6))),
        text(", "),
        bold(format!("{}% away", distance_pct.round_dp(1).normalize())),
    ])
}

pub fn near_text(market: &str, mark: Decimal, liquidation: Decimal, distance_pct: Decimal) -> String {
    near_message(market, mark, liquidation, distance_pct).plain()
}

/// A filled take-profit, stop-loss or unclassified fill of one account's
/// order: `BTC stop-loss filled on acct: sold 0.5 at 61,240`.
#[allow(clippy::too_many_arguments)]
pub fn order_fill_message(kind: Kind, account: &str, market: &str, side: Side, size: Decimal, price: Decimal, late: bool, event_ms: u64) -> Message {
    let (what, icon) = match kind {
        Kind::TakeProfit => ("take-profit filled", "🟢"),
        Kind::StopLoss => ("stop-loss filled", "🔴"),
        Kind::TriggerUnclassified => ("trigger fill (unclassified)", "⚪"),
        _ => ("fill (unclassified)", "⚪"),
    };
    Message::new().icon(icon).line(with_late(
        late,
        event_ms,
        vec![
            bold(format!("{market} {what}")),
            text(format!(" on {account}: {} ", side.past())),
            code(amount(size)),
            text(" at "),
            code(amount(price)),
        ],
    ))
}

/// **An algo's filled order** (`add-algo-trade-alerts`): `🤖 a1 bought 15.61
/// HYPE (hyperliquid) at 64.04`, and the position after it where the fills
/// state where it started.
#[allow(clippy::too_many_arguments)]
pub fn algo_trade_message(
    algo: &str,
    market: &str,
    venue: Option<&str>,
    side: Side,
    size: Decimal,
    price: Decimal,
    position_after: Option<Decimal>,
    late: bool,
    event_ms: u64,
) -> Message {
    let on = venue.map(|v| format!(" ({v})")).unwrap_or_default();
    let mut m = Message::new().icon("🤖").line(with_late(
        late,
        event_ms,
        vec![
            bold(algo.to_string()),
            text(format!(" {} ", side.past())),
            code(amount(size)),
            text(format!(" {market}{on} at ")),
            code(amount(price)),
        ],
    ));
    if let Some(p) = position_after {
        m = m.line(vec![text("position "), code(amount(p)), text(format!(" {market}"))]);
    }
    m
}

/// One paper algo's positions and last trade, as its fills state them
/// (`edit-algo-position-message`): what its standing message says. Kept in
/// the stream's saved state, so a restart keeps the whole picture.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AlgoBook {
    /// By market. A position that came to zero is removed.
    #[serde(default)]
    pub positions: BTreeMap<String, AlgoPosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<AlgoLastTrade>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AlgoPosition {
    /// The venue the instrument trades on, where the fills state it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue: Option<String>,
    /// Signed. `None`: traded, but no fill has stated where it stands.
    #[serde(default, with = "opt_dec", skip_serializing_if = "Option::is_none")]
    pub size: Option<Decimal>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlgoLastTrade {
    pub market: String,
    pub side: Side,
    #[serde(with = "rust_decimal::serde::str")]
    pub size: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub price: Decimal,
    pub event_ms: u64,
    #[serde(default)]
    pub late: bool,
}

/// At most this many markets are listed in a standing message, so it stays
/// well inside Telegram's 4,096 characters.
pub const STANDING_MARKETS: usize = 40;

/// **A paper algo's standing message** (`edit-algo-position-message`):
///
/// ```text
/// 🤖 a1
/// HYPE (hyperliquid) 15.61
/// ETH -0.5
/// last: sold 0.5 ETH at 3,400 · 2026-12-06 09:41 UTC
/// ```
///
/// or `🤖 a1 flat` above the last trade.
pub fn algo_standing_message(algo: &str, book: &AlgoBook) -> Message {
    let mut first = vec![bold(algo.to_string())];
    if book.positions.is_empty() {
        first.push(text(" flat"));
    }
    let mut m = Message::new().icon("🤖").line(first);
    for (market, p) in book.positions.iter().take(STANDING_MARKETS) {
        let on = p.venue.as_deref().map(|v| format!(" ({v})")).unwrap_or_default();
        let size = p.size.map(amount).unwrap_or_else(|| "?".to_string());
        m = m.line(vec![text(format!("{market}{on} ")), code(size)]);
    }
    if book.positions.len() > STANDING_MARKETS {
        m = m.line(vec![italic(format!("… and {} more", book.positions.len() - STANDING_MARKETS))]);
    }
    if let Some(t) = &book.last {
        m = m.line(with_late(
            t.late,
            t.event_ms,
            vec![
                text(format!("last: {} ", t.side.past())),
                code(amount(t.size)),
                text(format!(" {} at ", t.market)),
                code(amount(t.price)),
                text(format!(" · {}", utc(t.event_ms))),
            ],
        ));
    }
    m
}

/// **An algo enabled or disabled**: `🤖 a1 disabled by controlboard`.
pub fn algo_switch_message(algo: &str, enabled: bool, by: &str) -> Message {
    let (state, icon) = if enabled { ("enabled", "▶️") } else { ("disabled", "⏸️") };
    Message::new().icon(icon).line(vec![
        bold(algo.to_string()),
        text(format!(" {state}")),
        text(if by.is_empty() { String::new() } else { format!(" by {by}") }),
    ])
}

/// A position of one account liquidated: `SOL long LIQUIDATED on acct: 3 at 140`.
pub fn position_liquidated_message(account: &str, market: &str, long: bool, size: Decimal, price: Decimal, late: bool, event_ms: u64) -> Message {
    Message::new().icon("🚨").line(with_late(
        late,
        event_ms,
        vec![
            bold(format!("{market} {} LIQUIDATED", if long { "long" } else { "short" })),
            text(format!(" on {account}: ")),
            code(amount(size)),
            text(" at "),
            code(amount(price)),
        ],
    ))
}

/// A Derive subaccount stated under liquidation: the venue liquidates the
/// subaccount, not one position.
pub fn subaccount_liquidation_message(account: &str, late: bool, event_ms: u64) -> Message {
    Message::new()
        .icon("🚨")
        .line(with_late(late, event_ms, vec![bold(format!("{account} UNDER LIQUIDATION")), text(": the venue is liquidating the subaccount")]))
}

/// How many instruments a liquidation's message names before it counts the
/// rest.
pub const LIQUIDATION_NAMED: usize = 4;

/// The instruments a liquidation took, as a message lists them: the first
/// [`LIQUIDATION_NAMED`], then how many more.
fn taken_list(instruments: &[String]) -> String {
    let named = instruments.iter().take(LIQUIDATION_NAMED).cloned().collect::<Vec<_>>().join(", ");
    match instruments.len().saturating_sub(LIQUIDATION_NAMED) {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

/// **A recorded liquidation of an account as a whole** (a Derive taking,
/// `capture-liquidations-and-transfers`): the share of the account taken and
/// the instruments, and no cash or value: `purse_s3 LIQUIDATED: 10% taken:
/// ETH-PERP, ETH-20261225-4000-C`.
pub fn liquidation_taken_message(account: &str, share: Option<Decimal>, instruments: &[String], late: bool, event_ms: u64) -> Message {
    let mut spans = vec![bold(format!("{account} LIQUIDATED"))];
    if let Some(share) = share {
        spans.push(text(": "));
        spans.push(bold(format!("{}% taken", (share * Decimal::ONE_HUNDRED).round_dp(1).normalize())));
    }
    if !instruments.is_empty() {
        spans.push(text(format!(": {}", taken_list(instruments))));
    }
    Message::new().icon("🚨").line(with_late(late, event_ms, spans))
}

/// A liquidation auction the venue opened on an account, before anything
/// was taken in it.
pub fn liquidation_opened_message(account: &str, late: bool, event_ms: u64) -> Message {
    Message::new()
        .icon("🚨")
        .line(with_late(late, event_ms, vec![bold(format!("{account} LIQUIDATION OPENED")), text(": the venue opened an auction on the subaccount")]))
}

/// A recorded liquidation of one market whose fills raised no alert of their
/// own: the size taken, and no price, since the record states the mark and
/// not what the fills traded at.
pub fn market_liquidated_message(account: &str, market: &str, long: bool, size: Decimal, late: bool, event_ms: u64) -> Message {
    Message::new().icon("🚨").line(with_late(
        late,
        event_ms,
        vec![bold(format!("{market} {} LIQUIDATED", if long { "long" } else { "short" })), text(format!(" on {account}: ")), code(amount(size))],
    ))
}

/// A position of one account near its liquidation price.
pub fn near_position_message(account: &str, market: &str, mark: Decimal, liquidation: Decimal, distance_pct: Decimal) -> Message {
    Message::new().icon("⚠️").line(vec![
        bold(format!("{market} near liquidation")),
        text(format!(" on {account}: mark ")),
        code(amount(mark.round_dp(6))),
        text(", liquidation "),
        code(amount(liquidation.round_dp(6))),
        text(", "),
        bold(format!("{}% away", distance_pct.round_dp(1).normalize())),
    ])
}

/// A Derive subaccount whose net maintenance margin is a small share of its
/// value: `purse_s3 near liquidation: value 10,000, net maintenance margin
/// 1,200, 12% of value`. The one alert that names a value, as
/// `account-alerts` requires of it.
pub fn near_subaccount_message(account: &str, value: Decimal, maintenance: Decimal, pct: Decimal) -> Message {
    Message::new().icon("⚠️").line(vec![
        bold(format!("{account} near liquidation")),
        text(": value "),
        code(amount(value.round_dp(2))),
        text(", net maintenance margin "),
        code(amount(maintenance.round_dp(2))),
        text(", "),
        bold(format!("{}% of value", pct.round_dp(1).normalize())),
    ])
}

pub fn level_message(market: &str, word: &str, price: Decimal, note: Option<&str>) -> Message {
    let mut spans = vec![bold(format!("{market} crossed {word}")), text(" "), code(amount(price))];
    if let Some(n) = note {
        spans.push(text(": "));
        spans.push(italic(n));
    }
    Message::new().icon("🔔").line(spans)
}

pub fn level_text(market: &str, word: &str, price: Decimal, note: Option<&str>) -> String {
    level_message(market, word, price, note).plain()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(markets: &[(&str, Option<&str>, Option<&str>)]) -> AlgoBook {
        AlgoBook {
            positions: markets
                .iter()
                .map(|(m, v, s)| ((*m).to_string(), AlgoPosition { venue: v.map(str::to_string), size: s.map(|s| s.parse().unwrap()) }))
                .collect(),
            last: Some(AlgoLastTrade {
                market: "ETH".into(),
                side: Side::Sell,
                size: "0.5".parse().unwrap(),
                price: "3400".parse().unwrap(),
                event_ms: 1_796_550_060_000,
                late: false,
            }),
        }
    }

    #[test]
    fn a_standing_message_lists_positions_then_the_last_trade() {
        let m = algo_standing_message("a1", &book(&[("HYPE", Some("hyperliquid"), Some("15.61")), ("ETH", None, Some("-0.5")), ("SOL", None, None)]));
        assert_eq!(
            m.plain(),
            "a1\nETH -0.5\nHYPE (hyperliquid) 15.61\nSOL ?\nlast: sold 0.5 ETH at 3,400 · 2026-12-06 09:41 UTC"
        );
        assert!(m.html().contains("<b>a1</b>"));
    }

    #[test]
    fn a_standing_message_with_nothing_held_says_flat() {
        assert_eq!(algo_standing_message("a1", &book(&[])).plain(), "a1 flat\nlast: sold 0.5 ETH at 3,400 · 2026-12-06 09:41 UTC");
        let mut b = book(&[]);
        b.last.as_mut().unwrap().late = true;
        assert!(algo_standing_message("a1", &b).plain().contains("[late: happened 2026-12-06 09:41 UTC]"));
    }

    #[test]
    fn a_standing_message_lists_at_most_forty_markets() {
        let names: Vec<String> = (0..45).map(|i| format!("M{i:02}")).collect();
        let markets: Vec<(&str, Option<&str>, Option<&str>)> = names.iter().map(|n| (n.as_str(), Some("hyperliquid"), Some("1"))).collect();
        let text = algo_standing_message("a1", &book(&markets)).plain();
        assert_eq!(text.lines().filter(|l| l.starts_with('M')).count(), STANDING_MARKETS);
        assert!(text.contains("… and 5 more"));
        assert!(text.len() < 4096);
    }

    #[test]
    fn a_standing_message_states_no_balance_value_or_address() {
        let text = algo_standing_message("a1", &book(&[("HYPE", Some("hyperliquid"), Some("15.61"))])).plain();
        for word in ["balance", "value", "equity", "0x", "$"] {
            assert!(!text.contains(word), "{word} in {text}");
        }
    }

    #[test]
    fn algo_messages_go_to_the_algos_topic_and_say_what_was_traded() {
        assert_eq!(Kind::AlgoTrade.topic(), Topic::Algos);
        assert_eq!(Kind::AlgoSwitch.topic(), Topic::Algos);
        assert_eq!(Kind::AlgoBook.topic(), Topic::Algos);
        assert_eq!(Kind::AlgoResync.topic(), Topic::Algos);
        assert_eq!(Topic::from_name("algos"), Some(Topic::Algos));
        let m = algo_trade_message("a1", "HYPE", Some("hyperliquid"), Side::Buy, d("15.61"), d("64.04"), Some(d("15.61")), false, 0);
        assert_eq!(m.plain(), "a1 bought 15.61 HYPE (hyperliquid) at 64.04\nposition 15.61 HYPE");
        let m = algo_trade_message("a1", "HYPE", None, Side::Sell, d("15.3"), d("65.35"), None, false, 0);
        assert_eq!(m.plain(), "a1 sold 15.3 HYPE at 65.35");
        assert_eq!(algo_switch_message("a1", false, "controlboard").plain(), "a1 disabled by controlboard");
        assert_eq!(algo_switch_message("a1", true, "operator").plain(), "a1 enabled by operator");
    }

    #[test]
    fn each_kind_has_the_topic_the_spec_gives_it() {
        let cases = [
            ("take_profit", "risk"),
            ("stop_loss", "risk"),
            ("trigger_unclassified", "risk"),
            ("fill_unclassified", "risk"),
            ("liquidation", "risk"),
            ("near_liquidation", "risk"),
            ("level", "risk"),
            ("market_update", "markets"),
            ("price_move", "markets"),
            ("pnl_summary", "book"),
            ("options_digest", "book"),
            ("digest", "book"),
            ("health_finding", "ops"),
            ("health_recovered", "ops"),
            ("health_unreadable", "ops"),
            ("health_readable", "ops"),
            ("host_status", "ops"),
            ("host_finding", "ops"),
            ("host_recovered", "ops"),
            ("host_rebooted", "ops"),
            ("algo_trade", "algos"),
            ("algo_switch", "algos"),
            ("algo_book", "algos"),
            ("risk_limit_breached", "risk"),
            ("risk_limit_unmeasured", "risk"),
            ("risk_limit_recovered", "risk"),
        ];
        for (kind, topic) in cases {
            let k: Kind = serde_json::from_value(serde_json::json!(kind)).unwrap();
            assert_eq!(k.topic().name(), topic, "{kind}");
            assert_eq!(serde_json::to_value(k.topic()).unwrap(), topic);
        }
        assert_eq!(Topic::from_name("ops"), Some(Topic::Ops));
        assert_eq!(Topic::from_name("general"), None);
    }

    #[test]
    fn a_printed_alert_carries_its_topic_and_reads_back() {
        let a = Alert {
            id: "liq-BTC-1".into(),
            kind: Kind::Liquidation,
            market: "BTC".into(),
            side: None,
            size: None,
            price: None,
            event_ms: 1,
            detected_ms: 1,
            late: false,
            text: "BTC liquidated".into(),
            html: None,
            account: None,
            standing: None,
        };
        let line = a.line();
        assert_eq!(line["topic"], "risk");
        let back: Alert = serde_json::from_value(line).unwrap();
        assert_eq!(back, a);
    }

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn amounts_read_as_a_person_writes_them() {
        assert_eq!(amount(d("61240.0")), "61,240");
        assert_eq!(amount(d("0.50")), "0.5");
        assert_eq!(amount(d("1234567.891")), "1,234,567.891");
        assert_eq!(amount(d("-2805.285")), "-2,805.285");
        assert_eq!(amount(d("999")), "999");
    }

    #[test]
    fn the_overnight_stop_reads_as_the_spec_says() {
        let t = fill_text(Kind::StopLoss, "BTC", Side::Sell, d("0.5"), d("61240"), false, 0);
        assert_eq!(t, "BTC stop-loss filled: sold 0.5 at 61,240");
    }

    #[test]
    fn a_late_alert_says_when_it_happened() {
        // 2026-11-19 03:12 UTC
        let ms = 1_795_057_920_000;
        let t = fill_text(Kind::StopLoss, "BTC", Side::Sell, d("0.5"), d("61240"), true, ms);
        assert_eq!(t, "[late: happened 2026-11-19 03:12 UTC] BTC stop-loss filled: sold 0.5 at 61,240");
    }

    #[test]
    fn the_near_liquidation_example_reads_13_3_percent() {
        let t = near_text("ETH", d("3000"), d("2600"), d("13.3333"));
        assert_eq!(t, "ETH near liquidation: mark 3,000, liquidation 2,600, 13.3% away");
    }

    #[test]
    fn the_stop_is_sent_bold_with_its_figures_marked() {
        let m = fill_message(Kind::StopLoss, "BTC", Side::Sell, d("0.5"), d("61240"), false, 0);
        assert_eq!(m.html(), "🔴 <b>BTC stop-loss filled</b>: sold <code>0.5</code> at <code>61,240</code>");
    }

    #[test]
    fn a_level_note_is_escaped_in_html() {
        let m = level_message("BTC", "below", d("58000"), Some("<weekly> & support"));
        assert_eq!(m.plain(), "BTC crossed below 58,000: <weekly> & support");
        assert_eq!(m.html(), "🔔 <b>BTC crossed below</b> <code>58,000</code>: <i>&lt;weekly&gt; &amp; support</i>");
    }

    #[test]
    fn event_names_follow_the_kind() {
        assert_eq!(Kind::StopLoss.event_name(), "account.stop_loss");
        assert_eq!(Kind::NearLiquidation.event_name(), "account.near_liquidation");
        assert_eq!(Kind::PnlSummary.event_name(), "account.pnl_summary");
        assert_eq!(Kind::OptionsDigest.event_name(), "account.options_digest");
        assert_eq!(Kind::MarketUpdate.event_name(), "account.market_update");
        assert_eq!(Kind::PriceMove.event_name(), "account.price_move");
        assert_eq!(Kind::AlgoTrade.event_name(), "account.algo_trade");
        assert_eq!(Kind::AlgoSwitch.event_name(), "account.algo_switch");
        assert_eq!(Kind::AlgoBook.event_name(), "account.algo_book");
        assert_eq!(Kind::AlgoResync.event_name(), "account.algo_resync");
        assert_eq!(Kind::RiskLimitBreached.event_name(), "account.risk_limit_breached");
        assert_eq!(Kind::RiskLimitUnmeasured.event_name(), "account.risk_limit_unmeasured");
        assert_eq!(Kind::RiskLimitRecovered.event_name(), "account.risk_limit_recovered");
    }
}
