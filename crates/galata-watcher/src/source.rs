//! What the scheduled modes read, from galata-markets (`move-watcher-onto-
//! markets`, design D4): prices now and since a moment, a price a day ago,
//! and each watched account's positions, open orders, fills, funding and PnL
//! history. Nothing here asks a venue.
//!
//! | Read | Asks galata-markets |
//! |---|---|
//! | [`prices`] | `/v1/prices?venue&tickers[&since]` |
//! | [`close_at`] | `/v1/candles?…&period=1m&format=json` over the hour before, else `period=1h` |
//! | [`range`] | `/v1/candles?…&period=1h&format=json` over the window |
//! | [`positions`], [`open_orders`] | each account's `now` |
//! | [`fills`], [`funding`], [`pnl_points`] | each account's history of the kind |
//!
//! **Markets are Hyperliquid's.** The watchlist and call levels name
//! Hyperliquid markets, `BTC` or `xyz:NVDA`; galata-markets names the latter
//! by its ticker alone, `NVDA`, which is unique within the venue. Derive's
//! market prices wait for Derive capture.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde::Deserialize;

use crate::alert::Side;
use crate::client::{self, AccountRef, Client, ClientError, Row};
use crate::stream::Trigger;

/// The venue whose markets the watchlist and levels name.
pub const MARKETS_VENUE: &str = "hyperliquid";
/// Derive, whose accounts are read by subaccount.
pub const DERIVE: &str = "derive-xyz";

const HOUR_MS: u64 = 60 * 60 * 1000;

/// A mark older than this is not used (`hyperliquid-marks-from-market-prices`).
pub const MARK_FRESH_MS: u64 = 5 * 60 * 1000;

/// A market as galata-markets names it: `xyz:NVDA` is `NVDA`.
pub fn ticker_of(market: &str) -> &str {
    market.split_once(':').map_or(market, |(_, t)| t)
}

/// A value and when it was seen.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Seen {
    #[serde(with = "rust_decimal::serde::str")]
    pub value: Decimal,
    pub at_micros: i64,
}

/// One market's prices: its price now (the mid, else the mark), the venue's
/// mark on its own, and with a `since`, its high and low since then.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Price {
    pub price: Option<Seen>,
    /// The venue's mark: what liquidation is judged against, and what a
    /// position is valued at. Hyperliquid's account answer carries none.
    #[serde(default)]
    pub mark: Option<Seen>,
    #[serde(default)]
    pub high: Option<Seen>,
    #[serde(default)]
    pub low: Option<Seen>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct PricesAnswer {
    #[serde(default)]
    prices: BTreeMap<String, Price>,
}

#[derive(Debug, Clone, Deserialize)]
struct WatchlistAnswer {
    #[serde(default)]
    entries: Vec<WatchlistRow>,
}

#[derive(Debug, Clone, Deserialize)]
struct WatchlistRow {
    venue: String,
    #[serde(default)]
    dex: Option<String>,
    ticker: String,
    kind: String,
}

/// **The shared watchlist's markets** (`price-move-alerts`), in its order, as
/// the watcher names them: Hyperliquid's perpetuals, `BTC` or `xyz:NVDA`.
/// Options are not checked for moves, and another venue's markets wait for
/// its prices.
pub async fn watchlist(client: &Client) -> Result<Vec<String>, ClientError> {
    let answer: WatchlistAnswer = client.get_json("/v1/watchlist", &[]).await?;
    Ok(markets_of(&answer.entries))
}

fn markets_of(rows: &[WatchlistRow]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for row in rows {
        if row.venue != MARKETS_VENUE || row.kind != "perpetual" {
            continue;
        }
        let market = match &row.dex {
            Some(dex) => format!("{dex}:{}", row.ticker),
            None => row.ticker.clone(),
        };
        if !out.contains(&market) {
            out.push(market);
        }
    }
    out
}

/// Each of `markets`' prices, by the market as the watcher names it. A market
/// galata-markets holds nothing of is left out. Asks nothing for no markets.
pub async fn prices(client: &Client, markets: &[String], since_ms: Option<u64>) -> Result<BTreeMap<String, Price>, ClientError> {
    if markets.is_empty() {
        return Ok(BTreeMap::new());
    }
    let tickers: Vec<&str> = markets.iter().map(|m| ticker_of(m)).collect();
    let mut query = vec![("venue", MARKETS_VENUE.to_string()), ("tickers", tickers.join(","))];
    if let Some(since) = since_ms {
        query.push(("since", (since * 1_000).to_string()));
    }
    let answer: PricesAnswer = client.get_json("/v1/prices", &query).await?;
    Ok(markets
        .iter()
        .filter_map(|m| answer.prices.get(ticker_of(m)).map(|p| (m.clone(), p.clone())))
        .collect())
}

