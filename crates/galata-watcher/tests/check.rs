//! The minute check against a local stand-in for galata-markets: the call
//! levels, judged from each armed market's high and low since the previous
//! check; Hyperliquid positions near liquidation, judged against their
//! markets' marks; what it saves; and what it leaves alone when
//! galata-markets fails. Fills, liquidations and Derive subaccounts near
//! liquidation are the stream's (`stream.rs`).

mod support;

use std::sync::{Arc, Mutex};

use galata_watcher::alert::Kind;
use galata_watcher::check::{self, CheckError, Health, Markets};
use galata_watcher::files::{self, Paths};
use galata_watcher::state::State;
use serde_json::{Value, json};
use support::{Held, Shared, seen};

const MIN: u64 = 60_000;
/// 2026-11-19 00:00 UTC.
const DAY: u64 = 1_795_046_400_000;

struct Run {
    held: Shared,
    _dir: tempfile::TempDir,
    paths: Paths,
    markets: Markets,
}

async fn setup(extra: Value) -> Run {
    let held: Shared = Arc::new(Mutex::new(Held::default()));
    let url = support::serve(held.clone()).await;
    let (dir, token) = support::data(&url, extra);
    let paths = Paths::new(dir.path());
    let markets = Markets::new(&paths, token);
    Run { held, _dir: dir, paths, markets }
}

fn levels() -> Value {
    json!({"levels": [
        {"id": "btc-58k", "market": "BTC", "price": "58000", "direction": "below", "note": "support"},
        {"id": "nvda-210", "market": "xyz:NVDA", "price": "210", "direction": "above"}
    ]})
}

fn state_at(paths: &Paths, last_ok: u64) {
    State {
        last_ok_ms: Some(last_ok),
        ..State::default()
    }
    .save(&paths.state())
    .unwrap();
}

#[tokio::test]
async fn a_level_crossed_since_the_last_check_fires_once() {
    let r = setup(levels()).await;
    let now = DAY + 3 * 60 * MIN;
    state_at(&r.paths, now - MIN);
    r.held.lock().unwrap().prices.insert("BTC".into(), json!({"price": seen("58100", now), "high": seen("58400", now - 50_000), "low": seen("57950", now - 30_000)}));

    let first = check::run(&r.markets, &r.paths, now).await.unwrap();
    assert_eq!(first.alerts.len(), 1);
    let a = &first.alerts[0];
    assert_eq!((a.kind, a.text.as_str()), (Kind::Level, "BTC crossed below 58,000: support"));
    assert_eq!(a.event_ms, now - 30_000, "when the low was seen");
    check::commit(&r.paths, &first).unwrap();

    let again = check::run(&r.markets, &r.paths, now + MIN).await.unwrap();
    assert!(again.alerts.is_empty(), "a fired level stays fired");
    let logged: Vec<Value> = files::read_lines(&r.paths.alerts()).unwrap();
    assert_eq!(logged.len(), 1);

    // Asked once a check, for the armed markets by ticker, since the window.
    let asked: Vec<String> = r.held.lock().unwrap().asked.iter().filter(|a| a.starts_with("/v1/prices")).cloned().collect();
    assert_eq!(asked.len(), 2);
    let since = (now - 2 * MIN) * 1_000;
    assert_eq!(asked[0], format!("/v1/prices?venue=hyperliquid&tickers=BTC%2CNVDA&since={since}"));
    assert!(asked[1].contains("tickers=NVDA&"), "BTC fired: only NVDA is armed: {}", asked[1]);
}

#[tokio::test]
async fn a_market_galata_markets_does_not_serve_is_not_judged() {
    let r = setup(levels()).await;
    state_at(&r.paths, DAY);
    // Neither is served: NVDA absent, BTC absent.
    let out = check::run(&r.markets, &r.paths, DAY + MIN).await.unwrap();
    assert!(out.alerts.is_empty());
    assert_eq!(out.state.last_ok_ms, Some(DAY + MIN));
}

#[tokio::test]
async fn with_no_armed_level_and_no_hyperliquid_account_nothing_is_asked() {
    let r = setup(json!({"accounts": [{"venue": "derive-xyz", "alias": "purse_s3"}]})).await;
    let out = check::run(&r.markets, &r.paths, DAY + MIN).await.unwrap();
    assert!(out.alerts.is_empty());
    assert!(r.held.lock().unwrap().asked.is_empty());
}

#[tokio::test]
async fn a_galata_markets_failure_leaves_state_untouched_and_records_health() {
    let mut config = levels();
    config["accounts"] = json!([{"venue": "hyperliquid", "alias": "acct"}]);
    let r = setup(config).await;
    state_at(&r.paths, DAY);
    let before = std::fs::read(r.paths.state()).unwrap();
    r.held.lock().unwrap().down = true;
    let err = check::run(&r.markets, &r.paths, DAY + MIN).await.unwrap_err();
    assert!(matches!(err, CheckError::Markets(_)), "{err}");
    check::record_failure(&r.paths, &err, DAY + MIN).unwrap();
    assert_eq!(std::fs::read(r.paths.state()).unwrap(), before);
    let health: Health = files::read_json(&r.paths.health()).unwrap().unwrap();
    assert!(health.last_error.unwrap().starts_with("galata-markets: "));
}

