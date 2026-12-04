//! Hyperliquid positions get their mark from galata-markets' market prices
//! (`hyperliquid-marks-from-market-prices`, design D1), against a local
//! stand-in for galata-markets.

mod support;

use std::sync::{Arc, Mutex};

use galata_watcher::client::{AccountRef, Client};
use galata_watcher::source::{self, MARK_FRESH_MS, Position};
use rust_decimal::Decimal;
use serde_json::json;
use support::{Held, Shared, seen};

const NOW: u64 = 1_795_184_220_000;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn position(venue: &str, alias: &str, market: &str, mark: Option<&str>) -> Position {
    Position {
        account: AccountRef::new(venue, alias),
        market: market.into(),
        size: d("10"),
        mark: mark.map(d),
        liquidation: None,
        delta: None,
    }
}

async fn stand_in(fill: impl FnOnce(&mut Held)) -> (Shared, Client) {
    let held: Shared = Arc::new(Mutex::new(Held::default()));
    fill(&mut held.lock().unwrap());
    let url = support::serve(held.clone()).await;
    (held, Client::new(&url, support::TOKEN))
}

#[tokio::test]
async fn a_hyperliquid_position_without_a_mark_takes_its_markets_fresh_mark() {
    let (held, client) = stand_in(|h| {
        h.prices.insert("CL".into(), json!({"price": seen("82.9205", NOW), "mark": seen("82.924", NOW - 1_000)}));
        h.prices.insert("HYPE".into(), json!({"price": seen("62.69", NOW), "mark": seen("62.69", NOW - MARK_FRESH_MS - 1)}));
    })
    .await;
    let positions = vec![
        position("hyperliquid", "acct", "xyz:CL", None),
        position("hyperliquid", "acct", "HYPE", None),
        position("hyperliquid", "acct", "GONE", None),
        position("hyperliquid", "acct", "BTC", Some("61000")),
        position("derive-xyz", "purse_s3", "ETH-PERP", None),
    ];
    let out = source::with_marks(&client, positions, NOW).await.unwrap();
    let marks: Vec<_> = out.iter().map(|p| (p.market.as_str(), p.mark)).collect();
    assert_eq!(
        marks,
        [
            ("xyz:CL", Some(d("82.924"))),
            ("HYPE", None),
            ("GONE", None),
            ("BTC", Some(d("61000"))),
            ("ETH-PERP", None),
        ],
        "the mark, not the mid; stale and unserved stay without; a stated mark and Derive are left alone"
    );
    assert_eq!(held.lock().unwrap().asked_of("/v1/prices"), 1, "one request for every market");
}

#[tokio::test]
async fn nothing_is_asked_when_no_position_needs_a_mark() {
    let (held, client) = stand_in(|_| {}).await;
    let positions = vec![position("hyperliquid", "acct", "BTC", Some("61000")), position("derive-xyz", "purse_s3", "ETH-PERP", None)];
    let out = source::with_marks(&client, positions.clone(), NOW).await.unwrap();
    assert_eq!(out, positions);
    assert_eq!(held.lock().unwrap().asked_of("/v1/prices"), 0);
}
