//! **The options risk digest** (`add-options-risk-digest`; spec
//! `options-risk-digest`): every eight hours, in Telegram's book topic, what
//! the book's options would do and are doing.
//!
//! galata-risk measures the options (`option-risk`) and galata-markets serves
//! the newest measurement at `/v1/risk`. This module reads its `option_risk`
//! and only selects, compares and formats: every figure shown is one galata-
//! risk published, except two one-line derivations from them, where gamma
//! changes sign across the published shocks and the breakeven move.
//!
//! - **Slots** are 00:00, 08:00 and 16:00 **UTC**, day and night, each sent
//!   within [`GRACE_MS`] of its start and never later (design D1). UTC, not the
//!   digest's zone, so the 08:00 slot lands on Derive's expiry hour.
//! - **Changes** are against the figures the last digest that measured an
//!   underlying showed, kept in `options.json` (design D3).
//! - **What cannot be trusted is said, not shown** (design D5): a stale
//!   measurement replaces every section; an unmeasured underlying shows its
//!   reasons and no ladder, breakeven or expiries.

use std::collections::BTreeMap;
use std::io;

use jiff::Timestamp;
use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::alert::{self, Alert, Kind};
use crate::check::{self, CheckError};
use crate::files::{self, Paths};
use crate::message::{Align, Message, bold, text};

/// A digest every this many hours of the UTC day.
pub const EVERY_HOURS: i8 = 8;
/// How long after a slot's start it may still be sent: three of the lane's
/// five-minute asks.
pub const GRACE_MS: u64 = 15 * 60 * 1000;
/// A measurement older than this is not shown: galata-risk measures at least
/// every five minutes.
pub const STALE_MS: u64 = 15 * 60 * 1000;
/// The shocks the ladder shows, as fractions, when published.
pub const SHOWN_SHOCKS: [f64; 5] = [-0.10, -0.05, 0.0, 0.05, 0.10];
/// An expiry nearer than this is flagged.
pub const EXPIRING_S: i64 = 24 * 3600;
/// Revalued and venue-stated options delta $ further apart than this share
/// are flagged.
pub const VENUE_GAP: f64 = 0.01;
/// The most expiries listed per underlying.
pub const EXPIRIES_SHOWN: usize = 3;
/// Telegram's limit on one message; past it, one message per underlying.
pub const MAX_CHARS: usize = 4096;

const SHOCK_EPS: f64 = 1e-9;

/// USD greeks; each `None` where galata-risk could not state it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Greeks {
    pub delta: Option<f64>,
    pub gamma_1pct: Option<f64>,
    pub vega_point: Option<f64>,
    pub theta_day: Option<f64>,
}

/// One shock of the ladder, as published.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rung {
    /// A fraction: `-0.05` is −5%.
    pub shock: f64,
    pub spot: Option<f64>,
    pub net_delta: Option<f64>,
    pub options_delta: Option<f64>,
    pub pnl: Option<f64>,
    pub gamma_1pct: Option<f64>,
}

/// One expiry's options.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Expiry {
    pub expiry_micros: i64,
    pub left_seconds: i64,
    pub delta: Option<f64>,
    pub gamma_1pct: Option<f64>,
}

/// One underlying's options.
#[derive(Debug, Clone, PartialEq)]
pub struct Underlying {
    pub factor: String,
    pub mark: Option<f64>,
    /// The options' own greeks.
    pub greeks: Greeks,
    /// Every published shock; `None` where the underlying is unmeasured.
    pub ladder: Option<Vec<Rung>>,
    /// The venue-stated delta $ of the options revalued.
    pub venue_delta: Option<f64>,
    pub expiries: Option<Vec<Expiry>>,
    /// What could not be measured, and why.
    pub unmeasured: Vec<(String, String)>,
}

impl Underlying {
    fn measured(&self) -> bool {
        self.unmeasured.is_empty() && self.ladder.is_some()
    }

    /// The rung at 0%, where published.
    fn at_zero(&self) -> Option<&Rung> {
        self.ladder.as_ref()?.iter().find(|r| r.shock.abs() < SHOCK_EPS)
    }

    /// Net delta $ at today's spot: the ladder's at 0%.
    pub fn net_delta(&self) -> Option<f64> {
        self.at_zero()?.net_delta
    }

    /// Options-only delta $ at today's spot: the ladder's at 0%, else the
    /// options' greeks.
    pub fn options_delta(&self) -> Option<f64> {
        self.at_zero().and_then(|r| r.options_delta).or(self.greeks.delta)
    }
}

/// The book's options, as one measurement states them.
#[derive(Debug, Clone, PartialEq)]
pub struct Book {
    /// When galata-risk measured, in ms.
    pub measured_ms: Option<u64>,
    pub underlyings: Vec<Underlying>,
    /// Options past expiry awaiting settlement: name and amount.
    pub awaiting: Vec<(String, f64)>,
}

fn greeks(v: &Value) -> Greeks {
    Greeks {
        delta: v["delta"].as_f64(),
        gamma_1pct: v["gamma_1pct"].as_f64(),
        vega_point: v["vega_point"].as_f64(),
        theta_day: v["theta_day"].as_f64(),
    }
}

