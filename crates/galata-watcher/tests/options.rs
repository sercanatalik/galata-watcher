//! The options risk digest against a galata-markets stand-in serving a
//! recorded-shape `/v1/risk` answer (`add-options-risk-digest`). The figures
//! are made up: no book's figures are held in this repository.

mod support;

use std::sync::{Arc, Mutex};

use galata_watcher::alert::Kind;
use galata_watcher::check::{CheckError, Markets};
use galata_watcher::files::{self, Paths};
use galata_watcher::options::{self, Sent};
use serde_json::{Value, json};
use support::{Held, Shared};

/// 2026-11-30 08:01 UTC: a minute into the 08:00 slot.
const NOW: u64 = 1_796_025_660_000;

fn answer(measured_ms: u64) -> Value {
    let shocks = [-0.2, -0.1, -0.05, -0.02, -0.01, 0.0, 0.01, 0.02, 0.05, 0.1, 0.2];
    let of = |f: &dyn Fn(f64) -> f64| shocks.iter().map(|s| f(*s)).collect::<Vec<f64>>();
    json!({"measurement": {
        "measured_at": measured_ms as i64 * 1000,
        "option_risk": {
            "shocks": shocks,
            "underlyings": [{
                "factor": "ETH",
                "mark": 3000.0,
                "greeks_usd": {"delta": -1800.0, "gamma_1pct": -620.0, "vega_point": -340.0, "theta_day": 290.0},
                "ladder": {
                    "spot": of(&|s| 3000.0 * (1.0 + s)),
                    "options_delta_usd": of(&|s| -1800.0 - 10000.0 * s),
                    "net_delta_usd": of(&|s| 4100.0 - 30000.0 * s),
                    "pnl_usd": of(&|s| 40000.0 * s),
                    "gamma_1pct_usd": of(&|s| -620.0 + 100.0 * s),
                    "options_delta_usd_at_zero_venue": -1805.0
                },
                "expiries": [{"expiry_micros": 1_801_382_400_000_000_i64, "left_seconds": 5_356_740,
                              "contracts": -1.0, "delta_usd": -1800.0, "gamma_1pct_usd": -620.0,
                              "vega_point_usd": -340.0, "theta_day_usd": 290.0}],
                "unmeasured": []
            }],
            "totals_usd": {"delta": -1800.0, "gamma_1pct": -620.0, "vega_point": -340.0, "theta_day": 290.0},
            "awaiting_settlement": []
        }
    }})
}

async fn setup(extra: Value) -> (Shared, tempfile::TempDir, Paths, Markets) {
    let held: Shared = Arc::new(Mutex::new(Held::default()));
    held.lock().unwrap().risk = Some(answer(NOW - 60_000));
    let url = support::serve(held.clone()).await;
    let mut config = json!({"digest": {"time": "07:00", "zone": "Europe/London"}});
    for (k, v) in extra.as_object().unwrap() {
        config[k] = v.clone();
    }
    let (dir, token) = support::data(&url, config);
    let paths = Paths::new(dir.path());
    let markets = Markets::new(&paths, token);
    (held, dir, paths, markets)
}

#[tokio::test]
async fn a_due_slot_is_one_digest_to_the_book_topic_once() {
    let (_held, _d, paths, m) = setup(json!({})).await;
    let outcome = options::run(&m, &paths, NOW).await.unwrap().expect("the 08:00 slot is due");
    assert_eq!(outcome.alerts.len(), 1);
    let a = &outcome.alerts[0];
    assert_eq!((a.id.as_str(), a.kind), ("options-2026-11-30T08:00", Kind::OptionsDigest));
    let line = a.line();
    assert_eq!(line["topic"], "book");
    for want in ["Options risk · 08:00 UTC", "ETH · spot 3,000", "Breakeven ±", "-10%", "+10%", "Expiry"] {
        assert!(a.text.contains(want), "missing {want:?} in:\n{}", a.text);
    }
    options::commit(&paths, &outcome).unwrap();
    let kept: Sent = files::read_json(&paths.options()).unwrap().unwrap();
    assert_eq!(kept.last_slot.as_deref(), Some("2026-11-30T08:00"));
    assert_eq!(kept.shown["ETH"].gamma_1pct, Some(-620.0));
    assert!(options::run(&m, &paths, NOW + 5 * 60_000).await.unwrap().is_none(), "not twice for one slot");
}

#[tokio::test]
async fn switched_off_it_asks_nothing_and_keeps_nothing() {
    let (held, _d, paths, m) = setup(json!({"options_digest": false})).await;
    assert!(options::run(&m, &paths, NOW).await.unwrap().is_none());
    assert_eq!(held.lock().unwrap().asked_of("/v1/risk"), 0);
    assert!(files::read_json::<Sent>(&paths.options()).unwrap().is_none());
}

#[tokio::test]
async fn outside_a_slot_it_asks_nothing() {
    let (held, _d, paths, m) = setup(json!({})).await;
    assert!(options::run(&m, &paths, NOW + 3_600_000).await.unwrap().is_none());
    assert_eq!(held.lock().unwrap().asked_of("/v1/risk"), 0);
}

#[tokio::test]
async fn galata_markets_down_is_an_error_and_the_slot_stays_open() {
    let (held, _d, paths, m) = setup(json!({})).await;
    held.lock().unwrap().down = true;
    assert!(matches!(options::run(&m, &paths, NOW).await, Err(CheckError::Markets(_))));
    assert!(files::read_json::<Sent>(&paths.options()).unwrap().is_none(), "nothing kept");
    // Back within the slot's fifteen minutes: sent then.
    held.lock().unwrap().down = false;
    assert!(options::run(&m, &paths, NOW + 5 * 60_000).await.unwrap().is_some());
}
