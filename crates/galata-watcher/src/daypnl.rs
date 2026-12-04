//! Each open position's PNL over the last 24 hours: the price move, the
//! trades and their fees, and funding. Shared by the daily digest and the
//! PnL summary, so the two always give the same figure.
//!
//! Everything comes from galata-markets (`move-watcher-onto-markets`, design
//! D4): each account's fills and funding since the day began from its
//! history, and a market's price a day ago from the tape.

use std::collections::{BTreeSet, HashMap};

use rust_decimal::Decimal;

use crate::alert::{self, Side};
use crate::names;
use crate::client::{AccountRef, Client};
use crate::check::CheckError;
use crate::source::{self, Fill, Funding, Position};

pub const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// A position's key in a map of figures: its account and market.
pub fn key(p: &Position) -> String {
    format!("{}/{}", p.account.path(), p.market)
}

/// A position's PNL over the window `fills` and `funding` cover: what it is
/// worth now, less what it was worth at the start (at `price_then`), less
/// what was paid for the trades in between and their fees, plus the funding
/// it received. Only the position's own account's and market's count. A
/// position opened inside the window needs no `price_then`. `None` when one
/// is needed and missing, or the position has no mark.
pub fn window_pnl(p: &Position, fills: &[Fill], funding: &[Funding], price_then: Option<Decimal>) -> Option<Decimal> {
    if p.size.is_zero() {
        return None;
    }
    let mut bought = Decimal::ZERO;
    let mut paid = Decimal::ZERO;
    for f in fills.iter().filter(|f| f.account == p.account && f.market == p.market) {
        let signed = match f.side {
            Side::Buy => f.size,
            Side::Sell => -f.size,
        };
        bought += signed;
        paid += signed * f.price + f.fee;
    }
    let received: Decimal = funding
        .iter()
        .filter(|r| r.account == p.account && r.market == p.market)
        .map(|r| r.usdc)
        .sum();
    let size_then = p.size - bought;
    let value_then = if size_then.is_zero() { Decimal::ZERO } else { size_then * price_then? };
    Some(p.value()? - value_then - paid + received)
}

/// A position's dollar risk, `Δ$`, signed so that long exposure is
/// positive (`position-risk-and-derive-day-pnl`, design D1). An option's is
/// its amount × its delta × its underlying's price, from `underlying_marks`
/// by underlying (`ETH`); anything else's is its size × its mark. `None`
/// when a part of it is missing.
pub fn delta_usd(p: &Position, underlying_marks: &HashMap<String, Decimal>) -> Option<Decimal> {
    match names::option_underlying(&p.market) {
        Some(underlying) => Some(p.size * p.delta? * underlying_marks.get(underlying)?),
        None => p.value(),
    }
}

/// A position's distance to liquidation, in percent of the price it is
/// measured from. Derive states an option's liquidation price in its
/// underlying's terms (the underlying's price at which the subaccount would
/// be liquidated), so an option's is measured from its underlying's price in
/// `underlying_marks`, never from its premium; anything else's from its own
/// mark ([`Position::distance_pct`]). `None` when a part is missing.
pub fn liquidation_distance(p: &Position, underlying_marks: &HashMap<String, Decimal>) -> Option<Decimal> {
    match names::option_underlying(&p.market) {
        Some(underlying) => {
            let (price, liquidation) = (*underlying_marks.get(underlying)?, p.liquidation?);
            (price > Decimal::ZERO).then(|| (price - liquidation).abs() / price * Decimal::ONE_HUNDRED)
        }
        None => p.distance_pct(),
    }
}

/// [`usd_short`] without its `$`, for a table whose heading says its
/// figures are dollars: `+12.3k`, `-1,234`, `+72`; 6 characters or fewer
/// up to 99.9M.
pub fn short(d: Decimal) -> String {
    usd_short(d).replacen('$', "", 1)
}

/// Dollars as a person reads them, signed and whole: `+$1,235`, `-$12`.
/// Half a dollar rounds away from zero; less than half reads `+$0`.
pub fn usd(d: Decimal) -> String {
    let whole = d.round_dp_with_strategy(0, rust_decimal::RoundingStrategy::MidpointAwayFromZero);
    let sign = if whole.is_sign_negative() && !whole.is_zero() { "-" } else { "+" };
    format!("{sign}${}", alert::amount(whole.abs()))
}

/// A signed dollar amount in 7 characters or fewer up to $99.9M, for the
/// PnL summary's grid: as [`usd`] below $10,000, then `+$18.9k`, `+$123k`,
/// `+$1.2M`. The unit is chosen on the rounded figure, so $9,999.60 reads
/// `+$10.0k`, never `+$10,000`.
pub fn usd_short(d: Decimal) -> String {
    let a = d.abs();
    if a.round() < Decimal::from(10_000) {
        return usd(d);
    }
    let sign = if d.is_sign_negative() { "-" } else { "+" };
    let k = a / Decimal::from(1_000);
    if k.round_dp(1) < Decimal::ONE_HUNDRED {
        format!("{sign}${:.1}k", k.round_dp(1))
    } else if k.round() < Decimal::from(1_000) {
        format!("{sign}${}k", k.round())
    } else {
        format!("{sign}${:.1}M", (a / Decimal::from(1_000_000)).round_dp(1))
    }
}

