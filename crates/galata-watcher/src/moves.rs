//! Move alerts: a watched market that moved `move_pct` from the price last
//! pinned for it.
//!
//! The lane asks every five minutes. Each run reads every watched market's
//! price now with [`markets::quotes`] (one question to galata-markets), and judges it
//! against the market's pin: a market with no pin is pinned silently; one
//! that is at least `move_pct` away is alerted and pinned again at the price
//! read, so a trend is told step by step. The pins are the only record: a
//! run repeated at once measures from the pins the first one saved, and
//! finds nothing. There are no quiet hours.
//!
//! It asks galata-markets for market prices only, nothing about any account,
//! and nothing at all while the watchlist is empty. A market galata-markets
//! does not serve is skipped and keeps its pin. It keeps its own
//! `moves.json`, so it never writes another mode's state.

use std::collections::{BTreeMap, HashMap};
use std::io;

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

use crate::alert::{Alert, Kind, amount};
use crate::check::{self, CheckError};
use crate::config::Config;
use crate::files::{self, Paths};
use crate::daypnl::DAY_MS;
use crate::markets::{self, Quote};
use crate::source;
use crate::message::{Message, bold, code, text};

/// Minutes between runs; the lane's schedule.
pub const EVERY_MIN: u64 = 5;

/// The price a market's moves are measured from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    #[serde(with = "rust_decimal::serde::str")]
    pub price: Decimal,
    /// When it was pinned, milliseconds since the epoch.
    pub at_ms: u64,
}

/// Every watched market's pin, as kept in `moves.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pins {
    #[serde(default)]
    pub pins: BTreeMap<String, Pin>,
}

/// A market that moved past the step since it was pinned.
#[derive(Debug, Clone, PartialEq)]
pub struct Move {
    pub market: String,
    /// The pin it is measured from.
    pub from: Decimal,
    /// The price read.
    pub to: Decimal,
    /// The day's low where it fell, its high where it rose: the tape's
    /// 24-hour range, never short of the price read. `None` where the tape
    /// holds no range for the market.
    pub day: Option<Decimal>,
}

impl Move {
    /// The move in percent of the pin, signed.
    pub fn pct(&self) -> Decimal {
        (self.to - self.from) / self.from * Decimal::ONE_HUNDRED
    }

    /// Whether the price read is below the pin.
    pub fn fell(&self) -> bool {
        self.to < self.from
    }

    /// The move with the day's range `(high, low)`: the low kept where it
    /// fell, the high where it rose.
    pub fn in_range(mut self, range: Option<(Decimal, Decimal)>) -> Self {
        self.day = range.map(|(high, low)| if self.fell() { low.min(self.to) } else { high.max(self.to) });
        self
    }
}

/// Judge `quotes` against `held`, giving the moves to alert and the pins to
/// keep. Pins only markets in the watchlist; a watched market left unquoted,
/// or quoted at no price, keeps its pin. With move alerts off or nothing
/// watched, nothing is moved and no pin is kept.
pub fn judge(config: &Config, watchlist: &[String], held: &Pins, quotes: &HashMap<String, Quote>, now_ms: u64) -> (Vec<Move>, Pins) {
    let mut next = Pins::default();
    let mut moves = Vec::new();
    if !config.move_alerts {
        return (moves, next);
    }
    for market in watchlist {
        let pin = held.pins.get(market);
        let Some(last) = quotes.get(market).map(|q| q.last).filter(|p| *p > Decimal::ZERO) else {
            if let Some(pin) = pin {
                next.pins.insert(market.clone(), pin.clone());
            }
            continue;
        };
        let fresh = Pin { price: last, at_ms: now_ms };
        let kept = match pin {
            None => fresh,
            Some(pin) => {
                let m = Move {
                    market: market.clone(),
                    from: pin.price,
                    to: last,
                    day: None,
                };
                if m.pct().abs() >= config.move_pct {
                    moves.push(m);
                    fresh
                } else {
                    pin.clone()
                }
            }
        };
        next.pins.insert(market.clone(), kept);
    }
    (moves, next)
}

/// A percentage as the alert reads it: one decimal, unsigned: `1.3%`.
pub fn pct(d: Decimal) -> String {
    format!("{:.1}%", d.abs().round_dp_with_strategy(1, RoundingStrategy::MidpointAwayFromZero))
}