fn ladder(shocks: &[f64], l: &Value) -> Option<Vec<Rung>> {
    let l = l.as_object()?;
    let at = |key: &str, i: usize| l.get(key).and_then(|a| a.get(i)).and_then(Value::as_f64);
    Some(
        shocks
            .iter()
            .enumerate()
            .map(|(i, &shock)| Rung {
                shock,
                spot: at("spot", i),
                net_delta: at("net_delta_usd", i),
                options_delta: at("options_delta_usd", i),
                pnl: at("pnl_usd", i),
                gamma_1pct: at("gamma_1pct_usd", i),
            })
            .collect(),
    )
}

/// The book's options from `/v1/risk`'s answer. `None` where the answer holds
/// no measurement; a measurement without `option_risk`, or with no
/// underlying, is a book with no options. Absent figures stay absent, never
/// zeros.
pub fn read(answer: &Value) -> Option<Book> {
    let m = answer.get("measurement")?;
    let measured_ms = m["measured_at"].as_i64().map(|us| (us / 1000).max(0) as u64);
    let o = &m["option_risk"];
    let shocks: Vec<f64> = o["shocks"]
        .as_array()
        .map(|s| s.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    let underlyings = o["underlyings"]
        .as_array()
        .map(|us| {
            us.iter()
                .filter_map(|u| {
                    Some(Underlying {
                        factor: u["factor"].as_str()?.to_string(),
                        mark: u["mark"].as_f64(),
                        greeks: greeks(&u["greeks_usd"]),
                        ladder: ladder(&shocks, &u["ladder"]),
                        venue_delta: u["ladder"]["options_delta_usd_at_zero_venue"].as_f64(),
                        expiries: u["expiries"].as_array().map(|es| {
                            es.iter()
                                .filter_map(|e| {
                                    Some(Expiry {
                                        expiry_micros: e["expiry_micros"].as_i64()?,
                                        left_seconds: e["left_seconds"].as_i64()?,
                                        delta: e["delta_usd"].as_f64(),
                                        gamma_1pct: e["gamma_1pct_usd"].as_f64(),
                                    })
                                })
                                .collect()
                        }),
                        unmeasured: u["unmeasured"]
                            .as_array()
                            .map(|rs| {
                                rs.iter()
                                    .map(|r| {
                                        (
                                            r["what"].as_str().unwrap_or("?").to_string(),
                                            r["why"].as_str().unwrap_or("no reason given").to_string(),
                                        )
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let awaiting = o["awaiting_settlement"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| Some((s["name"].as_str()?.to_string(), s["amount"].as_f64()?)))
                .collect()
        })
        .unwrap_or_default();
    Some(Book {
        measured_ms,
        underlyings,
        awaiting,
    })
}

/// The ladder's rows at [`SHOWN_SHOCKS`], each only where published (D4).
pub fn shown_rungs(ladder: &[Rung]) -> Vec<Rung> {
    SHOWN_SHOCKS
        .iter()
        .filter_map(|s| ladder.iter().find(|r| (r.shock - s).abs() < SHOCK_EPS).copied())
        .collect()
}

/// Every sign change of gamma $ per 1% between adjacent published shocks,
/// as the pair of shocks it lies between. A zero, or an unpublished gamma,
/// is passed over, not counted as a change.
pub fn gamma_sign_changes(ladder: &[Rung]) -> Vec<(f64, f64)> {
    let mut known: Vec<(f64, f64)> = ladder
        .iter()
        .filter_map(|r| r.gamma_1pct.filter(|g| *g != 0.0).map(|g| (r.shock, g)))
        .collect();
    known.sort_by(|a, b| a.0.total_cmp(&b.0));
    known
        .windows(2)
        .filter(|w| w[0].1.signum() != w[1].1.signum())
        .map(|w| (w[0].0, w[1].0))
        .collect()
}

/// The daily move, in percent, at which gamma P&L pays the day's theta:
/// a move of m% earns Γ·m²/200, so m = √(200·|θ|/|Γ|). `None` unless both
/// are stated, non-zero and of opposite signs.
pub fn breakeven_pct(gamma_1pct: Option<f64>, theta_day: Option<f64>) -> Option<f64> {
    let (g, t) = (gamma_1pct?, theta_day?);
    (g != 0.0 && t != 0.0 && g.signum() != t.signum()).then(|| (200.0 * t.abs() / g.abs()).sqrt())
}

/// Whether the revalued and venue-stated options delta $ differ by more
/// than [`VENUE_GAP`] of the venue's.
pub fn venue_gap(revalued: Option<f64>, venue: Option<f64>) -> bool {
    match (revalued, venue) {
        (Some(r), Some(v)) if v != 0.0 => ((r - v) / v).abs() > VENUE_GAP,
        _ => false,
    }
}

/// A slot, UTC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    /// `2026-11-30T08:00`: the alert's id and `options.json`'s record.
    pub id: String,
    /// `08:00`: what the text shows.
    pub time: String,
}

/// The slot due at `now_ms`: a whole UTC hour divisible by [`EVERY_HOURS`]
/// that began less than [`GRACE_MS`] ago, and is not `last_slot` (D1).
pub fn slot_due(last_slot: Option<&str>, now_ms: u64) -> Option<Slot> {
    let t = Timestamp::from_millisecond(now_ms as i64).ok()?.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    if t.hour() % EVERY_HOURS != 0 {
        return None;
    }
    let into = t.minute() as u64 * 60_000 + t.second() as u64 * 1000 + t.millisecond() as u64;
    if into >= GRACE_MS {
        return None;
    }
    let time = format!("{:02}:00", t.hour());
    let id = format!("{}T{time}", t.date());
    (last_slot != Some(id.as_str())).then_some(Slot { id, time })
}

/// What one digest showed of an underlying: what the next compares with.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    /// The slot it was shown in: `2026-11-30T08:00`.
    pub slot: String,
    pub spot: Option<f64>,
    pub net_delta: Option<f64>,
    pub options_delta: Option<f64>,
    pub gamma_1pct: Option<f64>,
    pub vega_point: Option<f64>,
    pub theta_day: Option<f64>,
}

/// What this mode keeps between runs, in `options.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sent {
    pub last_slot: Option<String>,
    pub last_ms: Option<u64>,
    /// Per underlying, the figures the last digest that measured it showed.
    #[serde(default)]
    pub shown: BTreeMap<String, Shown>,
}

#[derive(Debug)]
pub struct Outcome {
    pub alerts: Vec<Alert>,
    pub sent: Sent,
}

/// Whole dollars, signed, grouped: `+41,000`, `-6,200`, `0`.
fn usd(v: f64) -> String {
    let Some(d) = Decimal::from_f64(v) else {
        return format!("{v:.0}");
    };
    let whole = d.round();
    if whole.is_zero() {
        return "0".into();
    }
    let sign = if whole.is_sign_negative() { "-" } else { "+" };
    format!("{sign}{}", alert::amount(whole.abs()))
}

fn usd_or(v: Option<f64>) -> String {
    v.map_or_else(|| "?".into(), usd)
}

/// A price, grouped, to the cent below 100.
fn price(v: f64) -> String {
    let dp = if v.abs() < 100.0 { 2 } else { 0 };
    Decimal::from_f64(v).map_or_else(|| format!("{v}"), |d| alert::amount(d.round_dp(dp)))
}

fn shock_label(s: f64) -> String {
    let pct = (s * 100.0).round() as i64;
    if pct > 0 { format!("+{pct}%") } else { format!("{pct}%") }
}

fn change(now: Option<f64>, before: Option<f64>) -> String {
    match (now, before) {
        (Some(n), Some(b)) => format!("({})", usd(n - b)),
        _ => String::new(),
    }
}

fn time_left(s: i64) -> String {
    let s = s.max(0);
    if s >= 86_400 {
        format!("{}d", s / 86_400)
    } else if s >= 3600 {
        format!("{}h", s / 3600)
    } else {
        format!("{}m", s / 60)
    }
}

fn expiry_label(micros: i64) -> String {
    Timestamp::from_microsecond(micros)
        .map(|t| t.strftime("%d %b %H:%M").to_string())
        .unwrap_or_else(|_| "?".into())
}

fn slot_time(slot_id: &str) -> &str {
    slot_id.split_once('T').map_or(slot_id, |(_, t)| t)
}

/// One underlying's section, appended to `m`. `before` is what the last
/// digest that measured it showed; `previous_slot` the last digest sent.
fn section(mut m: Message, u: &Underlying, before: Option<&Shown>, previous_slot: Option<&str>) -> Message {
    let spot = u.mark;
    let spot_change = match (spot, before.and_then(|b| b.spot)) {
        (Some(n), Some(b)) if b != 0.0 => format!(" ({:+.1}%)", (n / b - 1.0) * 100.0),
        _ => String::new(),
    };
    let mut head = format!("{} · spot {}{spot_change}", u.factor, spot.map_or_else(|| "?".into(), price));
    if let Some(b) = before.filter(|b| Some(b.slot.as_str()) != previous_slot) {
        head.push_str(&format!(" · changes since {}", slot_time(&b.slot)));
    }
    m = m.line(vec![bold(head)]);

    if !u.measured() {
        let reasons: Vec<String> = u.unmeasured.iter().map(|(what, why)| format!("{what}: {why}")).collect();
        m = m.line(vec![text("⚠ not measured")]);
        for r in reasons {
            m = m.line(vec![text(format!("  {r}"))]);
        }
        if u.greeks.gamma_1pct.is_some() || u.greeks.delta.is_some() {
            m = m.line(vec![text(format!(
                "Venue greeks: Δ$ {}  Γ$/1% {}  Vega/pt {}  Θ/day {}",
                usd_or(u.greeks.delta),
                usd_or(u.greeks.gamma_1pct),
                usd_or(u.greeks.vega_point),
                usd_or(u.greeks.theta_day)
            ))]);
        }
        return m;
    }

    let b = before.cloned().unwrap_or_default();
    let had = before.is_some();
    let row = |label: &str, now: Option<f64>, then: Option<f64>| -> Vec<String> {
        vec![label.into(), usd_or(now), if had { change(now, then) } else { String::new() }]
    };
    let rows = vec![
        row("Δ$ net", u.net_delta(), b.net_delta),
        row("Δ$ options", u.options_delta(), b.options_delta),
        row("Γ$/1%", u.greeks.gamma_1pct, b.gamma_1pct),
        row("Vega/pt", u.greeks.vega_point, b.vega_point),
        row("Θ/day", u.greeks.theta_day, b.theta_day),
    ];
    m = m.table_spaced(rows, &[Align::Left, Align::Right, Align::Right], 1);

    if let Some(be) = breakeven_pct(u.greeks.gamma_1pct, u.greeks.theta_day) {
        m = m.line(vec![text(format!("Breakeven ±{be:.1}% a day"))]);
    }
    if venue_gap(u.options_delta(), u.venue_delta) {
        m = m.line(vec![text(format!(
            "⚠ venue states options Δ$ {}, revalued {}",
            usd_or(u.venue_delta),
            usd_or(u.options_delta())
        ))]);
    }

    let ladder = u.ladder.as_deref().unwrap_or_default();
    let mut rows = vec![vec!["move".into(), "net Δ$".into(), "Γ$/1%".into(), "P&L$".into()]];
    for r in shown_rungs(ladder) {
        rows.push(vec![shock_label(r.shock), usd_or(r.net_delta), usd_or(r.gamma_1pct), usd_or(r.pnl)]);
    }
    if rows.len() > 1 {
        m = m.table_spaced(rows, &[Align::Right, Align::Right, Align::Right, Align::Right], 1);
    }
    let flips = gamma_sign_changes(ladder);
    let range = ladder.iter().map(|r| r.shock).fold(0.0_f64, |a, s| a.max(s.abs()));
    if flips.is_empty() {
        m = m.line(vec![text(format!("Γ changes sign: none within ±{}%", (range * 100.0).round()))]);
    } else {
        let between: Vec<String> = flips
            .iter()
            .map(|(a, b)| format!("{} to {}", shock_label(*a), shock_label(*b)))
            .collect();
        m = m.line(vec![text(format!("Γ changes sign between {}", between.join(", ")))]);
    }

    let mut expiries = u.expiries.clone().unwrap_or_default();
    expiries.sort_by_key(|e| e.expiry_micros);
    let rows: Vec<Vec<String>> = expiries
        .iter()
        .take(EXPIRIES_SHOWN)
        .map(|e| {
            let flag = if e.left_seconds < EXPIRING_S { " ⚠<24h" } else { "" };
            vec![
                expiry_label(e.expiry_micros),
                format!("{}{flag}", time_left(e.left_seconds)),
                usd_or(e.delta),
                usd_or(e.gamma_1pct),
            ]
        })
        .collect();
    if !rows.is_empty() {
        let mut table = vec![vec!["Expiry".into(), "left".into(), "Δ$".into(), "Γ$/1%".into()]];
        table.extend(rows);
        m = m.table_spaced(table, &[Align::Left, Align::Right, Align::Right, Align::Right], 1);
    }
    m
}

fn header(slot: &Slot, previous_slot: Option<&str>) -> Message {
    let since = previous_slot.map_or_else(String::new, |p| format!(" · changes since {}", slot_time(p)));
    Message::new().icon("◆").line(vec![bold(format!("Options risk · {} UTC{since}", slot.time))])
}

fn awaiting(mut m: Message, book: &Book) -> Message {
    if !book.awaiting.is_empty() {
        let names: Vec<String> = book.awaiting.iter().map(|(n, a)| format!("{n} ({a})")).collect();
        m = m.line(vec![text(format!("⚠ awaiting settlement: {}", names.join(", ")))]);
    }
    m
}

fn digest_alert(id: String, now_ms: u64, message: &Message) -> Alert {
    Alert {
        id,
        kind: Kind::OptionsDigest,
        market: "options".into(),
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
    .with_message(message)
}

/// The digest for `slot`, from `book` and what was shown before. **Pure**:
/// the caller prints the alerts, then keeps the state.
pub fn step(before: &Sent, book: &Book, slot: &Slot, now_ms: u64) -> Outcome {
    let previous = before.last_slot.as_deref();
    let mut sent = before.clone();
    sent.last_slot = Some(slot.id.clone());
    sent.last_ms = Some(now_ms);
    let id = format!("options-{}", slot.id);

    // A stale measurement replaces every section (D5).
    if let Some(age) = book.measured_ms.map(|ms| now_ms.saturating_sub(ms)).filter(|a| *a > STALE_MS) {
        let m = header(slot, previous).line(vec![text(format!(
            "⚠ The newest risk measurement is {} minutes old; no figures are shown.",
            age / 60_000
        ))]);
        return Outcome {
            alerts: vec![digest_alert(id, now_ms, &m)],
            sent,
        };
    }
    if book.underlyings.is_empty() {
        let m = awaiting(header(slot, previous).line(vec![text("No options are held.")]), book);
        return Outcome {
            alerts: vec![digest_alert(id, now_ms, &m)],
            sent,
        };
    }

    let mut whole = header(slot, previous);
    let mut parts = Vec::new();
    for u in &book.underlyings {
        let before_u = before.shown.get(&u.factor);
        whole = section(whole, u, before_u, previous);
        parts.push((u.factor.clone(), section(header(slot, previous), u, before_u, previous)));
        if u.measured() {
            sent.shown.insert(
                u.factor.clone(),
                Shown {
                    slot: slot.id.clone(),
                    spot: u.mark,
                    net_delta: u.net_delta(),
                    options_delta: u.options_delta(),
                    gamma_1pct: u.greeks.gamma_1pct,
                    vega_point: u.greeks.vega_point,
                    theta_day: u.greeks.theta_day,
                },
            );
        }
    }
    let whole = awaiting(whole, book);
    let alerts = if whole.html().chars().count() <= MAX_CHARS {
        vec![digest_alert(id, now_ms, &whole)]
    } else {
        let last = parts.len().saturating_sub(1);
        parts
            .into_iter()
            .enumerate()
            .map(|(i, (factor, m))| {
                let m = if i == last { awaiting(m, book) } else { m };
                digest_alert(format!("{id}-{factor}"), now_ms, &m)
            })
            .collect()
    };
    Outcome { alerts, sent }
}

/// One run: a digest when a slot is due and it is switched on. galata-markets
/// failing is an error, so the slot is asked again at the next run while it
/// is open.
pub async fn run(galata: &check::Markets, paths: &Paths, now_ms: u64) -> Result<Option<Outcome>, CheckError> {
    let config = check::load_config(paths)?;
    if !config.options_digest {
        return Ok(None);
    }
    let before: Sent = files::read_json(&paths.options())?.unwrap_or_default();
    let Some(slot) = slot_due(before.last_slot.as_deref(), now_ms) else {
        return Ok(None);
    };
    let client = galata.client()?;
    let answer: Value = client.get_json("/v1/risk", &[]).await?;
    let Some(book) = read(&answer) else {
        // An answer without a measurement: nothing to say yet, and the slot
        // stays open for the next run.
        return Ok(None);
    };
    Ok(Some(step(&before, &book, &slot, now_ms)))
}

/// Keep what was said, once it is out.
pub fn commit(paths: &Paths, outcome: &Outcome) -> io::Result<()> {
    files::write_json(&paths.options(), &outcome.sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ms(rfc3339: &str) -> u64 {
        rfc3339.parse::<Timestamp>().unwrap().as_millisecond() as u64
    }

    const SHOCKS: [f64; 11] = [-0.2, -0.1, -0.05, -0.02, -0.01, 0.0, 0.01, 0.02, 0.05, 0.1, 0.2];

    /// A recorded-shape `/v1/risk` answer: ETH measured, short gamma
    /// throughout, one expiry `left_s` away, measured at `measured_ms`.
    fn answer(measured_ms: u64, gamma: [f64; 11], left_s: i64) -> Value {
        let spot: Vec<f64> = SHOCKS.iter().map(|s| 3000.0 * (1.0 + s)).collect();
        json!({"measurement": {
            "measured_at": measured_ms as i64 * 1000,
            "option_risk": {
                "shocks": SHOCKS,
                "underlyings": [{
                    "factor": "ETH",
                    "mark": 3000.0,
                    "greeks_usd": {"delta": -18000.0, "gamma_1pct": gamma[5], "vega_point": -3400.0, "theta_day": 2900.0},
                    "ladder": {
                        "spot": spot,
                        "options_delta_usd": SHOCKS.iter().map(|s| -18000.0 - 100000.0 * s).collect::<Vec<_>>(),
                        "net_delta_usd": SHOCKS.iter().map(|s| 41000.0 - 300000.0 * s).collect::<Vec<_>>(),
                        "pnl_usd": SHOCKS.iter().map(|s| 400000.0 * s).collect::<Vec<_>>(),
                        "gamma_1pct_usd": gamma,
                        "options_delta_usd_at_zero_venue": -18050.0
                    },
                    "expiries": [{"expiry_micros": (measured_ms as i64 + left_s * 1000) * 1000, "left_seconds": left_s,
                                  "contracts": -3.0, "delta_usd": -18000.0, "gamma_1pct_usd": gamma[5],
                                  "vega_point_usd": -3400.0, "theta_day_usd": 2900.0}],
                    "unmeasured": []
                }],
                "totals_usd": {"delta": -18000.0},
                "awaiting_settlement": []
            }
        }})
    }

    const SHORT: [f64; 11] = [-9.0, -9.8, -7.9, -6.8, -6.5, -6.2, -5.9, -5.6, -4.1, -2.0, -1.0];

    fn slot(id: &str) -> Slot {
        Slot {
            id: id.into(),
            time: slot_time(id).into(),
        }
    }

    // ---- 1.1 reading

    #[test]
    fn a_measured_underlying_is_read_whole() {
        let now = ms("2026-11-30T08:00:30Z");
        let book = read(&answer(now, SHORT, 61 * 86_400)).unwrap();
        assert_eq!(book.measured_ms, Some(now));
        let u = &book.underlyings[0];
        assert_eq!(u.factor, "ETH");
        assert!(u.measured());
        assert_eq!(u.ladder.as_ref().unwrap().len(), 11);
        assert_eq!(u.net_delta(), Some(41000.0));
        assert_eq!(u.options_delta(), Some(-18000.0));
        assert_eq!(u.venue_delta, Some(-18050.0));
        assert_eq!(u.expiries.as_ref().unwrap()[0].left_seconds, 61 * 86_400);
    }

    #[test]
    fn an_unmeasured_underlying_keeps_its_reasons_and_no_ladder() {
        let a = json!({"measurement": {"measured_at": 1, "option_risk": {"shocks": SHOCKS, "underlyings": [{
            "factor": "ETH", "mark": 3000.0, "greeks_usd": {"delta": -18000.0, "gamma_1pct": -6200.0},
            "ladder": null, "expiries": null,
            "unmeasured": [{"what": "ETH-20270129-1600-P", "why": "capture has recorded no reference data for it"}]}]}}});
        let u = &read(&a).unwrap().underlyings[0];
        assert!(!u.measured());
        assert_eq!(u.ladder, None);
        assert_eq!(u.unmeasured[0].1, "capture has recorded no reference data for it");
        assert_eq!(u.greeks.vega_point, None, "absent, never zero");
    }

    #[test]
    fn no_options_and_no_measurement_are_told_apart() {
        assert_eq!(read(&json!({})), None, "no measurement: nothing to report");
        let none = read(&json!({"measurement": {"measured_at": 1}})).unwrap();
        assert!(none.underlyings.is_empty(), "a measurement without option_risk holds no options");
    }

    // ---- 2.1 ladder rows

    #[test]
    fn the_five_shown_shocks_are_picked_from_the_published_eleven() {
        let book = read(&answer(1, SHORT, 86_400 * 9)).unwrap();
        let picked: Vec<f64> = shown_rungs(book.underlyings[0].ladder.as_ref().unwrap())
            .iter()
            .map(|r| r.shock)
            .collect();
        assert_eq!(picked, [-0.1, -0.05, 0.0, 0.05, 0.1]);
    }

    #[test]
    fn a_shock_not_published_is_left_out_never_computed() {
        let ladder: Vec<Rung> = [-0.05, 0.0, 0.05, 0.1]
            .iter()
            .map(|&shock| Rung {
                shock,
                spot: None,
                net_delta: Some(1.0),
                options_delta: None,
                pnl: None,
                gamma_1pct: Some(-1.0),
            })
            .collect();
        let picked: Vec<f64> = shown_rungs(&ladder).iter().map(|r| r.shock).collect();
        assert_eq!(picked, [-0.05, 0.0, 0.05, 0.1]);
    }

    // ---- 2.2 sign changes and breakeven

    fn rungs(gamma: &[(f64, f64)]) -> Vec<Rung> {
        gamma
            .iter()
            .map(|&(shock, g)| Rung {
                shock,
                spot: None,
                net_delta: None,
                options_delta: None,
                pnl: None,
                gamma_1pct: Some(g),
            })
            .collect()
    }

    #[test]
    fn short_gamma_turning_long_below_minus_five_is_found() {
        let l = rungs(&[(-0.2, 3.0), (-0.1, 1.0), (-0.05, -2.0), (0.0, -6.0), (0.1, -3.0)]);
        assert_eq!(gamma_sign_changes(&l), [(-0.1, -0.05)]);
    }

    #[test]
    fn no_sign_change_within_twenty_percent() {
        let book = read(&answer(1, SHORT, 86_400 * 9)).unwrap();
        assert!(gamma_sign_changes(book.underlyings[0].ladder.as_ref().unwrap()).is_empty());
    }

    #[test]
    fn the_breakeven_is_where_gamma_pays_the_days_theta() {
        let be = breakeven_pct(Some(-20_000.0), Some(1_000.0)).unwrap();
        assert!((be - 3.162).abs() < 0.001, "{be}");
        assert_eq!(format!("{be:.1}"), "3.2");
        // The mock in the proposal's discussion: 9.7%, not 3.1%.
        assert_eq!(format!("{:.1}", breakeven_pct(Some(-6_200.0), Some(2_900.0)).unwrap()), "9.7");
        assert_eq!(breakeven_pct(Some(0.0), Some(1_000.0)), None, "no gamma: none");
        assert_eq!(breakeven_pct(Some(-6_200.0), Some(-100.0)), None, "same sign: none");
        assert_eq!(breakeven_pct(None, Some(1_000.0)), None);
    }

    // ---- 2.3 trust

    #[test]
    fn a_stale_measurement_shows_no_figures() {
        let now = ms("2026-11-30T08:01:00Z");
        let book = read(&answer(now - 40 * 60_000, SHORT, 86_400 * 9)).unwrap();
        let out = step(&Sent::default(), &book, &slot("2026-11-30T08:00"), now);
        let t = &out.alerts[0].text;
        assert!(t.contains("40 minutes old"), "{t}");
        assert!(!t.contains("ETH"), "no section: {t}");
        assert!(out.sent.shown.is_empty(), "nothing shown, nothing kept");
    }

    #[test]
    fn an_unmeasured_underlying_says_why_and_shows_no_ladder() {
        // `measured_at` is in microseconds; the run is a second later.
        let a = json!({"measurement": {"measured_at": 1_000_000_000_000_000_i64, "option_risk": {"shocks": SHOCKS, "underlyings": [{
            "factor": "ETH", "mark": 3000.0, "greeks_usd": {"delta": -18000.0},
            "ladder": null, "expiries": null,
            "unmeasured": [{"what": "ETH-20270129-1600-P", "why": "capture has recorded no reference data for it"}]}]}}});
        let out = step(&Sent::default(), &read(&a).unwrap(), &slot("2001-09-09T00:00"), 1_000_000_001_000);
        let t = &out.alerts[0].text;
        assert!(t.contains("not measured") && t.contains("no reference data"), "{t}");
        assert!(!t.contains("P&L$") && !t.contains("Breakeven") && !t.contains("Expiry"), "{t}");
        assert!(out.sent.shown.is_empty(), "an unmeasured underlying keeps what was shown before");
    }

    #[test]
    fn the_venue_delta_gap_is_flagged_past_one_percent() {
        assert!(!venue_gap(Some(-18_000.0), Some(-18_050.0)));
        assert!(venue_gap(Some(-18_000.0), Some(-18_500.0)));
        assert!(!venue_gap(Some(-18_000.0), None));
    }

    #[test]
    fn an_expiry_within_a_day_and_awaiting_settlement_are_flagged() {
        let now = ms("2026-11-30T08:00:30Z");
        let mut a = answer(now, SHORT, 20 * 3600);
        a["measurement"]["option_risk"]["awaiting_settlement"] = json!([{"name": "ETH-20261129-3000-C", "amount": 2.0}]);
        let out = step(&Sent::default(), &read(&a).unwrap(), &slot("2026-11-30T08:00"), now);
        let t = &out.alerts[0].text;
        assert!(t.contains("20h ⚠<24h"), "{t}");
        assert!(t.contains("awaiting settlement: ETH-20261129-3000-C (2)"), "{t}");
    }

    // ---- 3.1 the message

    #[test]
    fn a_digest_states_greeks_ladder_breakeven_and_expiries() {
        let now = ms("2026-11-30T08:00:30Z");
        let out = step(&Sent::default(), &read(&answer(now, SHORT, 61 * 86_400)).unwrap(), &slot("2026-11-30T08:00"), now);
        assert_eq!(out.alerts.len(), 1);
        let a = &out.alerts[0];
        assert_eq!((a.id.as_str(), a.kind), ("options-2026-11-30T08:00", Kind::OptionsDigest));
        let t = &a.text;
        for want in ["Options risk · 08:00 UTC", "ETH · spot 3,000", "Δ$ net", "+41,000", "Γ$/1%", "-6", "Breakeven ±", "-10%", "+10%", "P&L$", "Γ changes sign: none within ±20%", "Expiry", "61d"] {
            assert!(t.contains(want), "missing {want:?} in:\n{t}");
        }
        assert!(!t.contains("changes since"), "a first digest compares with nothing: {t}");
        assert!(!t.contains("-20%"), "only the five shocks are shown: {t}");
    }

    #[test]
    fn a_factor_name_is_escaped_in_html() {
        let now = ms("2026-11-30T08:00:30Z");
        let mut a = answer(now, SHORT, 61 * 86_400);
        a["measurement"]["option_risk"]["underlyings"][0]["factor"] = json!("A<B");
        let out = step(&Sent::default(), &read(&a).unwrap(), &slot("2026-11-30T08:00"), now);
        let html = out.alerts[0].html.as_deref().unwrap();
        assert!(html.contains("A&lt;B") && !html.contains("A<B"), "{html}");
    }

    #[test]
    fn past_telegrams_limit_it_is_one_message_per_underlying() {
        let now = ms("2026-11-30T08:00:30Z");
        let mut a = answer(now, SHORT, 61 * 86_400);
        let one = a["measurement"]["option_risk"]["underlyings"][0].clone();
        let many: Vec<Value> = (0..40)
            .map(|i| {
                let mut u = one.clone();
                u["factor"] = json!(format!("U{i}"));
                u
            })
            .collect();
        a["measurement"]["option_risk"]["underlyings"] = json!(many);
        let out = step(&Sent::default(), &read(&a).unwrap(), &slot("2026-11-30T08:00"), now);
        assert_eq!(out.alerts.len(), 40);
        assert_eq!(out.alerts[3].id, "options-2026-11-30T08:00-U3");
        assert!(out.alerts.iter().all(|a| a.html.as_deref().unwrap().chars().count() <= MAX_CHARS));
        assert!(out.alerts.iter().all(|a| a.text.contains("Options risk · 08:00 UTC")), "each with the header");
    }

    #[test]
    fn no_options_is_one_line() {
        let now = ms("2026-11-30T16:00:30Z");
        let out = step(&Sent::default(), &read(&json!({"measurement": {"measured_at": now as i64 * 1000}})).unwrap(), &slot("2026-11-30T16:00"), now);
        assert!(out.alerts[0].text.contains("No options are held."), "{}", out.alerts[0].text);
    }

    // ---- 3.2 the slot

    #[test]
    fn slots_are_due_at_zero_eight_and_sixteen_utc_within_fifteen_minutes() {
        for (at, want) in [
            ("2026-11-30T00:00:10Z", Some("2026-11-30T00:00")),
            ("2026-11-30T08:14:59Z", Some("2026-11-30T08:00")),
            ("2026-11-30T16:05:00Z", Some("2026-11-30T16:00")),
            ("2026-11-30T08:15:00Z", None),
            ("2026-11-30T08:16:00Z", None),
            ("2026-11-30T09:00:00Z", None),
            ("2026-11-30T12:00:00Z", None),
        ] {
            assert_eq!(slot_due(None, ms(at)).map(|s| s.id), want.map(str::to_string), "{at}");
        }
    }

    #[test]
    fn a_sent_slot_is_not_due_again_and_a_missed_one_never_later() {
        assert_eq!(slot_due(Some("2026-11-30T08:00"), ms("2026-11-30T08:05:00Z")), None, "restart within a slot");
        // Down from 07:55 to 08:20: the 08:00 slot is gone, the next is 16:00.
        assert_eq!(slot_due(Some("2026-11-30T00:00"), ms("2026-11-30T08:20:00Z")), None);
        assert_eq!(
            slot_due(Some("2026-11-30T00:00"), ms("2026-11-30T16:01:00Z")).map(|s| s.id),
            Some("2026-11-30T16:00".into())
        );
    }

    // ---- 3.3 the state and changes

    #[test]
    fn changes_are_against_what_the_last_digest_showed() {
        let now = ms("2026-11-30T08:00:30Z");
        let mut before = Sent {
            last_slot: Some("2026-11-30T00:00".into()),
            ..Sent::default()
        };
        before.shown.insert(
            "ETH".into(),
            Shown {
                slot: "2026-11-30T00:00".into(),
                spot: Some(2940.0),
                net_delta: Some(29_000.0),
                options_delta: Some(-18_000.0),
                gamma_1pct: Some(-5_100.0),
                vega_point: Some(-3_400.0),
                theta_day: Some(2_900.0),
            },
        );
        let mut gamma = SHORT;
        gamma[5] = -6_200.0;
        let out = step(&before, &read(&answer(now, gamma, 61 * 86_400)).unwrap(), &slot("2026-11-30T08:00"), now);
        let t = &out.alerts[0].text;
        assert!(t.contains("changes since 00:00"), "{t}");
        assert!(t.contains("(-1,100)"), "gamma −5,100 to −6,200: {t}");
        assert!(t.contains("(+12,000)"), "net delta 29,000 to 41,000: {t}");
        assert!(t.contains("(+2.0%)"), "spot 2,940 to 3,000: {t}");
        assert_eq!(out.sent.shown["ETH"].gamma_1pct, Some(-6_200.0));
        assert_eq!(out.sent.last_slot.as_deref(), Some("2026-11-30T08:00"));
    }

    #[test]
    fn a_new_underlying_shows_no_change() {
        let now = ms("2026-11-30T08:00:30Z");
        let before = Sent {
            last_slot: Some("2026-11-30T00:00".into()),
            ..Sent::default()
        };
        let out = step(&before, &read(&answer(now, SHORT, 61 * 86_400)).unwrap(), &slot("2026-11-30T08:00"), now);
        let t = &out.alerts[0].text;
        assert!(!t.contains("(+") && !t.contains("(-"), "no change beside a first showing: {t}");
    }

    #[test]
    fn a_change_across_an_unmeasured_slot_names_the_older_time() {
        let now = ms("2026-11-30T16:00:30Z");
        let mut before = Sent {
            last_slot: Some("2026-11-30T08:00".into()),
            ..Sent::default()
        };
        before.shown.insert(
            "ETH".into(),
            Shown {
                slot: "2026-11-30T00:00".into(),
                gamma_1pct: Some(-6_000.0),
                ..Shown::default()
            },
        );
        let out = step(&before, &read(&answer(now, SHORT, 61 * 86_400)).unwrap(), &slot("2026-11-30T16:00"), now);
        let t = &out.alerts[0].text;
        assert!(t.contains("Options risk · 16:00 UTC · changes since 08:00"), "{t}");
        assert!(t.contains("ETH · spot 3,000 · changes since 00:00"), "{t}");
    }
}