/// Each position's PNL over the 24 hours before `now_ms`, by [`key`]. A
/// Hyperliquid market's price a day ago is from the tape; a Derive
/// position's is its own mark then, from the account's recorded positions
/// (`position-risk-and-derive-day-pnl`, D3). A position whose price a day
/// ago is needed and not to be had is left out.
pub async fn day_pnl(client: &Client, positions: &[Position], now_ms: u64) -> Result<HashMap<String, Decimal>, CheckError> {
    let start = now_ms.saturating_sub(DAY_MS);
    let accounts: BTreeSet<&AccountRef> = positions.iter().map(|p| &p.account).collect();
    let mut fills = Vec::new();
    let mut funding = Vec::new();
    for a in accounts {
        fills.extend(source::fills(client, a, start, now_ms + 1).await?);
        funding.extend(source::funding(client, a, start, now_ms + 1).await?);
    }
    let mut recorded: HashMap<&AccountRef, std::collections::BTreeMap<String, Decimal>> = HashMap::new();
    for a in positions.iter().map(|p| &p.account).filter(|a| a.venue == source::DERIVE) {
        if !recorded.contains_key(a) {
            recorded.insert(a, source::recorded_marks(client, a, start).await?);
        }
    }
    let mut out = HashMap::new();
    for p in positions {
        let price_then = if p.account.venue == source::MARKETS_VENUE {
            source::close_at(client, &p.market, start).await?
        } else {
            recorded.get(&p.account).and_then(|m| m.get(&p.market)).copied()
        };
        if let Some(d) = window_pnl(p, &fills, &funding, price_then) {
            out.insert(key(p), d);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_amounts_change_unit_at_each_bound_and_stay_within_seven() {
        let cases = [
            ("99.99", "+$100"),
            ("99.4", "+$99"),
            ("100", "+$100"),
            ("9999", "+$9,999"),
            ("9999.6", "+$10.0k"),
            ("10000", "+$10.0k"),
            ("18870", "+$18.9k"),
            ("99999", "+$100k"),
            ("100000", "+$100k"),
            ("123456", "+$123k"),
            ("999999", "+$1.0M"),
            ("1000000", "+$1.0M"),
            ("1234567", "+$1.2M"),
            ("-4102.2", "-$4,102"),
            ("-34.94", "-$35"),
            ("-18870", "-$18.9k"),
            ("0", "+$0"),
        ];
        for (v, want) in cases {
            assert_eq!(usd_short(v.parse().unwrap()), want, "{v}");
        }
        let mut v = Decimal::new(1, 2);
        while v < Decimal::from(99_900_000) {
            for s in [v, -v] {
                assert!(usd_short(s).chars().count() <= 7, "{s}: {}", usd_short(s));
            }
            v = v * Decimal::new(103, 2) + Decimal::new(1, 2);
        }
    }

    fn acct() -> AccountRef {
        AccountRef::new("hyperliquid", "acct")
    }

    fn position(market: &str, size: &str) -> Position {
        // Worth 100 a unit now.
        Position {
            account: acct(),
            market: market.into(),
            size: size.parse().unwrap(),
            mark: Some(Decimal::ONE_HUNDRED),
            liquidation: None,
            delta: None,
        }
    }

    fn fill(market: &str, side: Side, size: &str, price: &str, fee: &str) -> Fill {
        Fill {
            account: acct(),
            market: market.into(),
            side,
            size: size.parse().unwrap(),
            price: price.parse().unwrap(),
            fee: fee.parse().unwrap(),
            time_ms: 1,
            order_id: "1".into(),
            trade_id: "1".into(),
        }
    }

    fn funding(market: &str, usdc: &str) -> Funding {
        Funding {
            account: acct(),
            market: market.into(),
            usdc: usdc.parse().unwrap(),
            time_ms: 1,
        }
    }

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn a_position_held_all_day_makes_the_price_move_plus_funding() {
        // 1 BTC long, now worth 100; it was 90 a day ago.
        let p = position("BTC", "1");
        let pnl = window_pnl(&p, &[], &[funding("BTC", "-0.5"), funding("ETH", "9")], Some(d("90")));
        assert_eq!(pnl, Some(d("9.5")));
        // Short the same: the move is a loss.
        let p = position("BTC", "-1");
        assert_eq!(window_pnl(&p, &[], &[], Some(d("90"))), Some(d("-10")));
    }

    #[test]
    fn a_position_opened_today_counts_from_its_fills_and_needs_no_old_price() {
        // Bought 1 at 95 with a 0.1 fee; now worth 100.
        let p = position("BTC", "1");
        let fills = [fill("BTC", Side::Buy, "1", "95", "0.1"), fill("ETH", Side::Buy, "5", "1", "0")];
        assert_eq!(window_pnl(&p, &fills, &[], None), Some(d("4.9")));
    }

    #[test]
    fn a_position_added_to_counts_both_parts() {
        // Held 1 from 90, bought 1 more at 98; 2 now worth 200 (mark 100).
        let p = position("BTC", "2");
        let fills = [fill("BTC", Side::Buy, "1", "98", "0")];
        assert_eq!(window_pnl(&p, &fills, &[], Some(d("90"))), Some(d("12")));
        assert_eq!(window_pnl(&p, &fills, &[], None), None, "needs the old price");
    }

    #[test]
    fn another_accounts_fills_of_the_same_market_do_not_count() {
        let p = position("BTC", "1");
        let mut other = fill("BTC", Side::Buy, "1", "95", "0");
        other.account = AccountRef::new("hyperliquid", "other");
        assert_eq!(window_pnl(&p, &[other], &[], Some(d("90"))), Some(d("10")));
    }

    fn option(market: &str, amount: &str, delta: &str) -> Position {
        Position {
            account: AccountRef::new("derive-xyz", "purse_s3"),
            market: market.into(),
            size: d(amount),
            mark: Some(d("150")),
            liquidation: None,
            delta: Some(d(delta)),
        }
    }

    #[test]
    fn dollar_risk_is_notional_for_a_perpetual_and_delta_adjusted_for_an_option() {
        let eth = HashMap::from([("ETH".to_string(), d("2000"))]);
        // A perpetual: long 156 HYPE marked at 62.50.
        let mut hype = position("HYPE", "156");
        hype.mark = Some(d("62.50"));
        assert_eq!(delta_usd(&hype, &eth), Some(d("9750")));
        assert_eq!(usd_short(delta_usd(&hype, &eth).unwrap()), "+$9,750");
        // A short put is long delta; a short call is short delta.
        let put = option("ETH-20270129-1600-P", "-15", "-0.40");
        let call = option("ETH-20270129-1900-C", "-20", "0.30");
        assert_eq!(usd_short(delta_usd(&put, &eth).unwrap()), "+$12.0k");
        assert_eq!(usd_short(delta_usd(&call, &eth).unwrap()), "-$12.0k");
        // No price for the underlying, or no delta: none.
        assert_eq!(delta_usd(&put, &HashMap::new()), None);
        assert_eq!(delta_usd(&Position { delta: None, ..put }, &eth), None);
        // A short perpetual without a mark: none.
        let mut short = position("ETH", "-2");
        short.mark = None;
        assert_eq!(delta_usd(&short, &eth), None);
    }

    #[test]
    fn a_derive_perpetuals_day_counts_its_funding_when_recorded_and_none_when_not() {
        // 2 ETH-PERP, marked 3,000 a day ago (from the account's own record)
        // and 3,100 now.
        let owner = AccountRef::new("derive-xyz", "purse_s3");
        let p = Position { account: owner.clone(), mark: Some(d("3100")), ..position("ETH-PERP", "2") };
        let paid = Funding { account: owner, market: "ETH-PERP".into(), usdc: d("-1.5"), time_ms: 1 };
        assert_eq!(window_pnl(&p, &[], &[paid], Some(d("3000"))), Some(d("198.5")), "funding recorded: counted");
        assert_eq!(window_pnl(&p, &[], &[], Some(d("3000"))), Some(d("200")), "none recorded: the move alone");
    }

    #[test]
    fn an_options_distance_to_liquidation_is_measured_from_its_underlying() {
        // Derive states both in ETH terms: liquidation at ETH 1,875 (a short
        // call's) or 1,255 (a short put's); ETH at 1,657.
        let eth = HashMap::from([("ETH".to_string(), d("1657"))]);
        let call = Position { liquidation: Some(d("1875")), ..option("ETH-20270129-1900-C", "-20", "0.3") };
        let put = Position { liquidation: Some(d("1255")), ..option("ETH-20270129-1600-P", "-15", "-0.4") };
        assert_eq!(liquidation_distance(&call, &eth).unwrap().round_dp(1), d("13.2"), "not from its 150 premium");
        assert_eq!(liquidation_distance(&put, &eth).unwrap().round_dp(1), d("24.3"));
        assert_eq!(liquidation_distance(&call, &HashMap::new()), None, "no underlying price: none");
        // A perpetual's is from its own mark, as before.
        let mut perp = position("ETH", "1");
        perp.liquidation = Some(d("80"));
        assert_eq!(liquidation_distance(&perp, &eth), Some(d("20")));
    }

    #[test]
    fn dollars_are_signed_and_rounded() {
        assert_eq!(usd(d("1234.56")), "+$1,235");
        assert_eq!(usd(d("-98765.4")), "-$98,765");
        assert_eq!(usd(d("12.4")), "+$12");
        assert_eq!(usd(d("-15.5")), "-$16", "half a dollar away from zero");
        assert_eq!(usd(d("-0.49")), "+$0", "less than half: nothing, unsigned");
        assert_eq!(usd(d("-0.004")), "+$0");
    }
}
