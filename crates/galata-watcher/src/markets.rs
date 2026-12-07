//! The market update: every ten minutes, day and night, each
//! watched market's last price, its change over 24 hours, and how far it
//! sits below its 24-hour high and above its 24-hour low.
//!
//! The markets are the configuration's `watchlist`, which galata-desk keeps
//! equal to its own. The lane asks every ten minutes; an update is due
//! as the PnL summary is (see [`crate::pnl::slot_due`]), at :00, :10, :20
//! and so on, and never while the watchlist is empty or the update is
//! switched off. A slot missed is never sent late.
//!
//! It asks galata-markets for market figures only, nothing about any
//! account: each market's price now from the market window, and a day ago
//! and its 24-hour range from the tape. Those reads go out together, a
//! few markets at a time (see [`quotes`]), so an update waits on its slowest
//! market, not on the sum of them. It keeps its own `markets.json`, so it never writes
//! another mode's state.

use std::collections::{BTreeMap, HashMap};
use std::io;

use rust_decimal::Decimal;

use crate::alert::{Alert, Kind, amount};
use crate::check::{self, CheckError};
use crate::client::{Client, ClientError};
use crate::daypnl::DAY_MS;
use crate::source;
use crate::config::Config;
use crate::files::{self, Paths};
use crate::message::{Align, Fit, Message, bold};
use crate::pnl::{Sent, Slot, WIDTH, slot_due};

/// Minutes between updates.
pub const EVERY_MIN: i8 = 10;

#[derive(Debug)]
pub struct Outcome {
    pub alert: Alert,
    pub sent: Sent,
}

/// The slot an update is due for at `now_ms`, if one is due. None while the
/// update is switched off or no market is watched.
pub fn due(config: &Config, watchlist: &[String], sent: &Sent, now_ms: u64) -> Option<Slot> {
    if watchlist.is_empty() {
        return None;
    }
    slot(config, sent, now_ms)
}

/// The slot due at `now_ms` while the update is switched on, whatever is
/// watched: asked before the watchlist is read, so a slot already sent asks
/// galata-markets nothing.
fn slot(config: &Config, sent: &Sent, now_ms: u64) -> Option<Slot> {
    if !config.market_update {
        return None;
    }
    slot_due(&config.digest.zone, EVERY_MIN, sent, now_ms)
}

/// A market's price now, a day ago, and its range over the day.
#[derive(Debug, Clone, PartialEq)]
pub struct Quote {
    /// The mid price, or the mark where there is no mid: the "last"
    /// galata-desk's tiles show.
    pub last: Decimal,
    /// The price 24 hours ago, where the tape holds one.
    pub prev_day: Option<Decimal>,
    /// The highest and lowest price of the tape's hour bars over the last
    /// 24 hours, where it holds any.
    pub high: Option<Decimal>,
    pub low: Option<Decimal>,
}

impl Quote {
    /// The change over 24 hours, in percent.
    pub fn change_pct(&self) -> Option<Decimal> {
        let then = self.prev_day.filter(|p| !p.is_zero())?;
        Some((self.last - then) / then * Decimal::ONE_HUNDRED)
    }

    /// How far the last is below the 24-hour high, in percent: zero or less.
    /// The high is never below the last, whatever the bars say.
    pub fn high_pct(&self) -> Option<Decimal> {
        let high = self.high?.max(self.last);
        (!high.is_zero()).then(|| (self.last - high) / high * Decimal::ONE_HUNDRED)
    }

    /// How far the last is above the 24-hour low, in percent: zero or more.
    /// The low is never above the last, whatever the bars say.
    pub fn low_pct(&self) -> Option<Decimal> {
        let low = self.low?.min(self.last);
        (!low.is_zero()).then(|| (self.last - low) / low * Decimal::ONE_HUNDRED)
    }
}

