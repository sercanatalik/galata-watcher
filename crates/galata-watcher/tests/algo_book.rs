//! The algo book update against a local stand-in for galata-markets
//! (`add-algo-book-update`, task 4.1): what it says of the accounts the
//! algos trade on, that it is sent once an hour, and when it is not sent.
//! Every account, strategy and figure here is invented.

mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use galata_watcher::alert::{Kind, Topic};
use galata_watcher::algoupdate::{self, Outcome};
use galata_watcher::check::{CheckError, Markets};
use galata_watcher::files::{self, Paths};
use galata_watcher::pnl::Sent;
use serde_json::{Value, json};
use support::{Held, Shared};

const MIN: u64 = 60_000;
const HOUR: u64 = 60 * MIN;
/// 14:00 in Tokyo on 2026-11-18.
const AT_14: u64 = 1_794_978_000_000;
/// 14:01: inside the 14:00 hour's grace.
const NOW: u64 = AT_14 + MIN;

/// One strategy's row at the drill-down's first level.
fn strategy(name: &str, total: Option<&str>, exposure: Value) -> Value {
    json!({"strategy": name, "total": total, "exposure": exposure, "unvalued": [], "stale": false})
}

/// An account's drill-down for each period: `(strategy, [3h, 6h, 24h, 30d,
/// all], exposure)`.
fn periods(rows: &[(&str, [Option<&str>; 5], Value)]) -> BTreeMap<String, Vec<Value>> {
    ["3h", "6h", "24h", "30d", "all"]
        .iter()
        .enumerate()
        .map(|(i, p)| (p.to_string(), rows.iter().map(|(name, totals, exposure)| strategy(name, totals[i], exposure.clone())).collect()))
        .collect()
}

/// One fill of `order` on `account` (`venue`, `alias`): `(side, size, price)`.
fn fill(account: (&str, &str), ticker: &str, order: &str, traded: (&str, &str, &str), at_ms: u64) -> Value {
    let (side, size, price) = traded;
    support::row(account.0, account.1, at_ms, json!({"ticker": ticker, "side": side, "size": size, "price": price, "fee": "0.1", "order_id": order, "trade_id": format!("{order}-1")}))
}

/// `a1` on the real account `hyperliquid/shared`, beside orders placed by
/// hand and an opening holding, which the drill-down states as strategies
/// of their own; `a2` and `a3` on their paper accounts, `a3` disabled; and
/// `paper/alpha`, traded from the desk and named by no algo.
fn held() -> Shared {
    let held: Shared = Arc::new(Mutex::new(Held::default()));
    {
        let mut h = held.lock().unwrap();
        h.account("hyperliquid", "shared");
        h.account("paper", "p2");
        h.account("paper", "alpha");
        h.algos = Some(vec![
            json!({"name": "a1", "alias": "p1", "enabled": true, "account": "hyperliquid/shared", "number": 1}),
            json!({"name": "a2", "alias": "p2", "enabled": true}),
            json!({"name": "a3", "alias": "p3", "enabled": false}),
        ]);
        let btc = json!({"BTC": {"net": "12000", "units": 0.2}});
        let eth = json!({"ETH": {"net": "-574", "units": -0.4}});
        let sol = json!({"SOL": {"net": "900", "units": 15}});
        h.strategies.insert(
            "hyperliquid/shared".into(),
            periods(&[
                ("a1", [Some("20"), Some("45"), Some("120"), Some("573.4"), Some("610")], btc.clone()),
                ("hyperliquid", [Some("15"), Some("15"), Some("15"), Some("15"), Some("-40")], json!({"SOL": {"net": "-9000", "units": -150}})),
                ("opening", [Some("0"), Some("0"), Some("0"), Some("0"), None], json!({"SOL": {"net": "9000", "units": 150}})),
            ]),
        );
        h.strategies.insert("paper/p2".into(), periods(&[("a2", [Some("0"), Some("0"), Some("0"), Some("100"), Some("104")], eth.clone())]));
        h.strategies.insert("paper/p3".into(), periods(&[("a3", [Some("0"), Some("0"), Some("0"), Some("-30"), Some("-17")], sol.clone())]));
        h.strategies.insert("paper/alpha".into(), periods(&[("trend", [Some("999"); 5], json!({}))]));
        h.instruments.insert("hyperliquid/shared/a1".into(), vec![json!({"ticker": "BTC", "size": "0.2", "exposure": btc, "unrealised": "480"})]);
        h.instruments.insert("paper/p2/a2".into(), vec![json!({"ticker": "ETH", "size": "-0.4", "exposure": eth, "unrealised": "3"})]);
        h.instruments.insert("paper/p3/a3".into(), vec![json!({"ticker": "SOL", "size": "15", "exposure": sol, "unrealised": "13"})]);
        h.strategy_fills.insert(
            "paper/p2/a2".into(),
            vec![
                fill(("paper", "p2"), "ETH", "o-9", ("ask", "0.25", "1452"), NOW - 2 * HOUR),
                fill(("paper", "p2"), "ETH", "o-9", ("ask", "0.15", "1450"), NOW - 2 * HOUR - 300),
                fill(("paper", "p2"), "ETH", "o-1", ("bid", "1", "1400"), NOW - 40 * 24 * HOUR),
            ],
        );
        h.strategy_fills.insert("hyperliquid/shared/a1".into(), vec![fill(("hyperliquid", "shared"), "BTC", "77", ("bid", "0.2", "61240"), NOW - 5 * HOUR)]);
        // What an update must never state: the account's worth and address.
        h.set_now("hyperliquid", "shared", "margin", vec![support::row("hyperliquid", "shared", NOW, json!({"account_value": "100000", "address": "0x00000000000000000000000000000000000000aa"}))]);
    }
    held
}

