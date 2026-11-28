//! Move-alert runs against a local stand-in for galata-markets whose prices
//! can be set: what they ask, what they say, and what they save.

mod support;

use std::sync::{Arc, Mutex};

use galata_watcher::alert::{Alert, Kind};
use galata_watcher::check::Markets;
use galata_watcher::files::{self, Paths};
use galata_watcher::moves::{self, Pins};
use galata_watcher::pnl;
use serde_json::{Value, json};
use support::{Held, Shared, seen};

const NOW: u64 = 1_795_184_220_000;
const STEP: u64 = 5 * 60_000;

struct Venue {
    held: Shared,
    url: String,
}

impl Venue {
    async fn with(prices: &[(&str, &str)]) -> Self {
        let held: Shared = Arc::new(Mutex::new(Held::default()));
        let url = support::serve(held.clone()).await;
        let v = Venue { held, url };
        v.set(prices);
        v
    }
    /// Prices by market as the watchlist names it.
    fn set(&self, prices: &[(&str, &str)]) {
        let mut h = self.held.lock().unwrap();
        for (m, p) in prices {
            let ticker = m.split_once(':').map_or(*m, |(_, t)| t);
            h.prices.insert(ticker.into(), json!({"price": seen(p, NOW)}));
        }
    }
    fn down(&self, down: bool) {
        self.held.lock().unwrap().down = down;
    }
    fn asked(&self) -> usize {
        self.held.lock().unwrap().asked.len()
    }
    fn data(&self, extra: Value) -> (tempfile::TempDir, Paths, Markets) {
        let (dir, token) = support::data(&self.url, json!({}));
        let paths = Paths::new(dir.path());
        write_config(&paths, &self.url, extra);
        let markets = Markets::new(&paths, token);
        (dir, paths, markets)
    }
}

fn write_config(paths: &Paths, url: &str, extra: Value) {
    let mut config = json!({"telegram_chat": "1", "markets_url": url, "watchlist": ["BTC", "ETH", "xyz:NVDA"]});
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
    let venue = Venue::with(&[("BTC", "61000"), ("ETH", "3000"), ("xyz:NVDA", "157.63")]).await;
    let (_d, paths, m) = venue.data(json!({}));

    let first = moves::run(&m, &paths, NOW).await.unwrap();
    assert!(first.alert.is_none(), "pinned silently");
    moves::commit(&paths, &first).unwrap();
    assert_eq!(pins(&paths).unwrap().pins.len(), 3);
    {
        let h = venue.held.lock().unwrap();
        assert_eq!(h.asked.len(), 1, "one question for every market: {:?}", h.asked);
        assert!(h.asked[0].starts_with("/v1/prices?venue=hyperliquid&tickers=BTC%2CETH%2CNVDA"), "{}", h.asked[0]);
    }

    venue.set(&[("BTC", "61500"), ("ETH", "3040"), ("xyz:NVDA", "160")]);
    let second = moves::run(&m, &paths, NOW + STEP).await.unwrap();
    let a = second.alert.clone().expect("ETH and NVDA moved");
    assert_eq!(a.kind, Kind::PriceMove);
    assert_eq!(a.text, "ETH up 1.3% to 3,040 (pinned 3,000)\nxyz:NVDA up 1.5% to 160 (pinned 157.63)");
    assert!(a.html.as_deref().unwrap().starts_with("▲ <b>ETH</b>"));
    moves::commit(&paths, &second).unwrap();
    let saved: Vec<Alert> = files::read_lines(&paths.alerts()).unwrap();
    assert_eq!(saved, vec![a]);
    assert_eq!(pins(&paths).unwrap().pins["BTC"].price.to_string(), "61000", "BTC stayed inside the step");

    let again = moves::run(&m, &paths, NOW + STEP + 1_000).await.unwrap();
    assert!(again.alert.is_none() && !again.changed, "a rerun measures from the new pins");
    assert!(files::read_json::<pnl::Sent>(&paths.markets()).unwrap().is_none(), "the market update's record is its own");
}