/// A quote for each of `markets` galata-markets serves, by market: its
/// price now from the market window, and with `day_ago`, its price 24 hours
/// before `now_ms` and its range since then, from the tape. A market it
/// does not serve is left out.
///
/// **The markets are asked together**, [`AT_ONCE`] at a time, and a
/// market's day-old price and range together too: the update waits for the
/// slowest market rather than the sum of them. The first read that fails
/// fails the whole, as one after another did.
pub async fn quotes(client: &Client, markets: &[String], day_ago: bool, now_ms: u64) -> Result<HashMap<String, Quote>, ClientError> {
    use futures_util::{StreamExt, TryStreamExt, stream};

    let prices = source::prices(client, markets, None).await?;
    let lasts = prices.into_iter().filter_map(|(market, p)| Some((market, p.price?.value)));
    if !day_ago {
        return Ok(lasts.map(|(market, last)| (market, Quote { last, prev_day: None, high: None, low: None })).collect());
    }
    let then = now_ms.saturating_sub(DAY_MS);
    stream::iter(lasts)
        .map(|(market, last)| async move {
            let (prev_day, range) =
                futures_util::future::try_join(source::close_at(client, &market, then), source::range(client, &market, then, now_ms)).await?;
            let (high, low) = range.map_or((None, None), |(h, l)| (Some(h), Some(l)));
            Ok::<_, ClientError>((market, Quote { last, prev_day, high, low }))
        })
        .buffer_unordered(AT_ONCE)
        .try_collect()
        .await
}

/// How many markets' figures are asked of galata-markets at once.
pub const AT_ONCE: usize = 8;

/// A percentage as a person reads it, signed and to `places`, its unit in
/// the column's header: `+0.29`, `-2.3`. A zero reads `+`.
pub fn signed(d: Decimal, places: u32) -> String {
    let r = d.round_dp(places);
    let sign = if r.is_sign_negative() && !r.is_zero() { "-" } else { "+" };
    format!("{sign}{:.*}", places as usize, r.abs())
}

/// A change in percent, kept to five characters: `places` decimals under
/// ten percent, one fewer from ten, two fewer from a hundred. `-9.80`,
/// `-13.9`, `+120`.
pub fn pct(d: Decimal, places: u32) -> String {
    let size = d.abs().round_dp(places);
    let fewer = if size >= Decimal::from(100) {
        2
    } else if size >= Decimal::from(10) {
        1
    } else {
        0
    };
    signed(d, places.saturating_sub(fewer))
}

/// The last price to five significant figures, and never fewer than its
/// whole part: `44,732`, `1,405.4`, `1.0853`. A row must fit a phone.
pub fn last(d: Decimal) -> String {
    let half_up = rust_decimal::RoundingStrategy::MidpointAwayFromZero;
    let rounded = if d.abs() >= Decimal::from(10_000) {
        d.round_dp_with_strategy(0, half_up)
    } else {
        d.round_sf_with_strategy(5, half_up).unwrap_or(d)
    };
    amount(rounded)
}

/// Each market's name in the update: `xyz:NVDA` reads `NVDA`, unless
/// another watched market would then read the same, when both keep their
/// full names.
pub fn display_names(markets: &[String]) -> Vec<String> {
    let short = |m: &str| m.strip_prefix("xyz:").unwrap_or(m).to_string();
    markets
        .iter()
        .map(|m| {
            let s = short(m);
            let clash = markets.iter().filter(|o| short(o) == s).count() > 1;
            if clash { m.clone() } else { s }
        })
        .collect()
}

/// The asset classes the update groups markets under, in the update's order.
pub const CLASSES: [&str; 7] = ["Crypto", "Indices", "Stocks", "Rates", "FX", "Commodities", "Other"];

/// trade[XYZ] markets that are not single stocks, by class. Any other `xyz:`
/// market is a stock; `market_classes` in the configuration says otherwise.
const XYZ: [(&str, &[&str]); 4] = [
    ("Indices", &["SP500", "XYZ100"]),
    ("Rates", &["TLT"]),
    ("FX", &["EUR", "JPY", "GBP"]),
    ("Commodities", &["CL", "BRENTOIL", "GOLD", "SILVER"]),
];

