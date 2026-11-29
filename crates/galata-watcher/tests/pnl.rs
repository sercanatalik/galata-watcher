//! One PnL summary against a local stand-in for galata-markets holding
//! recorded points (`pnl-summary`, task 5.2): Hyperliquid's windows from its
//! recorded `portfolio` answer, Derive's value change from its recorded value
//! history, both put through galata-datawatch's adapters
//! (`tests/fixtures/README.md`). What it says, that it is sent once per slot,
//! and what it saves.

mod support;

use std::sync::{Arc, Mutex};

use galata_watcher::alert::{Alert, Kind};
use galata_watcher::check::Markets;
use galata_watcher::client;
use galata_watcher::files::{self, Paths};
use galata_watcher::pnl::{self, Sent};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use support::{Held, Shared};

const DAY: u64 = 24 * 60 * 60 * 1000;
/// The BTC fixture's 05:00 UTC candle on 2026-11-17, a day before `now`.
const CANDLE_05_00: u64 = 1_794_891_600_000;
/// 14:02 in Tokyo on 2026-11-18: inside the 14:00 slot.
const NOW: u64 = CANDLE_05_00 + DAY + 2 * 60_000;

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// A recorded file of envelopes, as rows in the projection's columns.
fn recorded(name: &str) -> Vec<(String, Value)> {
    fixture(name)
        .lines()
        .map(|l| client::envelope_rows(0, &serde_json::from_str(l).unwrap()).unwrap())
        .flat_map(|e| e.rows.into_iter().map(move |r| (e.kind.clone(), Value::Object(r))))
        .collect()
}

/// Derive's recorded value history, its newest point moved to half an hour
/// before `NOW` and the others with it: the values as recorded, the times as
/// a deployment reading it now would hold them.
fn derive_values() -> Vec<(String, Value)> {
    let rows = recorded("stream/derive_value_history.jsonl");
    let newest = rows.iter().map(|(_, r)| r["at_micros"].as_i64().unwrap()).max().unwrap();
    let shift = (NOW as i64 - 30 * 60_000) * 1_000 - newest;
    rows.into_iter()
        .map(|(k, mut r)| {
            for f in ["at_micros", "recv_micros"] {
                r[f] = json!(r[f].as_i64().unwrap() + shift);
            }
            (k, r)
        })
        .collect()
}

fn held() -> Shared {
    let held: Shared = Arc::new(Mutex::new(Held::default()));
    {
        let mut h = held.lock().unwrap();
        h.account("hyperliquid", "main");
        h.account("derive-xyz", "owner_s3");
        // Recorded points: Hyperliquid's stated windows, Derive's value.
        let points = |rows: Vec<(String, Value)>| rows.into_iter().map(|(_, r)| r).collect::<Vec<_>>();
        h.add_history("hyperliquid", "main", "pnl_history", points(recorded("stream/hyperliquid_pnl_history.jsonl")));
        h.add_history("derive-xyz", "owner_s3", "pnl_history", points(derive_values()));
        // The recorded trigger fills, for the last trades.
        let fills: Vec<Value> = recorded("stream/hyperliquid_triggers.jsonl").into_iter().filter(|(k, _)| k == "fills").map(|(_, r)| r).collect();
        h.add_history("hyperliquid", "main", "fills", fills);
        // The recorded positions, as galata-markets' rows state them.
        let state: Value = serde_json::from_str(&fixture("clearinghouseState.json")).unwrap();
        let rows: Vec<Value> = state["assetPositions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let p = &p["position"];
                let size: Decimal = p["szi"].as_str().unwrap().parse().unwrap();
                let value: Decimal = p["positionValue"].as_str().unwrap().parse().unwrap();
                support::row("hyperliquid", "main", NOW, json!({"ticker": p["coin"], "size": p["szi"], "mark": (value / size.abs()).to_string(),
                    "position_value": p["positionValue"], "liquidation_price": p["liquidationPx"]}))
            })
            .collect();
        h.set_now("hyperliquid", "main", "positions", rows);
        h.set_now("derive-xyz", "owner_s3", "position_state", vec![]);
        // BTC's tape a day ago; no other market's.
        let candles: Vec<Value> = serde_json::from_str::<Vec<Value>>(&fixture("candleSnapshot_BTC.json"))
            .unwrap()
            .iter()
            .map(|c| json!({"start_micros": c["t"].as_u64().unwrap() * 1_000, "close": c["c"]}))
            .collect();
        h.candles.insert("BTC".into(), candles);
    }
    held
}

/// Tokyo, so the fixture's 05:00 UTC is 14:00 local, outside quiet hours.
async fn setup(extra: Value) -> (Shared, tempfile::TempDir, Paths, Markets) {
    let held = held();
    let url = support::serve(held.clone()).await;
    let mut config = json!({"digest": {"time": "07:00", "zone": "Asia/Tokyo"}});
    for (k, v) in extra.as_object().unwrap() {
        config[k] = v.clone();
    }
    let (dir, token) = support::data(&url, config);
    let paths = Paths::new(dir.path());
    let markets = Markets::new(&paths, token);
    (held, dir, paths, markets)
}