#[tokio::test]
async fn a_failure_before_the_pins_are_saved_alerts_the_move_again() {
    let venue = Venue::with(&[("BTC", "61000"), ("ETH", "3000"), ("xyz:NVDA", "157.63")]).await;
    let (_d, paths, m) = venue.data(json!({}));
    moves::commit(&paths, &moves::run(&m, &paths, NOW).await.unwrap()).unwrap();

    venue.set(&[("BTC", "62000")]);
    let lost = moves::run(&m, &paths, NOW + STEP).await.unwrap();
    assert!(lost.alert.is_some());
    // Printed and recorded, but the watcher stopped before writing moves.json.
    files::append_line(&paths.alerts(), lost.alert.as_ref().unwrap()).unwrap();

    let retry = moves::run(&m, &paths, NOW + 2 * STEP).await.unwrap();
    assert_eq!(retry.alert.expect("alerted again, not lost").text, "BTC up 1.6% to 62,000 (pinned 61,000)");
}

#[tokio::test]
async fn pins_survive_a_restart_and_a_move_made_meanwhile_is_alerted() {
    let venue = Venue::with(&[("BTC", "60000")]).await;
    let (_d, paths, m) = venue.data(json!({"watchlist": ["BTC"]}));
    moves::commit(&paths, &moves::run(&m, &paths, NOW).await.unwrap()).unwrap();
    venue.set(&[("BTC", "61800")]);
    let after_an_hour = moves::run(&m, &paths, NOW + 12 * STEP).await.unwrap();
    assert_eq!(after_an_hour.alert.unwrap().text, "BTC up 3.0% to 61,800 (pinned 60,000)");
    assert_eq!(after_an_hour.pins.pins["BTC"].price.to_string(), "61800");
}

#[tokio::test]
async fn switched_off_or_with_nothing_watched_nothing_is_asked_and_pins_are_forgotten() {
    let venue = Venue::with(&[("BTC", "61000"), ("ETH", "3000"), ("xyz:NVDA", "157.63")]).await;
    let (_d, paths, m) = venue.data(json!({}));
    moves::commit(&paths, &moves::run(&m, &paths, NOW).await.unwrap()).unwrap();

    write_config(&paths, &venue.url, json!({"move_alerts": false}));
    venue.down(true);
    let asked = venue.asked();
    let off = moves::run(&m, &paths, NOW + STEP).await.unwrap();
    assert!(off.alert.is_none() && off.changed);
    moves::commit(&paths, &off).unwrap();
    assert!(pins(&paths).unwrap().pins.is_empty());
    assert_eq!(venue.asked(), asked, "switched off: nothing asked");

    venue.down(false);
    write_config(&paths, &venue.url, json!({}));
    venue.set(&[("BTC", "70000")]);
    let on = moves::run(&m, &paths, NOW + 2 * STEP).await.unwrap();
    assert!(on.alert.is_none(), "switched back on: pinned afresh");

    venue.down(true);
    let asked = venue.asked();
    let (_d, paths, m) = venue.data(json!({"watchlist": []}));
    let idle = moves::run(&m, &paths, NOW).await.unwrap();
    assert!(idle.alert.is_none() && !idle.changed);
    assert_eq!(venue.asked(), asked, "an empty watchlist: no request to galata-markets");
}

#[tokio::test]
async fn a_delisted_market_is_skipped_and_the_others_are_still_checked() {
    let venue = Venue::with(&[("BTC", "61000")]).await;
    let (_d, paths, m) = venue.data(json!({"watchlist": ["BTC", "GONE"]}));
    moves::commit(&paths, &moves::run(&m, &paths, NOW).await.unwrap()).unwrap();
    venue.set(&[("BTC", "62000")]);
    let out = moves::run(&m, &paths, NOW + STEP).await.unwrap();
    assert_eq!(out.alert.unwrap().text, "BTC up 1.6% to 62,000 (pinned 61,000)");
    assert!(!out.pins.pins.contains_key("GONE"));
}

#[tokio::test]
async fn a_galata_markets_failure_saves_nothing() {
    let venue = Venue::with(&[]).await;
    venue.down(true);
    let (_d, paths, m) = venue.data(json!({}));
    assert!(moves::run(&m, &paths, NOW).await.is_err());
    assert!(pins(&paths).is_none());
}