/// A market's asset class: the configuration's, where it names one, else
/// the built-in one. A main-dex market is crypto, a `para:` market rates, an
/// `xyz:` market a stock unless [`XYZ`] says otherwise, and a market of any
/// other dex other.
pub fn class_of(market: &str, chosen: &BTreeMap<String, String>) -> &'static str {
    if let Some(class) = chosen.get(market).and_then(|c| CLASSES.into_iter().find(|k| k == c)) {
        return class;
    }
    match market.split_once(':') {
        None => "Crypto",
        Some(("para", _)) => "Rates",
        Some(("xyz", name)) => XYZ.iter().find(|(_, names)| names.contains(&name)).map_or("Stocks", |(class, _)| class),
        Some(_) => "Other",
    }
}

/// The update: a header row, then the watched markets grouped by asset
/// class, in [`CLASSES`]' order: each class's name on a row of its own, then
/// one row per market of it, in the watchlist's order. A class nothing is
/// watched in is left out. A market without a quote reads `n/a` throughout;
/// one without a day-old price, or without bars over the day, reads `n/a`
/// there.
pub fn message(time: &str, markets: &[String], quotes: &HashMap<String, Quote>, chosen: &BTreeMap<String, String>) -> Message {
    let na = || "n/a".to_string();
    let header = ["", "last", "24h%", "H%", "L%"].map(String::from).to_vec();
    let named: Vec<(&String, String)> = markets.iter().zip(display_names(markets)).collect();
    let row = |m: &String, name: &String| {
        let quote = quotes.get(m);
        vec![
            name.clone(),
            quote.map_or_else(na, |q| last(q.last)),
            quote.and_then(Quote::change_pct).map_or_else(na, |d| pct(d, 2)),
            quote.and_then(Quote::high_pct).map_or_else(na, |d| pct(d, 1)),
            quote.and_then(Quote::low_pct).map_or_else(na, |d| pct(d, 1)),
        ]
    };
    let mut rows = vec![header];
    for class in CLASSES {
        let of: Vec<&(&String, String)> = named.iter().filter(|(m, _)| class_of(m, chosen) == class).collect();
        if of.is_empty() {
            continue;
        }
        rows.push(vec![class.to_string()]);
        rows.extend(of.into_iter().map(|(m, name)| row(m, name)));
    }
    Message::new()
        .icon("📈")
        .line(vec![bold(format!("Markets, {time}"))])
        // One space apart, as the PnL summary's: Telegram's quote mark takes
        // the first line's last characters, and the header must still fit.
        // A row that would still be too wide has its market's name cut.
        .table_fit(
            rows,
            &[Align::Left, Align::Right, Align::Right, Align::Right, Align::Right],
            1,
            Fit { width: WIDTH, shrink: 0 },
        )
}

/// The update's plain text; see [`message`].
pub fn text(time: &str, markets: &[String], quotes: &HashMap<String, Quote>, chosen: &BTreeMap<String, String>) -> String {
    message(time, markets, quotes, chosen).plain()
}