#[tokio::test]
async fn one_hyperliquid_accounts_summary_is_its_stated_windows_once_per_slot() {
    let (held, _d, paths, m) = setup(json!({"accounts": [{"venue": "hyperliquid", "alias": "main"}]})).await;

    let outcome = pnl::run(&m, &paths, NOW).await.unwrap().expect("the 14:00 slot is due");
    let a = &outcome.alert;
    assert_eq!(a.id, "pnl-2026-11-18T14:00");
    assert_eq!(a.kind, Kind::PnlSummary);
    let lines: Vec<&str> = a.text.lines().collect();
    assert_eq!(
        &lines[..5],
        ["PnL summary, 14:00", "24h 30D All", "main -$8,027 +$72.5k +$4.4M", "Open positions:", "main"],
        "the recorded windows, as the venue states them"
    );
    // BTC has a price a day ago on the tape; the others do not.
    assert!(lines[5].starts_with(" BTC S ") && !lines[5].ends_with("n/a"), "{}", a.text);
    assert_eq!(lines[6], " ETH S n/a");
    assert!(!a.text.contains("closed / other"), "a position without a price drops it");
    // Then the last three trades, one line each.
    let at = lines.iter().position(|l| *l == "Last trades:").expect("a trades section");
    assert_eq!(lines.len(), at + 5, "{}", a.text);
    // Then the book's risk (add-risk-controls): this galata-markets serves
    // none, so the summary says so and is still sent.
    assert_eq!(lines[at + 4], "Book risk unavailable.");
    let html = a.html.as_deref().expect("sent as HTML");
    assert!(html.starts_with("📊 <b>PnL summary, 14:00</b>\n<blockquote><code>"), "{html}");
    assert!(!html.contains("<pre>"), "no copy button over the figures: {html}");
    assert_rows_fit(html);
    assert!(held.lock().unwrap().asked.iter().all(|q| !q.contains("owner_s3")), "a named account only");

    pnl::commit(&paths, &outcome).unwrap();
    let saved: Vec<Alert> = files::read_lines(&paths.alerts()).unwrap();
    assert_eq!(saved, vec![outcome.alert.clone()]);
    let sent: Sent = files::read_json(&paths.pnl()).unwrap().unwrap();
    assert_eq!(sent.last_slot.as_deref(), Some("2026-11-18T14:00"));

    assert!(pnl::run(&m, &paths, NOW + 60_000).await.unwrap().is_none(), "not twice for one slot");
}

#[tokio::test]
async fn every_watched_account_has_its_windows_and_an_idle_derive_is_left_out() {
    let (_held, _d, paths, m) = setup(json!({})).await;

    // The recorded value history spans fifteen hours: no day or month
    // window, and all time is the newest value less the first.
    let derive = client::AccountRef::new("derive-xyz", "owner_s3");
    let w = pnl::windows(&m.client().unwrap(), &derive, NOW).await.unwrap();
    let values: Vec<(i64, Decimal)> = derive_values()
        .iter()
        .map(|(_, r)| (r["at_micros"].as_i64().unwrap(), r["account_value"].as_str().unwrap().parse().unwrap()))
        .collect();
    let first = values.iter().min_by_key(|(t, _)| *t).unwrap().1;
    let newest = values.iter().max_by_key(|(t, _)| *t).unwrap().1;
    assert_eq!((w.day, w.month, w.all_time, w.value_change), (None, None, Some(newest - first), true));

    // With no position and no 24h figure it is idle, and left out.
    let a = pnl::run(&m, &paths, NOW).await.unwrap().expect("due").alert;
    let lines: Vec<&str> = a.text.lines().collect();
    assert_eq!(&lines[..5], ["PnL summary, 14:00", "24h 30D All", "main -$8,027 +$72.5k +$4.4M", "Open positions:", "main"], "{}", a.text);
    assert!(!a.text.contains("owner_s3") && !a.text.contains("Value change"), "{}", a.text);
    assert!(lines[5].starts_with(" BTC S -$"), "{}", a.text);
    assert_rows_fit(a.html.as_deref().expect("sent as HTML"));
}

/// Every table row of a sent summary fits a phone's line.
fn assert_rows_fit(html: &str) {
    for row in html.lines().filter_map(|l| l.split("<code>").nth(1)?.split("</code>").next()) {
        assert!(row.chars().count() <= pnl::WIDTH, "{row:?} is longer than {} in {html}", pnl::WIDTH);
    }
}

#[tokio::test]
async fn nothing_is_asked_when_no_slot_is_due() {
    let (held, _d, paths, m) = setup(json!({})).await;
    held.lock().unwrap().down = true;
    let quiet = NOW + 12 * 60 * 60 * 1000; // 02:02 in Tokyo
    assert!(pnl::run(&m, &paths, quiet).await.unwrap().is_none());
    assert!(held.lock().unwrap().asked.is_empty());
}

#[tokio::test]
async fn a_galata_markets_failure_saves_nothing() {
    let (held, _d, paths, m) = setup(json!({})).await;
    held.lock().unwrap().down = true;
    assert!(pnl::run(&m, &paths, NOW).await.is_err());
    assert!(files::read_json::<Sent>(&paths.pnl()).unwrap().is_none());
}

#[tokio::test]
async fn switched_off_nothing_is_asked_and_nothing_saved() {
    let (held, _d, paths, m) = setup(json!({"pnl_summary": false})).await;
    held.lock().unwrap().down = true;
    assert!(pnl::run(&m, &paths, NOW).await.unwrap().is_none());
    assert!(files::read_json::<Sent>(&paths.pnl()).unwrap().is_none());
    assert!(held.lock().unwrap().asked.is_empty());
}