/// Tokyo, with the algos topic configured.
async fn setup_with(held: Shared, extra: Value) -> (Shared, tempfile::TempDir, Paths, Markets) {
    let url = support::serve(held.clone()).await;
    let mut config = json!({"digest": {"time": "07:00", "zone": "Asia/Tokyo"}, "telegram_topics": {"algos": 77}});
    for (k, v) in extra.as_object().unwrap() {
        config[k] = v.clone();
    }
    let (dir, token) = support::data(&url, config);
    let paths = Paths::new(dir.path());
    let markets = Markets::new(&paths, token);
    (held, dir, paths, markets)
}

async fn setup(extra: Value) -> (Shared, tempfile::TempDir, Paths, Markets) {
    setup_with(held(), extra).await
}

async fn due(m: &Markets, paths: &Paths, at: u64) -> Option<Outcome> {
    algoupdate::run(m, paths, at).await.unwrap()
}

#[tokio::test]
async fn on_the_hour_one_update_states_the_live_algos_and_is_sent_once() {
    let (held, _dir, paths, m) = setup(json!({})).await;
    let outcome = due(&m, &paths, NOW).await.expect("due");
    let a = outcome.alert.clone().expect("something to state");
    assert_eq!((a.id.as_str(), a.kind, a.kind.topic()), ("algo-book-2026-11-18T14:00", Kind::AlgoBook, Topic::Algos));
    assert!(a.standing.is_none() && a.account.is_none(), "a new message each hour");
    assert_eq!(
        a.text,
        "Algo book, 14:00\n\
         PnL ($) 3h 6h 24h 30D All\n\
         Live +20 +45 +120 +573 +610\n \
         a1 +20 +45 +120 +573 +610\n\
         Positions ($) Δ uPnL\n\
         a1\n \
         BTC +12.0k +480\n\
         Last trades ($):\n\
         a1\n \
         BTC 5h +12.2k @61,240\n\
         3h-30D realised; All with open."
    );
    assert!(a.html.as_deref().unwrap().starts_with("🤖 <b>Algo book, 14:00</b>"));
    // The algos' paper accounts are not the live book: never asked about.
    assert_eq!(held.lock().unwrap().asked_of("/v1/strategies/paper/p2"), 0);
    assert_eq!(held.lock().unwrap().asked_of("/v1/strategies/paper/p3"), 0);
    // The hand-traded paper account is no algo's: never asked about. Nor are
    // the hand's orders and the opening holding on the shared account: they
    // have no row, count in no total, and their instruments are not read.
    assert_eq!(held.lock().unwrap().asked_of("/v1/strategies/paper/alpha"), 0);
    assert_eq!(held.lock().unwrap().asked_of("/v1/strategies/hyperliquid/shared/hyperliquid"), 0);
    assert_eq!(held.lock().unwrap().asked_of("/v1/strategies/hyperliquid/shared/opening"), 0);
    assert!(!a.text.contains("9,000") && !a.text.contains("opening") && !a.text.contains("hyperliquid"), "{}", a.text);
    // Like every alert, no account value and no address.
    for t in [a.text.as_str(), a.html.as_deref().unwrap()] {
        assert!(!t.contains("100,000") && !t.contains("100000") && !t.contains("0x"), "{t}");
    }

    algoupdate::commit(&paths, &outcome).unwrap();
    let kept: Vec<galata_watcher::alert::Alert> = files::read_lines(&paths.alerts()).unwrap();
    assert_eq!(kept.iter().map(|a| a.kind).collect::<Vec<_>>(), [Kind::AlgoBook]);
    let sent: Sent = files::read_json(&paths.algo_book()).unwrap().unwrap();
    assert_eq!(sent.last_slot.as_deref(), Some("2026-11-18T14:00"));
    assert!(due(&m, &paths, NOW + 5 * MIN).await.is_none(), "asked again within the hour");
    let next = due(&m, &paths, AT_14 + HOUR + 30_000).await.expect("the next hour");
    assert_eq!(next.alert.unwrap().id, "algo-book-2026-11-18T15:00");
}