#[tokio::test]
async fn an_invalid_configuration_or_no_markets_url_is_a_config_error() {
    let r = setup(levels()).await;
    files::write_json(&r.paths.config(), &json!({"address": "nope"})).unwrap();
    assert!(matches!(check::run(&r.markets, &r.paths, DAY).await.unwrap_err(), CheckError::Config(_)));

    let mut no_url = levels();
    no_url["telegram_chat"] = json!("1");
    files::write_json(&r.paths.config(), &no_url).unwrap();
    match check::run(&r.markets, &r.paths, DAY).await.unwrap_err() {
        CheckError::Config(p) => assert!(p[0].starts_with("`markets_url`"), "{p:?}"),
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn levels_are_not_judged_over_downtime() {
    let r = setup(levels()).await;
    // Down for five hours: only the last two minutes are asked.
    state_at(&r.paths, DAY);
    let now = DAY + 5 * 60 * MIN;
    check::run(&r.markets, &r.paths, now).await.unwrap();
    let asked = r.held.lock().unwrap().asked.clone();
    assert!(asked[0].ends_with(&format!("since={}", (now - 2 * MIN) * 1_000)), "{asked:?}");
}

// ---- Hyperliquid near liquidation (hyperliquid-marks-from-market-prices) --

/// `acct` holding ETH (liquidation 2,600), SOL (no liquidation price) and BTC
/// (whose mark is stale), each row without a mark, as galata-markets serves
/// Hyperliquid's.
async fn near_setup() -> Run {
    let r = setup(json!({"accounts": [{"venue": "hyperliquid", "alias": "acct"}]})).await;
    {
        let mut h = r.held.lock().unwrap();
        let position = |ticker: &str, size: &str, liquidation: Option<&str>| {
            support::row("hyperliquid", "acct", DAY, json!({"ticker": ticker, "size": size, "mark": null, "liquidation_price": liquidation}))
        };
        h.set_now("hyperliquid", "acct", "positions", vec![position("ETH", "2", Some("2600")), position("SOL", "-5", None), position("BTC", "1", Some("59000"))]);
        h.prices.insert("SOL".into(), json!({"price": seen("140", DAY), "mark": seen("140", DAY)}));
    }
    r
}

/// ETH's mark, as of `at`; BTC's, six minutes older than `at`.
fn marks(r: &Run, eth: &str, at: u64) {
    let mut h = r.held.lock().unwrap();
    h.prices.insert("ETH".into(), json!({"price": seen(eth, at), "mark": seen(eth, at)}));
    h.prices.insert("BTC".into(), json!({"price": seen("60000", at - 6 * MIN), "mark": seen("60000", at - 6 * MIN)}));
}

async fn check_at(r: &Run, at: u64) -> Vec<galata_watcher::alert::Alert> {
    let out = check::run(&r.markets, &r.paths, at).await.unwrap();
    check::commit(&r.paths, &out).unwrap();
    out.alerts
}

#[tokio::test]
async fn an_unchanged_position_whose_mark_moves_into_the_zone_is_alerted_against_that_mark() {
    let r = near_setup().await;
    let t = DAY + 10 * MIN;
    marks(&r, "3200", t);
    assert!(check_at(&r, t).await.is_empty(), "3,200 is 18.75% from 2,600");

    // The position row is unchanged; only the market's mark moves.
    marks(&r, "3000", t + MIN);
    let alerts = check_at(&r, t + MIN).await;
    assert_eq!(alerts.len(), 1, "ETH only: SOL has no liquidation price, BTC's mark is stale: {alerts:?}");
    let a = &alerts[0];
    assert_eq!((a.kind, a.text.as_str()), (Kind::NearLiquidation, "ETH near liquidation on acct: mark 3,000, liquidation 2,600, 13.3% away"));
    assert_eq!((a.price, a.account.as_deref()), (Some("3000".parse().unwrap()), Some("hyperliquid/acct")));

    // Ten minutes on, nearer but not below half the distance: quiet.
    marks(&r, "2950", t + 11 * MIN);
    assert!(check_at(&r, t + 11 * MIN).await.is_empty(), "11.9%: rate-limited");
    // Below half the distance: alerted again.
    marks(&r, "2700", t + 12 * MIN);
    let again = check_at(&r, t + 12 * MIN).await;
    assert_eq!(again.len(), 1);
    assert!(again[0].text.ends_with("3.7% away"), "{}", again[0].text);

    let saved = State::load(&r.paths.state()).unwrap();
    assert_eq!(saved.near_positions.keys().collect::<Vec<_>>(), ["hyperliquid/acct/ETH"]);
}