/// Fill the mark of each Hyperliquid position that has none from its
/// market's mark in `/v1/prices`, in one request. galata-datawatch records
/// Hyperliquid positions without a mark, since the venue's account answer
/// carries none. A mark older than [`MARK_FRESH_MS`] is not used, and a row
/// that has a mark (Derive's) is left alone. Asks nothing when no position
/// needs one.
pub async fn with_marks(client: &Client, mut positions: Vec<Position>, now_ms: u64) -> Result<Vec<Position>, ClientError> {
    let needs = |p: &Position| p.mark.is_none() && p.account.venue == MARKETS_VENUE;
    let markets: Vec<String> = positions
        .iter()
        .filter(|p| needs(p))
        .map(|p| p.market.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if markets.is_empty() {
        return Ok(positions);
    }
    let prices = prices(client, &markets, None).await?;
    for p in positions.iter_mut().filter(|p| needs(p)) {
        p.mark = prices.get(&p.market).and_then(|price| fresh_mark(price, now_ms));
    }
    Ok(positions)
}

/// A price's mark, if it is no older than [`MARK_FRESH_MS`] at `now_ms`.
pub fn fresh_mark(price: &Price, now_ms: u64) -> Option<Decimal> {
    let mark = price.mark.as_ref()?;
    let at_ms = (mark.at_micros.max(0) / 1_000) as u64;
    (now_ms.saturating_sub(at_ms) <= MARK_FRESH_MS).then_some(mark.value)
}

#[derive(Debug, Clone, Deserialize)]
struct CandlesAnswer {
    #[serde(default)]
    bars: Vec<Row>,
}

/// A market's price at `at_ms`, from the tape: the close of the last minute
/// bar that opened in the hour before it, or, where the tape holds no minute
/// bars then (a market followed since, whose history galata-markets has
/// backfilled at an hour only), the close of the last hour bar that ended
/// in the two hours before it. `None` where the tape holds neither.
pub async fn close_at(client: &Client, market: &str, at_ms: u64) -> Result<Option<Decimal>, ClientError> {
    if let Some(close) = last_close(client, market, "1m", HOUR_MS, at_ms, at_ms).await? {
        return Ok(Some(close));
    }
    last_close(client, market, "1h", 2 * HOUR_MS, at_ms, at_ms.saturating_sub(HOUR_MS)).await
}

/// The close of the last `period` bar opened in the `span` before `at_ms`
/// and no later than `latest_start_ms`.
async fn last_close(client: &Client, market: &str, period: &str, span: u64, at_ms: u64, latest_start_ms: u64) -> Result<Option<Decimal>, ClientError> {
    let query = [
        ("venue", MARKETS_VENUE.to_string()),
        ("ticker", ticker_of(market).to_string()),
        ("period", period.to_string()),
        ("from", (at_ms.saturating_sub(span) * 1_000).to_string()),
        ("to", ((at_ms + 1) * 1_000).to_string()),
        ("format", "json".to_string()),
    ];
    let answer: CandlesAnswer = match client.get_json("/v1/candles", &query).await {
        Ok(a) => a,
        // A market the tape does not follow has no day-old price.
        Err(ClientError::Refused { status: 404, .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(answer
        .bars
        .iter()
        .filter_map(|b| Some((bar_start_ms(b)?, client::dec(b, "close")?)))
        .filter(|(t, _)| *t <= latest_start_ms)
        .max_by_key(|(t, _)| *t)
        .map(|(_, close)| close))
}

/// A market's highest high and lowest low over the hour bars from the one
/// holding `from_ms` to the one holding `to_ms`, the forming hour included:
/// `(high, low)`. `None` where the tape holds no hour bar then.
pub async fn range(client: &Client, market: &str, from_ms: u64, to_ms: u64) -> Result<Option<(Decimal, Decimal)>, ClientError> {
    let query = [
        ("venue", MARKETS_VENUE.to_string()),
        ("ticker", ticker_of(market).to_string()),
        ("period", "1h".to_string()),
        ("from", ((from_ms - from_ms % HOUR_MS) * 1_000).to_string()),
        ("to", ((to_ms + 1) * 1_000).to_string()),
        ("format", "json".to_string()),
    ];
    let answer: CandlesAnswer = match client.get_json("/v1/candles", &query).await {
        Ok(a) => a,
        // A market the tape does not follow has no range.
        Err(ClientError::Refused { status: 404, .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(high_low(&answer.bars))
}

/// The highest high and lowest low of `bars`, where any bar states both.
fn high_low(bars: &[Row]) -> Option<(Decimal, Decimal)> {
    bars.iter()
        .filter_map(|b| Some((client::dec(b, "high")?, client::dec(b, "low")?)))
        .reduce(|(h, l), (bh, bl)| (h.max(bh), l.min(bl)))
}

/// A bar's start: `start_micros`, or its venue time.
fn bar_start_ms(bar: &Row) -> Option<u64> {
    let micros = client::int(bar, "start_micros").or_else(|| client::int(bar, "at_micros"))?;
    Some((micros.max(0) / 1_000) as u64)
}

/// One open position of one account, as galata-markets states it.
#[derive(Debug, Clone, PartialEq)]
pub struct Position {
    pub account: AccountRef,
    /// `BTC`, `xyz:NVDA`, `ETH-PERP`.
    pub market: String,
    /// Signed: positive is long.
    pub size: Decimal,
    pub mark: Option<Decimal>,
    pub liquidation: Option<Decimal>,
    /// Per unit, as the venue states it: Derive's, `1` for a perpetual and
    /// the option's delta for an option. Hyperliquid states none.
    pub delta: Option<Decimal>,
}

impl Position {
    /// From a `positions` row (Hyperliquid) or a `position_state` row
    /// (Derive). `None` for a flat one.
    pub fn of(account: &AccountRef, row: &Row) -> Option<Position> {
        let size = client::dec(row, "size").or_else(|| client::dec(row, "amount"))?;
        if size.is_zero() {
            return None;
        }
        Some(Position {
            account: account.clone(),
            market: client::market(row),
            size,
            mark: client::dec(row, "mark").or_else(|| client::dec(row, "mark_price")),
            liquidation: client::dec(row, "liquidation_price"),
            delta: client::dec(row, "delta"),
        })
    }

    pub fn long(&self) -> bool {
        self.size.is_sign_positive()
    }

    /// What it is worth now, signed: size times mark.
    pub fn value(&self) -> Option<Decimal> {
        Some(self.size * self.mark?)
    }

    /// Its distance to liquidation, in percent of its mark.
    pub fn distance_pct(&self) -> Option<Decimal> {
        let (mark, liquidation) = (self.mark?, self.liquidation?);
        (mark > Decimal::ZERO).then(|| (mark - liquidation).abs() / mark * Decimal::ONE_HUNDRED)
    }
}

/// The state kind an account's positions are in.
fn positions_kind(account: &AccountRef) -> &'static str {
    if account.venue == DERIVE { "position_state" } else { "positions" }
}

/// Every open position of each account. An account galata-markets holds no
/// positions of has none.
pub async fn positions(client: &Client, accounts: &[AccountRef]) -> Result<Vec<Position>, ClientError> {
    let mut out = Vec::new();
    for a in accounts {
        let Some(now) = now_of(client, a).await? else { continue };
        if let Some(set) = now.kinds.get(positions_kind(a)) {
            out.extend(set.rows.iter().filter_map(|r| Position::of(a, r)));
        }
    }
    Ok(out)
}

async fn now_of(client: &Client, account: &AccountRef) -> Result<Option<client::Now>, ClientError> {
    match client.now(account).await {
        Ok(n) => Ok(Some(n)),
        // An account neither source holds anything of yet.
        Err(ClientError::Refused { status: 404, .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// An order resting at the venue: what kind of order it is.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenOrder {
    pub account: AccountRef,
    pub market: String,
    pub trigger: Trigger,
}

/// Every resting order of each account, from its newest `orders` set.
pub async fn open_orders(client: &Client, accounts: &[AccountRef]) -> Result<Vec<OpenOrder>, ClientError> {
    let mut out = Vec::new();
    for a in accounts {
        let Some(now) = now_of(client, a).await? else { continue };
        if let Some(set) = now.kinds.get("orders") {
            out.extend(set.rows.iter().map(|r| OpenOrder {
                account: a.clone(),
                market: client::market(r),
                trigger: Trigger::of(r),
            }));
        }
    }
    Ok(out)
}

/// One fill of one account.
#[derive(Debug, Clone, PartialEq)]
pub struct Fill {
    pub account: AccountRef,
    pub market: String,
    pub side: Side,
    pub size: Decimal,
    pub price: Decimal,
    pub fee: Decimal,
    pub time_ms: u64,
    pub order_id: String,
    pub trade_id: String,
}

impl Fill {
    pub fn of(account: &AccountRef, row: &Row) -> Option<Fill> {
        Some(Fill {
            account: account.clone(),
            market: client::market(row),
            side: if client::text(row, "side")? == "bid" { Side::Buy } else { Side::Sell },
            size: client::dec(row, "size")?,
            price: client::dec(row, "price")?,
            fee: client::dec(row, "fee").unwrap_or_default(),
            time_ms: client::time_ms(row),
            order_id: client::text(row, "order_id").unwrap_or_default().to_string(),
            trade_id: client::text(row, "trade_id").unwrap_or_default().to_string(),
        })
    }
}

/// History asks in windows of at most this.
const WINDOW_MS: u64 = 30 * 24 * HOUR_MS;

pub(crate) async fn rows(client: &Client, account: &AccountRef, kind: &str, from_ms: u64, to_ms: u64) -> Result<Vec<Row>, ClientError> {
    let mut out = Vec::new();
    let mut from = from_ms;
    while from < to_ms {
        let to = (from + WINDOW_MS).min(to_ms);
        match client.history(account, kind, (from * 1_000) as i64, (to * 1_000) as i64).await {
            Ok(h) => out.extend(h.rows),
            Err(ClientError::Refused { status: 404, .. }) => {}
            Err(e) => return Err(e),
        }
        from = to;
    }
    Ok(out)
}

/// **Each instrument's mark at `at_ms`, from the account's own recorded
/// positions** (`position-risk-and-derive-day-pnl`, D3): the `mark_price` of
/// the newest `position_state` row of each market recorded in the two hours
/// up to `at_ms`. What a Derive position was valued at then, where no market
/// tape is captured. A market with no row then is absent.
pub async fn recorded_marks(client: &Client, account: &AccountRef, at_ms: u64) -> Result<BTreeMap<String, Decimal>, ClientError> {
    let rows = rows(client, account, "position_state", at_ms.saturating_sub(2 * HOUR_MS), at_ms + 1).await?;
    let mut newest: BTreeMap<String, (u64, Decimal)> = BTreeMap::new();
    for r in &rows {
        let (Some(mark), time) = (client::dec(r, "mark_price"), client::time_ms(r)) else { continue };
        if time > at_ms {
            continue;
        }
        let market = client::market(r);
        if newest.get(&market).is_none_or(|(t, _)| time >= *t) {
            newest.insert(market, (time, mark));
        }
    }
    Ok(newest.into_iter().map(|(m, (_, mark))| (m, mark)).collect())
}

/// One account's fills in `[from, to)`, oldest first.
pub async fn fills(client: &Client, account: &AccountRef, from_ms: u64, to_ms: u64) -> Result<Vec<Fill>, ClientError> {
    let mut out: Vec<Fill> = rows(client, account, "fills", from_ms, to_ms).await?.iter().filter_map(|r| Fill::of(account, r)).collect();
    out.sort_by_key(|f| f.time_ms);
    Ok(out)
}

/// Funding one position of one account paid or received.
#[derive(Debug, Clone, PartialEq)]
pub struct Funding {
    pub account: AccountRef,
    pub market: String,
    /// Positive when received.
    pub usdc: Decimal,
    pub time_ms: u64,
}

/// One account's funding in `[from, to)`.
pub async fn funding(client: &Client, account: &AccountRef, from_ms: u64, to_ms: u64) -> Result<Vec<Funding>, ClientError> {
    Ok(rows(client, account, "funding_payments", from_ms, to_ms)
        .await?
        .iter()
        .filter_map(|r| {
            Some(Funding {
                account: account.clone(),
                market: client::market(r),
                usdc: client::dec(r, "usdc")?,
                time_ms: client::time_ms(r),
            })
        })
        .collect())
}

/// One point of an account's value and PnL history, as the venue states it.
#[derive(Debug, Clone, PartialEq)]
pub struct PnlPoint {
    /// The venue's window: Hyperliquid's `day`, `month`, `allTime`; Derive's
    /// period.
    pub window: String,
    pub time_ms: u64,
    pub pnl: Option<Decimal>,
    pub account_value: Option<Decimal>,
}

/// One account's PnL history points in `[from, to)`, oldest first.
pub async fn pnl_points(client: &Client, account: &AccountRef, from_ms: u64, to_ms: u64) -> Result<Vec<PnlPoint>, ClientError> {
    Ok(pnl_points_of(&rows(client, account, "pnl_history", from_ms, to_ms).await?))
}

/// `pnl_history` rows as points, oldest first.
pub fn pnl_points_of(rows: &[Row]) -> Vec<PnlPoint> {
    let mut out: Vec<PnlPoint> = rows
        .iter()
        .map(|r| PnlPoint {
            window: client::text(r, "window").unwrap_or_default().to_string(),
            time_ms: client::time_ms(r),
            pnl: client::dec(r, "pnl"),
            account_value: client::dec(r, "account_value"),
        })
        .collect();
    out.sort_by_key(|p| p.time_ms);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_price_reads_its_mark_apart_from_its_mid_and_a_stale_one_is_not_used() {
        let answer: PricesAnswer = serde_json::from_value(json!({"prices": {
            "CL": {
                "book": {"ask": "82.923", "bid": "82.918", "at_micros": 1},
                "index": null,
                "mark": {"value": "82.924", "at_micros": 600_000_000},
                "mid": {"value": "82.9205", "at_micros": 600_000_000},
                "price": {"value": "82.9205", "at_micros": 600_000_000},
                "open_interest": "1"
            },
            "OLD": {"price": {"value": "1", "at_micros": 1}}
        }}))
        .unwrap();
        let cl = &answer.prices["CL"];
        assert_eq!(cl.mark.as_ref().unwrap().value, "82.924".parse::<Decimal>().unwrap());
        assert_eq!(cl.price.as_ref().unwrap().value, "82.9205".parse::<Decimal>().unwrap());
        assert_eq!(answer.prices["OLD"].mark, None, "an answer without a mark parses");
        // The mark is from 600 s; five minutes on it is fresh, a moment later not.
        assert_eq!(fresh_mark(cl, 600_000 + MARK_FRESH_MS), Some("82.924".parse().unwrap()));
        assert_eq!(fresh_mark(cl, 600_000 + MARK_FRESH_MS + 1), None);
    }

    #[test]
    fn a_range_is_the_highest_high_and_lowest_low_of_its_bars() {
        let bars = |v: serde_json::Value| v.as_array().unwrap().iter().map(|b| b.as_object().unwrap().clone()).collect::<Vec<Row>>();
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        let held = bars(json!([
            {"start_micros": 0, "high": "101.5", "low": "99.0", "close": "100"},
            {"start_micros": 1, "high": "103.25", "low": "100.5", "close": "103"},
            {"start_micros": 2, "high": "102", "low": "98.75", "close": "99"},
            {"start_micros": 3, "close": "99"}
        ]));
        assert_eq!(high_low(&held), Some((d("103.25"), d("98.75"))));
        assert_eq!(high_low(&bars(json!([{"start_micros": 0, "close": "1"}]))), None, "a bar without both is not a range");
        assert_eq!(high_low(&[]), None);
    }

    #[test]
    fn a_builder_dex_market_is_named_by_its_ticker() {
        assert_eq!(ticker_of("xyz:NVDA"), "NVDA");
        assert_eq!(ticker_of("BTC"), "BTC");
    }

    #[test]
    fn a_position_reads_from_either_venues_row() {
        let main = AccountRef::new("hyperliquid", "main");
        let hl = json!({"ticker": "NVDA", "dex": "xyz", "size": "-2", "mark": "200", "liquidation_price": "230"});
        let p = Position::of(&main, hl.as_object().unwrap()).unwrap();
        assert_eq!((p.market.as_str(), p.long(), p.value()), ("xyz:NVDA", false, Some(Decimal::from(-400))));
        assert_eq!(p.delta, None, "Hyperliquid states no delta");
        assert_eq!(p.distance_pct(), Some(Decimal::from(15)));
        let s3 = AccountRef::new(DERIVE, "owner_s3");
        let derive = json!({"ticker": "ETH-PERP", "dex": null, "amount": "1.5", "mark_price": "3000", "liquidation_price": null});
        let p = Position::of(&s3, derive.as_object().unwrap()).unwrap();
        assert_eq!((p.market.as_str(), p.value(), p.distance_pct()), ("ETH-PERP", Some(Decimal::from(4500)), None));
        assert!(Position::of(&main, json!({"ticker": "BTC", "size": "0"}).as_object().unwrap()).is_none());
        let option = json!({"ticker": "ETH-20270129-1600-P", "dex": null, "amount": "-15", "mark_price": "145.7", "delta": "-0.411953"});
        let p = Position::of(&s3, option.as_object().unwrap()).unwrap();
        assert_eq!((p.market.as_str(), p.delta), ("ETH-20270129-1600-P", Some("-0.411953".parse().unwrap())));
    }
}
