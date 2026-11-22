//! Move-alert runs against a fake venue whose prices can be set: what they
//! ask, what they say, and what they save.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use galata_desk_core::venue::{Transport, VenueError};
use galata_watcher::alert::{Alert, Kind};
use galata_watcher::files::{self, Paths};
use galata_watcher::moves::{self, Pins};
use galata_watcher::pnl;
use serde_json::{Value, json};

const ME: &str = "0x00000000000000000000000000000000000000aa";
const NOW: u64 = 1_795_184_220_000;
const STEP: u64 = 5 * 60_000;

/// Answers `metaAndAssetCtxs` with the mids it holds, and counts questions.
#[derive(Clone, Default)]
struct Venue {
    down: bool,
    mids: Arc<Mutex<HashMap<String, String>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Venue {
    fn with(prices: &[(&str, &str)]) -> Self {
        let v = Venue::default();
        v.set(prices);
        v
    }
    fn set(&self, prices: &[(&str, &str)]) {
        let mut mids = self.mids.lock().unwrap();
        for (m, p) in prices {
            mids.insert((*m).into(), (*p).into());
        }
    }
    fn asked(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

impl Transport for Venue {
    async fn post(&self, body: Value) -> Result<Vec<u8>, VenueError> {
        if self.down {
            return Err(VenueError::Unreachable("no connection".into()));
        }
        assert_eq!(body["type"], "metaAndAssetCtxs", "market figures only: {body}");
        let dex = body["dex"].as_str().unwrap().to_string();
        let mids = self.mids.lock().unwrap();
        let mut names: Vec<&String> = mids
            .keys()
            .filter(|m| m.split_once(':').map_or("", |(d, _)| d) == dex)
            .collect();
        names.sort();
        let universe: Vec<Value> = names.iter().map(|n| json!({"name": n, "szDecimals": 2, "maxLeverage": 10})).collect();
        let ctxs: Vec<Value> = names
            .iter()
            .map(|n| json!({"funding": "0", "openInterest": "1", "prevDayPx": "1", "dayNtlVlm": "1", "premium": null,
                            "oraclePx": mids[*n], "markPx": mids[*n], "midPx": mids[*n]}))
            .collect();
        self.asked.lock().unwrap().push(dex);
        Ok(serde_json::to_vec(&json!([{"universe": universe}, ctxs])).unwrap())
    }
}

fn data(extra: Value) -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path());
    write_config(&paths, extra);
    (dir, paths)
}

fn write_config(paths: &Paths, extra: Value) {
    let mut config = json!({"address": ME, "telegram_chat": "1", "watchlist": ["BTC", "ETH", "xyz:NVDA"]});
    for (k, v) in extra.as_object().unwrap() {
        config[k] = v.clone();
    }
    files::write_json(&paths.config(), &config).unwrap();
}

fn pins(paths: &Paths) -> Option<Pins> {
    files::read_json(&paths.moves()).unwrap()
}

#[tokio::test]
async fn the_first_run_pins_then_a_move_is_alerted_once() {
    let (_d, paths) = data(json!({}));
    let venue = Venue::with(&[("BTC", "61000"), ("ETH", "3000"), ("xyz:NVDA", "157.63")]);

    let first = moves::run(&venue, &paths, NOW).await.unwrap();
    assert!(first.alert.is_none(), "pinned silently");
    moves::commit(&paths, &first).unwrap();
    assert_eq!(pins(&paths).unwrap().pins.len(), 3);
    assert_eq!(venue.asked.lock().unwrap().clone(), ["", "xyz"], "one question per dex");

    venue.set(&[("BTC", "61500"), ("ETH", "3040"), ("xyz:NVDA", "160")]);
    let second = moves::run(&venue, &paths, NOW + STEP).await.unwrap();
    let a = second.alert.clone().expect("ETH and NVDA moved");
    assert_eq!(a.kind, Kind::PriceMove);
    assert_eq!(a.text, "ETH up 1.3% to 3,040 (pinned 3,000)\nxyz:NVDA up 1.5% to 160 (pinned 157.63)");
    assert!(a.html.as_deref().unwrap().starts_with("▲ <b>ETH</b>"));
    moves::commit(&paths, &second).unwrap();
    let saved: Vec<Alert> = files::read_lines(&paths.alerts()).unwrap();
    assert_eq!(saved, vec![a]);
    assert_eq!(pins(&paths).unwrap().pins["BTC"].price.to_string(), "61000", "BTC stayed inside the step");

    let again = moves::run(&venue, &paths, NOW + STEP + 1_000).await.unwrap();
    assert!(again.alert.is_none() && !again.changed, "a rerun measures from the new pins");
    assert!(files::read_json::<pnl::Sent>(&paths.markets()).unwrap().is_none(), "the market update's record is its own");
}

#[tokio::test]
async fn a_failure_before_the_pins_are_saved_alerts_the_move_again() {
    let (_d, paths) = data(json!({}));
    let venue = Venue::with(&[("BTC", "61000"), ("ETH", "3000"), ("xyz:NVDA", "157.63")]);
    moves::commit(&paths, &moves::run(&venue, &paths, NOW).await.unwrap()).unwrap();

    venue.set(&[("BTC", "62000")]);
    let lost = moves::run(&venue, &paths, NOW + STEP).await.unwrap();
    assert!(lost.alert.is_some());
    // Printed and recorded, but the watcher stopped before writing moves.json.
    files::append_line(&paths.alerts(), lost.alert.as_ref().unwrap()).unwrap();

    let retry = moves::run(&venue, &paths, NOW + 2 * STEP).await.unwrap();
    assert_eq!(retry.alert.expect("alerted again, not lost").text, "BTC up 1.6% to 62,000 (pinned 61,000)");
}

#[tokio::test]
async fn pins_survive_a_restart_and_a_move_made_meanwhile_is_alerted() {
    let (_d, paths) = data(json!({"watchlist": ["BTC"]}));
    let venue = Venue::with(&[("BTC", "60000")]);
    moves::commit(&paths, &moves::run(&venue, &paths, NOW).await.unwrap()).unwrap();
    venue.set(&[("BTC", "61800")]);
    let after_an_hour = moves::run(&venue, &paths, NOW + 12 * STEP).await.unwrap();
    assert_eq!(after_an_hour.alert.unwrap().text, "BTC up 3.0% to 61,800 (pinned 60,000)");
    assert_eq!(after_an_hour.pins.pins["BTC"].price.to_string(), "61800");
}

#[tokio::test]
async fn switched_off_or_with_nothing_watched_the_venue_is_not_asked_and_pins_are_forgotten() {
    let (_d, paths) = data(json!({}));
    let venue = Venue::with(&[("BTC", "61000"), ("ETH", "3000"), ("xyz:NVDA", "157.63")]);
    moves::commit(&paths, &moves::run(&venue, &paths, NOW).await.unwrap()).unwrap();

    write_config(&paths, json!({"move_alerts": false}));
    let down = Venue { down: true, ..Venue::default() };
    let off = moves::run(&down, &paths, NOW + STEP).await.unwrap();
    assert!(off.alert.is_none() && off.changed);
    moves::commit(&paths, &off).unwrap();
    assert!(pins(&paths).unwrap().pins.is_empty());

    write_config(&paths, json!({}));
    venue.set(&[("BTC", "70000")]);
    let on = moves::run(&venue, &paths, NOW + 2 * STEP).await.unwrap();
    assert!(on.alert.is_none(), "switched back on: pinned afresh");

    let (_d, paths) = data(json!({"watchlist": []}));
    let idle = moves::run(&down, &paths, NOW).await.unwrap();
    assert!(idle.alert.is_none() && !idle.changed);
    assert_eq!(down.asked(), 0);
}

#[tokio::test]
async fn a_venue_failure_saves_nothing() {
    let (_d, paths) = data(json!({}));
    let down = Venue { down: true, ..Venue::default() };
    assert!(moves::run(&down, &paths, NOW).await.is_err());
    assert!(pins(&paths).is_none());
}