/// The update, if one is due. Saves nothing; see [`commit`].
pub async fn run(galata: &check::Markets, paths: &Paths, now_ms: u64) -> Result<Option<Outcome>, CheckError> {
    let config = check::load_config(paths)?;
    let sent: Sent = files::read_json(&paths.markets())?.unwrap_or_default();
    if slot(&config, &sent, now_ms).is_none() {
        return Ok(None);
    }
    let watchlist = crate::watched::read(galata, paths).await?;
    let Some(slot) = due(&config, &watchlist, &sent, now_ms) else {
        return Ok(None);
    };
    let quotes = quotes(&galata.client()?, &watchlist, true, now_ms).await?;
    let body = message(&slot.time, &watchlist, &quotes, &config.market_classes);
    Ok(Some(Outcome {
        alert: Alert {
            id: format!("markets-{}", slot.id),
            kind: Kind::MarketUpdate,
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

/// Record the update as sent: the alert first, then `markets.json`.
pub fn commit(paths: &Paths, outcome: &Outcome) -> io::Result<()> {
    files::append_line(&paths.alerts(), &outcome.alert)?;
    files::write_json(&paths.markets(), &outcome.sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;
    use jiff::Timestamp;
    use serde_json::json;

    fn cfg(watchlist: &[&str]) -> Config {
        config::check(&json!({
            "telegram_chat": "1",
            "digest": {"time": "07:00", "zone": "Europe/London"},
            "watchlist": watchlist
        }))
        .unwrap()
        .config
    }

    /// The shared watchlist, as a check would read it.
    fn btc() -> Vec<String> {
        vec!["BTC".to_string()]
    }

    fn ms(rfc3339: &str) -> u64 {
        rfc3339.parse::<Timestamp>().unwrap().as_millisecond() as u64
    }

    fn due_id(c: &Config, sent: &Sent, at: &str) -> Option<String> {
        due(c, &btc(), sent, ms(at)).map(|s| s.id)
    }

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn quote(last: &str, prev: Option<&str>) -> Quote {
        Quote {
            last: d(last),
            prev_day: prev.map(d),
            high: None,
            low: None,
        }
    }

    fn ranged(last: &str, prev: Option<&str>, high: &str, low: &str) -> Quote {
        Quote {
            high: Some(d(high)),
            low: Some(d(low)),
            ..quote(last, prev)
        }
    }

    #[test]
    fn slots_fall_every_ten_minutes_day_and_night() {
        // London is UTC+0 in November.
        let c = cfg(&["BTC"]);
        let none = Sent::default();
        for (at, slot) in [
            ("2026-11-20T14:00:05Z", "2026-11-20T14:00"),
            ("2026-11-20T14:10:05Z", "2026-11-20T14:10"),
            ("2026-11-20T14:20:05Z", "2026-11-20T14:20"),
            ("2026-11-20T14:50:05Z", "2026-11-20T14:50"),
            ("2026-11-20T23:00:05Z", "2026-11-20T23:00"),
            ("2026-11-21T00:50:05Z", "2026-11-21T00:50"),
            ("2026-11-21T01:00:05Z", "2026-11-21T01:00"),
            ("2026-11-21T04:20:05Z", "2026-11-21T04:20"),
            ("2026-11-21T04:30:05Z", "2026-11-21T04:30"),
        ] {
            assert_eq!(due_id(&c, &none, at).as_deref(), Some(slot), "{at}");
        }
        assert_eq!(due(&c, &btc(), &none, ms("2026-11-20T14:47:00Z")).unwrap().time, "14:40");
    }

    #[test]
    fn a_slot_is_sent_once() {
        // Ten-minute slots never outlast the grace, so none is ever skipped.
        let c = cfg(&["BTC"]);
        let sent = Sent {
            last_slot: Some("2026-11-20T14:10".into()),
            last_ms: Some(0),
        };
        assert_eq!(due_id(&c, &sent, "2026-11-20T14:18:00Z"), None, "already sent");
        assert_eq!(due_id(&c, &sent, "2026-11-20T14:20:00Z").as_deref(), Some("2026-11-20T14:20"));
    }

    #[test]
    fn nothing_is_due_switched_off_or_with_nothing_watched() {
        let at = ms("2026-11-20T14:15:05Z");
        let mut c = cfg(&["BTC"]);
        assert!(due(&c, &btc(), &Sent::default(), at).is_some());
        c.market_update = false;
        assert!(due(&c, &btc(), &Sent::default(), at).is_none());
        assert!(due(&cfg(&[]), &[], &Sent::default(), at).is_none());
    }

    #[test]
    fn a_change_is_signed_and_to_its_places_without_a_unit() {
        assert_eq!(signed(d("0.2932"), 2), "+0.29");
        assert_eq!(signed(d("-2.335"), 2), "-2.34");
        assert_eq!(signed(d("-0.004"), 2), "+0.00");
        assert_eq!(signed(d("12"), 2), "+12.00");
        assert_eq!(signed(d("-0.93"), 1), "-0.9");
        assert_eq!(signed(d("2.494"), 1), "+2.5");
        assert_eq!(signed(d("-0.04"), 1), "+0.0");
        assert_eq!(quote("110", Some("100")).change_pct(), Some(d("10")));
        assert_eq!(quote("110", None).change_pct(), None);
        assert_eq!(quote("110", Some("0")).change_pct(), None);
    }

    #[test]
    fn the_range_reads_distance_below_the_high_and_above_the_low() {
        let btc = ranged("60381.5", Some("59277.0"), "60950.5", "58912.0");
        assert_eq!(btc.change_pct().map(|x| signed(x, 2)).as_deref(), Some("+1.86"));
        assert_eq!(btc.high_pct().map(|x| signed(x, 1)).as_deref(), Some("-0.9"));
        assert_eq!(btc.low_pct().map(|x| signed(x, 1)).as_deref(), Some("+2.5"));
        // A last past the bars widens the range: never above the high.
        let above = ranged("60950", None, "60900", "58000");
        assert_eq!(above.high_pct(), Some(Decimal::ZERO));
        assert_eq!(above.high_pct().map(|x| signed(x, 1)).as_deref(), Some("+0.0"));
        let below = ranged("57000", None, "60900", "58000");
        assert_eq!(below.low_pct(), Some(Decimal::ZERO));
        assert_eq!(quote("1", None).high_pct(), None, "no bars, no range");
        assert_eq!(ranged("0", None, "0", "0").high_pct(), None);
        assert_eq!(ranged("0", None, "0", "0").low_pct(), None);
    }

    #[test]
    fn the_xyz_prefix_is_dropped_unless_two_markets_would_read_alike() {
        let names = |m: &[&str]| display_names(&m.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(names(&["xyz:NVDA", "BTC"]), ["NVDA", "BTC"]);
        assert_eq!(names(&["GOLD", "xyz:GOLD", "xyz:CL"]), ["GOLD", "xyz:GOLD", "CL"]);
    }

    #[test]
    fn a_market_is_classed_by_its_dex_and_name_unless_the_configuration_says_otherwise() {
        let none = BTreeMap::new();
        for (market, class) in [
            ("BTC", "Crypto"),
            ("SOL", "Crypto"),
            ("xyz:SP500", "Indices"),
            ("xyz:XYZ100", "Indices"),
            ("xyz:NVDA", "Stocks"),
            ("xyz:ANT", "Stocks"),
            ("xyz:TLT", "Rates"),
            ("para:10Y", "Rates"),
            ("xyz:EUR", "FX"),
            ("xyz:CL", "Commodities"),
            ("xyz:BRENTOIL", "Commodities"),
            ("xyz:GOLD", "Commodities"),
            ("flx:GOLD", "Other"),
        ] {
            assert_eq!(class_of(market, &none), class, "{market}");
        }
        let chosen = BTreeMap::from([("xyz:TLT".to_string(), "Stocks".to_string()), ("BTC".to_string(), "Bonds".to_string())]);
        assert_eq!(class_of("xyz:TLT", &chosen), "Stocks");
        assert_eq!(class_of("BTC", &chosen), "Crypto", "a class the update does not know is not used");
    }

    #[test]
    fn markets_are_grouped_by_class_and_in_the_watchlists_order_within_one() {
        let markets: Vec<String> = ["xyz:NVDA", "xyz:GOLD", "BTC", "xyz:AMD", "ETH"].map(String::from).to_vec();
        let quotes = HashMap::from([
            ("BTC".to_string(), quote("64798.5", Some("64609.0"))),
            ("ETH".to_string(), quote("2400", Some("2400"))),
            ("xyz:NVDA".to_string(), quote("157.615", Some("161.37"))),
            ("xyz:AMD".to_string(), quote("427.46", Some("455.46"))),
            ("xyz:GOLD".to_string(), quote("3753.6", Some("3803"))),
        ]);
        assert_eq!(
            text("17:50", &markets, &quotes, &BTreeMap::new()),
            "Markets, 17:50\nlast 24h% H% L%\n\
             Crypto\nBTC 64,799 +0.29 n/a n/a\nETH 2,400 +0.00 n/a n/a\n\
             Stocks\nNVDA 157.62 -2.33 n/a n/a\nAMD 427.46 -6.15 n/a n/a\n\
             Commodities\nGOLD 3,753.6 -1.30 n/a n/a"
        );
        let chosen = BTreeMap::from([("xyz:GOLD".to_string(), "Other".to_string())]);
        assert!(text("17:50", &markets, &quotes, &chosen).ends_with("\nOther\nGOLD 3,753.6 -1.30 n/a n/a"));
    }

    #[test]
    fn each_watched_market_reads_last_change_and_range_under_its_class() {
        let markets: Vec<String> = ["xyz:NVDA", "BTC", "GONE", "NEW"].map(String::from).to_vec();
        let quotes = HashMap::from([
            ("BTC".to_string(), ranged("64798.5", Some("64609.0"), "65400", "63900")),
            ("xyz:NVDA".to_string(), ranged("157.615", Some("161.37"), "162.0", "156.9")),
            ("NEW".to_string(), quote("1.5", None)),
        ]);
        let m = message("14:15", &markets, &quotes, &BTreeMap::new());
        assert_eq!(
            m.plain(),
            "Markets, 14:15\nlast 24h% H% L%\nCrypto\nBTC 64,799 +0.29 -0.9 +1.4\nGONE n/a n/a n/a n/a\nNEW 1.5 n/a n/a n/a\nStocks\nNVDA 157.62 -2.33 -2.7 +0.5"
        );
        assert_eq!(
            m.html(),
            "📈 <b>Markets, 14:15</b>\n\
             <blockquote><code>       last  24h%   H%   L%</code>\n\
             <code>Crypto</code>\n\
             <code>BTC  64,799 +0.29 -0.9 +1.4</code>\n\
             <code>GONE    n/a   n/a  n/a  n/a</code>\n\
             <code>NEW     1.5   n/a  n/a  n/a</code>\n\
             <code>Stocks</code>\n\
             <code>NVDA 157.62 -2.33 -2.7 +0.5</code></blockquote>"
        );
    }

    #[test]
    fn a_days_rout_still_fits_one_line_a_market() {
        let markets: Vec<String> = ["BTC", "ETH", "xyz:BRENTOIL", "para:10Y", "xyz:EUR", "xyz:AVERYLONGNAME"].map(String::from).to_vec();
        let quotes = HashMap::from([
            ("BTC".to_string(), ranged("44731.5", Some("51934.0"), "52750", "41727")),
            ("ETH".to_string(), ranged("1405.35", Some("1558.04"), "1597", "1322.1")),
            ("xyz:BRENTOIL".to_string(), ranged("91.2805", Some("92.342"), "92.58", "89.84")),
            ("para:10Y".to_string(), ranged("5.0205", Some("5.0686"), "5.0763", "5.0055")),
            ("xyz:EUR".to_string(), ranged("1.08525", Some("1.08168"), "1.0885", "1.0788")),
            ("xyz:AVERYLONGNAME".to_string(), ranged("123456.75", Some("50000"), "123456.75", "50000")),
        ]);
        let m = message("06:20", &markets, &quotes, &BTreeMap::new());
        assert_eq!(
            m.html(),
            "📈 <b>Markets, 06:20</b>\n\
             <blockquote><code>            last  24h%   H%   L%</code>\n\
             <code>Crypto</code>\n\
             <code>BTC       44,732 -13.9  -15 +7.2</code>\n\
             <code>ETH      1,405.4 -9.80  -12 +6.3</code>\n\
             <code>Stocks</code>\n\
             <code>AVERYLO… 123,457  +147 +0.0 +147</code>\n\
             <code>Rates</code>\n\
             <code>para:10Y  5.0205 -0.95 -1.1 +0.3</code>\n\
             <code>FX</code>\n\
             <code>EUR       1.0853 +0.33 -0.3 +0.6</code>\n\
             <code>Commodities</code>\n\
             <code>BRENTOIL  91.281 -1.15 -1.4 +1.6</code></blockquote>"
        );
        for row in m.html().lines().skip(1) {
            let inner = row.trim_start_matches("<blockquote>").trim_end_matches("</blockquote>");
            let inner = inner.trim_start_matches("<code>").trim_end_matches("</code>");
            assert!(inner.chars().count() <= WIDTH, "{inner:?} is wider than {WIDTH}");
        }
    }
}