#[tokio::test]
async fn an_hour_missed_is_not_sent_late_and_the_night_is_no_exception() {
    let (_held, _dir, paths, m) = setup(json!({})).await;
    assert!(due(&m, &paths, AT_14 + 21 * MIN).await.is_none(), "down from 13:55 to 14:20");
    assert!(due(&m, &paths, AT_14 + 30 * MIN).await.is_none(), "not on the half hour");
    // 03:00 in Tokyo the same day.
    let night = due(&m, &paths, AT_14 - 11 * HOUR).await.expect("at night");
    assert!(night.alert.unwrap().text.starts_with("Algo book, 03:00\n"));
}

#[tokio::test]
async fn switched_off_or_without_the_algos_topic_nothing_is_asked_or_kept() {
    for extra in [json!({"algo_book": false}), json!({"telegram_topics": {"risk": 42}}), json!({"telegram_topics": null})] {
        let (held, _dir, paths, m) = setup(extra.clone()).await;
        assert!(due(&m, &paths, NOW).await.is_none(), "{extra}");
        assert!(held.lock().unwrap().asked.is_empty(), "{extra}");
        assert!(!paths.algo_book().exists(), "{extra}");
    }
}

#[tokio::test]
async fn an_hour_with_nothing_to_state_is_recorded_and_sends_nothing() {
    let quiet = held();
    {
        let mut h = quiet.lock().unwrap();
        for (account, name) in [("hyperliquid/shared", "a1"), ("paper/p2", "a2"), ("paper/p3", "a3")] {
            h.strategies.insert(account.into(), periods(&[(name, [Some("0"), Some("0"), Some("0"), Some("40"), Some("40")], json!({}))]));
        }
    }
    let (_held, _dir, paths, m) = setup_with(quiet, json!({})).await;
    let outcome = due(&m, &paths, NOW).await.expect("the hour is due");
    assert!(outcome.alert.is_none());
    algoupdate::commit(&paths, &outcome).unwrap();
    assert!(!paths.alerts().exists(), "nothing in the alert history");
    assert!(due(&m, &paths, NOW + 5 * MIN).await.is_none(), "not asked again at 14:06");

    // A registry naming no algo, and a galata-markets without one.
    for algos in [Some(Vec::new()), None] {
        let none = held();
        none.lock().unwrap().algos = algos;
        let (_held, _dir, paths, m) = setup_with(none, json!({})).await;
        assert!(due(&m, &paths, NOW).await.expect("due").alert.is_none());
    }
}