/// One line per market, in the watchlist's order:
/// `ETH up 1.3% to 3,412.5 (pinned 3,368.7), daily high 3,420`. A market that
/// fell gives the day's low; one with no range on the tape gives neither.
pub fn message(moves: &[Move]) -> Message {
    let up = moves.iter().filter(|m| m.to > m.from).count();
    let icon = match up {
        n if n == moves.len() => "▲",
        0 => "▼",
        _ => "↕",
    };
    moves.iter().fold(Message::new().icon(icon), |msg, m| {
        let pct_ = m.pct();
        let mut spans = vec![
            bold(m.market.clone()),
            text(if pct_.is_sign_negative() { " down " } else { " up " }),
            code(pct(pct_)),
            text(" to "),
            code(amount(m.to)),
            text(" (pinned "),
            code(amount(m.from)),
            text(")"),
        ];
        if let Some(day) = m.day {
            spans.push(text(if m.fell() { ", daily low " } else { ", daily high " }));
            spans.push(code(amount(day)));
        }
        msg.line(spans)
    })
}

/// The alert's plain text; see [`message`].
pub fn text_of(moves: &[Move]) -> String {
    message(moves).plain()
}

/// The one alert for a run's moves. It names the market when only one moved.
pub fn alert(moves: &[Move], now_ms: u64) -> Alert {
    let one = (moves.len() == 1).then(|| &moves[0]);
    Alert {
        id: format!("moves-{now_ms}"),
        kind: Kind::PriceMove,
        market: one.map_or(String::new(), |m| m.market.clone()),
        side: None,
        size: None,
        price: one.map(|m| m.to),
        event_ms: now_ms,
        detected_ms: now_ms,
        late: false,
        text: String::new(),
        html: None,
        account: None,
        standing: None,
    }
    .with_message(&message(moves))
}

#[derive(Debug)]
pub struct Outcome {
    /// None when nothing moved.
    pub alert: Option<Alert>,
    pub pins: Pins,
    /// Whether `pins` differ from those saved, so `moves.json` is written.
    pub changed: bool,
}

/// One run. Saves nothing; see [`commit`]. Asks galata-markets nothing while move
/// alerts are off or nothing is watched.
pub async fn run(galata: &check::Markets, paths: &Paths, now_ms: u64) -> Result<Outcome, CheckError> {
    let config = check::load_config(paths)?;
    let held: Pins = files::read_json(&paths.moves())?.unwrap_or_default();
    let watchlist = if config.move_alerts { crate::watched::read(galata, paths).await? } else { Vec::new() };
    let quotes = if !watchlist.is_empty() {
        markets::quotes(&galata.client()?, &watchlist, false, now_ms).await?
    } else {
        HashMap::new()
    };
    let (judged, pins) = judge(&config, &watchlist, &held, &quotes, now_ms);
    // The day's range is asked only of a market that moved, and a move is
    // alerted without it where the tape cannot give one. The moved markets
    // are asked together, in their order, as the update's are.
    let moves: Vec<_> = if judged.is_empty() {
        Vec::new()
    } else {
        let client = galata.client()?;
        use futures_util::{StreamExt, stream};
        let client = &client;
        stream::iter(judged)
            .map(|m| async move {
                let range = source::range(client, &m.market, now_ms.saturating_sub(DAY_MS), now_ms).await.unwrap_or(None);
                m.in_range(range)
            })
            .buffered(markets::AT_ONCE)
            .collect()
            .await
    };
    Ok(Outcome {
        alert: (!moves.is_empty()).then(|| alert(&moves, now_ms)),
        changed: pins != held,
        pins,
    })
}

