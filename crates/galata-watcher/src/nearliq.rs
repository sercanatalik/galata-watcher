//! Near-liquidation alerts, rate-limited: a position or subaccount alerted
//! once is quiet for [`QUIET_MS`], unless its distance falls below half the
//! configured one; one's alert never quiets another's. What is near is the
//! stream's to judge (`stream`).

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

pub const QUIET_MS: u64 = 30 * 60 * 1000;

/// The last near-liquidation alert of one position or subaccount.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NearSent {
    pub at_ms: u64,
    #[serde(with = "rust_decimal::serde::str")]
    pub distance_pct: Decimal,
}

/// Whether a near-liquidation alert for `key` at `pct` is due: within the
/// threshold, and not quieted by one sent for the same key within
/// [`QUIET_MS`] unless it is now under half the threshold. Records it in
/// `sent` when due.
pub fn due(sent: &mut BTreeMap<String, NearSent>, key: &str, pct: Decimal, threshold_pct: Decimal, now_ms: u64) -> bool {
    if pct > threshold_pct {
        return false;
    }
    let half = threshold_pct / Decimal::TWO;
    if let Some(last) = sent.get(key) {
        let quiet = now_ms.saturating_sub(last.at_ms) < QUIET_MS;
        let much_worse = pct < half && last.distance_pct >= half;
        if quiet && !much_worse {
            return false;
        }
    }
    sent.insert(
        key.to_string(),
        NearSent {
            at_ms: now_ms,
            distance_pct: pct.round_dp(4),
        },
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: u64 = 60_000;

    fn pct(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn outside_the_zone_nothing_is_due() {
        assert!(!due(&mut BTreeMap::new(), "ETH", pct("33"), pct("15"), 0));
    }

    #[test]
    fn still_near_ten_minutes_later_is_quiet() {
        let mut sent = BTreeMap::new();
        assert!(due(&mut sent, "ETH", pct("13"), pct("15"), 0));
        assert!(!due(&mut sent, "ETH", pct("12"), pct("15"), 10 * MIN));
    }

    #[test]
    fn getting_much_worse_is_due_inside_the_quiet_time_and_then_quiet_again() {
        let mut sent = BTreeMap::new();
        due(&mut sent, "ETH", pct("13"), pct("15"), 0);
        assert!(due(&mut sent, "ETH", pct("7"), pct("15"), 10 * MIN));
        assert!(!due(&mut sent, "ETH", pct("6"), pct("15"), 11 * MIN));
    }

    #[test]
    fn another_key_is_not_quieted() {
        let mut sent = BTreeMap::new();
        due(&mut sent, "ETH", pct("13"), pct("15"), 0);
        assert!(due(&mut sent, "BTC", pct("10"), pct("15"), MIN));
    }

    #[test]
    fn after_the_quiet_time_a_key_still_near_is_due_again() {
        let mut sent = BTreeMap::new();
        due(&mut sent, "ETH", pct("13"), pct("15"), 0);
        assert!(due(&mut sent, "ETH", pct("13"), pct("15"), QUIET_MS));
    }
}