#[tokio::test]
async fn an_account_that_cannot_be_read_is_named_and_the_rest_is_sent() {
    let (held, _dir, paths, m) = setup(json!({})).await;
    held.lock().unwrap().refused.push("/v1/strategies/hyperliquid/shared".into());
    let a = due(&m, &paths, NOW).await.expect("due").alert.expect("the unreadable account is said");
    assert!(!a.text.contains("hyperliquid"), "the account is named by its alias: {}", a.text);
    assert_eq!(a.text, "Algo book, 14:00\nPnL ($) 3h 6h 24h 30D All\nLive n/a n/a n/a n/a n/a\nNo open positions.\nshared: could not be read.");
    assert!(!a.text.contains("a1"), "{}", a.text);
}

#[tokio::test]
async fn a_registry_that_refuses_fails_the_ask_and_the_next_ask_sends_the_hour() {
    let (held, _dir, paths, m) = setup(json!({})).await;
    held.lock().unwrap().refused.push("/v1/algos".into());
    let refused = algoupdate::run(&m, &paths, NOW).await;
    assert!(matches!(refused, Err(CheckError::Markets(_))), "{refused:?}");
    assert!(!paths.algo_book().exists(), "the hour does not count as sent");
    held.lock().unwrap().refused.clear();
    let a = due(&m, &paths, NOW + 5 * MIN).await.expect("still within the grace").alert.unwrap();
    assert_eq!(a.id, "algo-book-2026-11-18T14:00");
}

#[tokio::test]
async fn an_algo_the_configuration_hides_is_left_out_and_a_disabled_one_holding_is_stated() {
    let held = held();
    {
        let mut h = held.lock().unwrap();
        // `a4`, disabled, still holds on the shared account.
        h.algos.as_mut().unwrap().push(json!({"name": "a4", "alias": "p4", "enabled": false, "account": "hyperliquid/shared"}));
        let sol = json!({"SOL": {"net": "900", "units": 15}});
        h.strategies.insert(
            "hyperliquid/shared".into(),
            periods(&[
                ("a1", [Some("20"), Some("45"), Some("120"), Some("573.4"), Some("610")], json!({"BTC": {"net": "12000", "units": 0.2}})),
                ("a4", [Some("0"), Some("0"), Some("0"), Some("-30"), Some("-17")], sol.clone()),
            ]),
        );
        h.instruments.insert("hyperliquid/shared/a4".into(), vec![json!({"ticker": "SOL", "size": "15", "exposure": sol, "unrealised": "13"})]);
    }
    let (held, _dir, paths, m) = setup_with(held, json!({"algo_book_hide": ["a1"]})).await;
    let a = due(&m, &paths, NOW).await.expect("due").alert.unwrap();
    assert!(a.text.contains("\nLive +0 +0 +0 -30 -17\n a4 +0 +0 +0 -30 -17\n"), "hidden a1 counts in no total: {}", a.text);
    assert!(a.text.contains("\na4\n SOL +900 +13\n"), "{}", a.text);
    assert!(!a.text.contains("a1") && !a.text.contains("BTC"), "no row, no positions, no trades: {}", a.text);
    assert_eq!(held.lock().unwrap().asked_of("/v1/strategies/hyperliquid/shared/a1"), 0, "a hidden algo is not read");
}

#[tokio::test]
async fn a_strategys_start_is_said_and_a_markets_without_the_short_periods_reads_n_a() {
    let held = held();
    {
        let mut h = held.lock().unwrap();
        // `a1` counts from 2026-11-17 22:30 UTC: 07:30 on the 18th in Tokyo.
        let periods = h.strategies.get_mut("hyperliquid/shared").unwrap();
        for rows in periods.values_mut() {
            rows[0]["pnl_from"] = json!(1_794_954_600_000_000i64);
        }
        // Served by a galata-markets from before 3h and 6h.
        periods.remove("3h");
        periods.remove("6h");
    }
    let (_held, _dir, paths, m) = setup_with(held, json!({})).await;
    let a = due(&m, &paths, NOW).await.expect("due").alert.unwrap();
    assert!(a.text.contains("\nLive n/a n/a +120 +573 +610\n a1 n/a n/a +120 +573 +610\n"), "{}", a.text);
    assert!(a.text.ends_with("3h-30D realised; All with open.\na1: All from 18 Nov 07:30."), "{}", a.text);
}
