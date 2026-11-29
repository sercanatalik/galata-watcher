//! One market update against a local stand-in for galata-markets: what it
//! says, what it asks, that it is sent once per slot, and what it saves.

mod support;

use std::sync::{Arc, Mutex};

use galata_watcher::alert::{Alert, Kind};
use galata_watcher::check::Markets;
use galata_watcher::files::{self, Paths};
use galata_watcher::markets;
use galata_watcher::pnl::Sent;
use serde_json::{Value, json};
use support::{Held, Shared, seen};

/// 14:17 in London on 2026-11-20: inside the 14:15 slot.
const NOW: u64 = 1_795_184_220_000;
const DAY: u64 = 24 * 60 * 60 * 1000;

struct Run {
    held: Shared,
    _dir: tempfile::TempDir,
    paths: Paths,
    markets: Markets,
}

async fn setup(extra: Value) -> Run {
    let held: Shared = Arc::new(Mutex::new(Held::default()));
    {
        let mut h = held.lock().unwrap();
        h.prices.insert("BTC".into(), json!({"price": seen("64798.5", NOW - 2_000)}));
        // Mark only: its price is the mark.
        h.prices.insert("NVDA".into(), json!({"price": seen("157.63", NOW - 3_000)}));
        // A day ago, from the tape's minute bars: the close of the last one
        // that opened at or before then.
        let bar = |start: u64, close: &str| json!({"start_micros": start * 1_000, "close": close});
        h.candles.insert("BTC".into(), vec![bar(NOW - DAY - 120_000, "64500.0"), bar(NOW - DAY - 60_000, "64609.0"), bar(NOW - DAY + 60_000, "70000")]);
        h.candles.insert("NVDA".into(), vec![bar(NOW - DAY - 600_000, "161.37")]);
        h.watch(&["xyz:NVDA", "BTC", "DELISTED"]);
    }
    let url = support::serve(held.clone()).await;
    let mut config = json!({"digest": {"time": "07:00", "zone": "Europe/London"}});
    for (k, v) in extra.as_object().unwrap() {
        config[k] = v.clone();
    }
    let (dir, token) = support::data(&url, config);
    let paths = Paths::new(dir.path());
    let markets = Markets::new(&paths, token);
    Run { held, _dir: dir, paths, markets }
}

#[tokio::test]
async fn an_update_lists_each_watched_market_once_per_slot() {
    let r = setup(json!({})).await;

    let outcome = markets::run(&r.markets, &r.paths, NOW).await.unwrap().expect("the 14:15 slot is due");
    let a = &outcome.alert;
    assert_eq!(a.id, "markets-2026-11-20T14:15");
    assert_eq!(a.kind, Kind::MarketUpdate);
    assert_eq!(a.text, "Markets, 14:15\nxyz:NVDA 157.63 -2.32%\nBTC 64,798.5 +0.29%\nDELISTED n/a n/a");
    let html = a.html.as_deref().expect("sent as HTML");
    assert!(html.starts_with("📈 <b>Markets, 14:15</b>\n<blockquote><code>xyz:NVDA"), "{html}");
    {
        let h = r.held.lock().unwrap();
        assert_eq!(h.asked_of("/v1/watchlist"), 1, "the shared watchlist, read once");
        assert_eq!(h.asked_of("/v1/prices"), 1, "one question for every market");
        assert_eq!(h.asked_of("/v1/candles"), 2, "a day-old price for each served market");
        assert_eq!(h.asked_of("/v1/accounts"), 0, "nothing about any account");
        assert!(h.asked[1].contains("tickers=NVDA%2CBTC%2CDELISTED"), "{}", h.asked[1]);
    }

    markets::commit(&r.paths, &outcome).unwrap();
    let saved: Vec<Alert> = files::read_lines(&r.paths.alerts()).unwrap();
    assert_eq!(saved, vec![outcome.alert.clone()]);
    let sent: Sent = files::read_json(&r.paths.markets()).unwrap().unwrap();
    assert_eq!(sent.last_slot.as_deref(), Some("2026-11-20T14:15"));
    assert!(files::read_json::<Sent>(&r.paths.pnl()).unwrap().is_none(), "the PnL summary's record is its own");

    assert!(markets::run(&r.markets, &r.paths, NOW + 60_000).await.unwrap().is_none(), "not twice for one slot");
    let next = markets::run(&r.markets, &r.paths, NOW + 13 * 60_000).await.unwrap().expect("14:30 is the next slot");
    assert_eq!(next.alert.id, "markets-2026-11-20T14:30");
}

#[tokio::test]
async fn nothing_is_asked_when_no_update_is_due() {
    let r = setup(json!({})).await;
    r.held.lock().unwrap().down = true;
    let quiet = NOW + 12 * 60 * 60 * 1000; // 02:17 in London
    assert!(markets::run(&r.markets, &r.paths, quiet).await.unwrap().is_none());

    let r = setup(json!({"market_update": false})).await;
    assert!(markets::run(&r.markets, &r.paths, NOW).await.unwrap().is_none(), "switched off");

    let r = setup(json!({})).await;
    r.held.lock().unwrap().watch(&[]);
    assert!(markets::run(&r.markets, &r.paths, NOW).await.unwrap().is_none(), "nothing watched");
    assert!(files::read_json::<Sent>(&r.paths.markets()).unwrap().is_none());
    let h = r.held.lock().unwrap();
    assert_eq!((h.asked_of("/v1/watchlist"), h.asked.len()), (1, 1), "the list alone, and no price");
}

#[tokio::test]
async fn a_galata_markets_failure_saves_nothing() {
    let r = setup(json!({})).await;
    // The watchlist read once, then galata-markets fails: the kept list is
    // checked, and the prices' failure saves nothing.
    markets::run(&r.markets, &r.paths, NOW - 60 * 60_000).await.unwrap();
    r.held.lock().unwrap().down = true;
    assert!(markets::run(&r.markets, &r.paths, NOW).await.is_err());
    assert!(files::read_json::<Sent>(&r.paths.markets()).unwrap().is_none(), "nothing recorded as sent");
}

#[tokio::test]
async fn a_market_with_only_hour_bars_a_day_ago_reads_the_last_hour_closed_by_then() {
    let r = setup(json!({})).await;
    {
        let mut h = r.held.lock().unwrap();
        h.watch(&["xyz:AMD"]);
        h.prices.insert("AMD".into(), json!({"price": seen("424.24", NOW - 2_000)}));
        // Followed since: no minute bars a day ago, only the hours galata-
        // markets backfilled. The hour still open then is not yet a price.
        let hour = |start: u64, close: &str| json!({"start_micros": start * 1_000, "close": close, "period": "1h"});
        let then = NOW - DAY;
        let open_hour = then - then % 3_600_000;
        h.candles.insert(
            "AMD".into(),
            vec![hour(open_hour - 7_200_000, "400"), hour(open_hour - 3_600_000, "420.00"), hour(open_hour, "999")],
        );
    }
    let outcome = markets::run(&r.markets, &r.paths, NOW).await.unwrap().expect("the 14:15 slot is due");
    assert_eq!(outcome.alert.text, "Markets, 14:15\nxyz:AMD 424.24 +1.01%");
    let h = r.held.lock().unwrap();
    assert_eq!(h.asked_of("/v1/candles"), 2, "the minute bars, then the hours");
}