/// Record the run: the alert first, then `moves.json`. Failing between the
/// two leaves the old pins, so the move is alerted again, not lost.
pub fn commit(paths: &Paths, outcome: &Outcome) -> io::Result<()> {
    if let Some(a) = &outcome.alert {
        files::append_line(&paths.alerts(), a)?;
    }
    if outcome.changed {
        files::write_json(&paths.moves(), &outcome.pins)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;
    use serde_json::json;

    fn cfg(watchlist: &[&str], extra: serde_json::Value) -> Config {
        let mut doc = json!({
            "telegram_chat": "1",
            "watchlist": watchlist
        });
        for (k, v) in extra.as_object().unwrap() {
            doc[k] = v.clone();
        }
        config::check(&doc).unwrap().config
    }

    /// The shared watchlist, as a check reads it.
    fn list(markets: &[&str]) -> Vec<String> {
        markets.iter().map(|m| m.to_string()).collect()
    }

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn quotes(rows: &[(&str, &str)]) -> HashMap<String, Quote> {
        rows.iter()
            .map(|(m, p)| ((*m).to_string(), Quote { last: d(p), prev_day: None, high: None, low: None }))
            .collect()
    }

    fn pinned(rows: &[(&str, &str)]) -> Pins {
        Pins {
            pins: rows.iter().map(|(m, p)| ((*m).to_string(), Pin { price: d(p), at_ms: 0 })).collect(),
        }
    }

    fn pin_of(p: &Pins, market: &str) -> Option<String> {
        p.pins.get(market).map(|p| p.price.to_string())
    }

    #[test]
    fn a_market_is_pinned_silently_on_its_first_reading() {
        let (c, w) = (cfg(&["SOL"], json!({})), list(&["SOL"]));
        let (moves, pins) = judge(&c, &w, &Pins::default(), &quotes(&[("SOL", "182.40")]), 7);
        assert!(moves.is_empty());
        assert_eq!(pins.pins["SOL"], Pin { price: d("182.40"), at_ms: 7 });
    }

    #[test]
    fn a_rise_and_a_fall_past_the_step_are_alerted_and_re_pinned() {
        let (c, w) = (cfg(&["ETH", "BTC"], json!({})), list(&["ETH", "BTC"]));
        let held = pinned(&[("ETH", "3368.7"), ("BTC", "61000")]);
        let (moves, pins) = judge(&c, &w, &held, &quotes(&[("ETH", "3412.5"), ("BTC", "60350")]), 1);
        assert_eq!(text_of(&moves), "ETH up 1.3% to 3,412.5 (pinned 3,368.7)\nBTC down 1.1% to 60,350 (pinned 61,000)");
        assert_eq!((pin_of(&pins, "ETH").unwrap(), pin_of(&pins, "BTC").unwrap()), ("3412.5".into(), "60350".into()));
    }

    #[test]
    fn inside_the_step_nothing_is_sent_and_the_pin_stays() {
        let (c, w) = (cfg(&["BTC"], json!({})), list(&["BTC"]));
        let held = pinned(&[("BTC", "61000")]);
        let (moves, pins) = judge(&c, &w, &held, &quotes(&[("BTC", "61500")]), 1);
        assert!(moves.is_empty());
        assert_eq!(pins, held, "the pin keeps its price and time");
    }

    #[test]
    fn a_steady_trend_is_told_step_by_step_and_a_move_back_too() {
        let (c, w) = (cfg(&["ETH"], json!({})), list(&["ETH"]));
        let mut pins = pinned(&[("ETH", "3000")]);
        let mut alerted = Vec::new();
        for price in ["3031", "3050", "3062", "2999"] {
            let (moves, next) = judge(&c, &w, &pins, &quotes(&[("ETH", price)]), 1);
            alerted.extend(moves.iter().map(|m| text_of(std::slice::from_ref(m))));
            pins = next;
        }
        assert_eq!(
            alerted,
            [
                "ETH up 1.0% to 3,031 (pinned 3,000)",
                "ETH up 1.0% to 3,062 (pinned 3,031)",
                "ETH down 2.1% to 2,999 (pinned 3,062)",
            ]
        );
    }

    #[test]
    fn a_jump_is_one_move_of_its_whole_size() {
        let (c, w) = (cfg(&["SOL"], json!({})), list(&["SOL"]));
        let (moves, pins) = judge(&c, &w, &pinned(&[("SOL", "180")]), &quotes(&[("SOL", "184.86")]), 1);
        assert_eq!(text_of(&moves), "SOL up 2.7% to 184.86 (pinned 180)");
        assert_eq!(pin_of(&pins, "SOL").as_deref(), Some("184.86"));
    }

    #[test]
    fn a_wider_step_holds_a_smaller_move() {
        let (c, w) = (cfg(&["ETH"], json!({"move_pct": "2"})), list(&["ETH"]));
        let (moves, _) = judge(&c, &w, &pinned(&[("ETH", "3000")]), &quotes(&[("ETH", "3045")]), 1);
        assert!(moves.is_empty());
    }

    #[test]
    fn a_market_leaving_the_watchlist_loses_its_pin() {
        let held = pinned(&[("ETH", "3000"), ("BTC", "61000")]);
        let (_, pins) = judge(&cfg(&["BTC"], json!({})), &list(&["BTC"]), &held, &quotes(&[("BTC", "61000")]), 1);
        assert_eq!(pin_of(&pins, "ETH"), None);
        let (moves, pins) = judge(&cfg(&["BTC", "ETH"], json!({})), &list(&["BTC", "ETH"]), &pins, &quotes(&[("BTC", "61000"), ("ETH", "3400")]), 2);
        assert!(moves.is_empty(), "added back: pinned afresh");
        assert_eq!(pin_of(&pins, "ETH").as_deref(), Some("3400"));
    }

    #[test]
    fn a_watched_market_left_unquoted_or_at_no_price_keeps_its_pin() {
        let (c, w) = (cfg(&["BTC", "ETH", "NEW"], json!({})), list(&["BTC", "ETH", "NEW"]));
        let held = pinned(&[("BTC", "61000"), ("ETH", "3000")]);
        let (moves, pins) = judge(&c, &w, &held, &quotes(&[("ETH", "0")]), 1);
        assert!(moves.is_empty());
        assert_eq!(pins, held, "BTC unquoted, ETH at zero, NEW never pinned");
    }

    #[test]
    fn switched_off_nothing_is_moved_and_no_pin_kept() {
        let (c, w) = (cfg(&["BTC"], json!({"move_alerts": false})), list(&["BTC"]));
        let (moves, pins) = judge(&c, &w, &pinned(&[("BTC", "60000")]), &quotes(&[("BTC", "70000")]), 1);
        assert!(moves.is_empty() && pins.pins.is_empty());
    }

    #[test]
    fn the_message_has_an_icon_for_its_direction_and_figures_in_monospace() {
        let up = Move { market: "ETH".into(), from: d("3368.7"), to: d("3412.5"), day: None };
        let down = Move { market: "BTC".into(), from: d("61000"), to: d("60350"), day: None };
        let html = message(std::slice::from_ref(&up)).html();
        assert_eq!(html, "▲ <b>ETH</b> up <code>1.3%</code> to <code>3,412.5</code> (pinned <code>3,368.7</code>)");
        assert!(message(std::slice::from_ref(&down)).html().starts_with("▼ "));
        assert!(message(&[up.clone(), down]).html().starts_with("↕ "));

        let one = alert(std::slice::from_ref(&up), 9);
        assert_eq!((one.id.as_str(), one.kind, one.market.as_str(), one.price), ("moves-9", Kind::PriceMove, "ETH", Some(d("3412.5"))));
        let two = alert(&[up.clone(), up], 9);
        assert_eq!((two.market.as_str(), two.price), ("", None), "several markets: none named");
    }

    #[test]
    fn a_fall_gives_the_days_low_and_a_rise_its_high() {
        let range = Some((d("3420"), d("3300")));
        let up = Move { market: "ETH".into(), from: d("3368.7"), to: d("3412.5"), day: None }.in_range(range);
        let down = Move { market: "BTC".into(), from: d("61000"), to: d("60350"), day: None }.in_range(Some((d("62000"), d("60210"))));
        assert_eq!(text_of(&[up.clone(), down]), "ETH up 1.3% to 3,412.5 (pinned 3,368.7), daily high 3,420\nBTC down 1.1% to 60,350 (pinned 61,000), daily low 60,210");
        assert!(message(&[up]).html().ends_with(", daily high <code>3,420</code>"));
        // A range short of the price read is stretched to it.
        let beyond = Move { market: "BTC".into(), from: d("61000"), to: d("60350"), day: None }.in_range(Some((d("62000"), d("60400"))));
        assert_eq!(beyond.day, Some(d("60350")));
        // No range on the tape: the line as it was.
        let none = Move { market: "BTC".into(), from: d("61000"), to: d("60350"), day: None }.in_range(None);
        assert_eq!(text_of(&[none]), "BTC down 1.1% to 60,350 (pinned 61,000)");
    }

    #[test]
    fn a_market_name_cannot_break_the_markup() {
        let m = Move { market: "x<b>:A&B".into(), from: d("1"), to: d("2"), day: None };
        assert!(message(&[m]).html().contains("<b>x&lt;b&gt;:A&amp;B</b>"));
    }

    #[test]
    fn percentages_read_with_one_decimal_rounded_half_away() {
        assert_eq!(pct(d("1.25")), "1.3%");
        assert_eq!(pct(d("-1.25")), "1.3%");
        assert_eq!(pct(d("3")), "3.0%");
    }
}
