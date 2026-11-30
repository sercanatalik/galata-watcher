//! Algo trades and switches (`add-algo-trade-alerts`): the accounts followed,
//! one message per algo order, and an enable or disable as one message.
//! Every name is a placeholder; sizes and prices are synthetic.

use axum::Router;
use axum::routing::get;
use galata_watcher::alert::{Alert, Kind, LATE_MS, Topic};
use galata_watcher::client::{self, AccountRef, AlgoListed, Client};
use galata_watcher::config::{self, Config};
use galata_watcher::stream::{self, COMBINE_MS, StreamState};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn cfg() -> Config {
    config::check(&json!({"telegram_chat": "1"})).unwrap().config
}

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

/// An event's time, and when the watcher handles it.
const AT_MS: u64 = 1_000_000;

fn p1() -> AccountRef {
    AccountRef::new("paper", "p1")
}

fn row(account: &AccountRef, fields: Value) -> client::Row {
    let mut r = json!({
        "venue": account.venue, "account": account.alias, "dex": null, "ticker": "HYPE",
        "at_micros": AT_MS * 1_000, "recv_micros": AT_MS * 1_000,
    });
    for (k, v) in fields.as_object().unwrap() {
        r[k] = v.clone();
    }
    r.as_object().unwrap().clone()
}

fn fill(account: &AccountRef, order: &str, trade: &str, side: &str, size: &str, price: &str, start: Option<&str>) -> client::Row {
    let mut f = json!({
        "side": side, "size": size, "price": price, "order_id": order, "trade_id": trade,
        "instrument_venue": "hyperliquid",
    });
    if let Some(s) = start {
        f["start_position"] = json!(s);
    }
    row(account, f)
}

fn update(account: &AccountRef, order: &str, order_type: &str, size: &str, remaining: &str, status: &str) -> client::Row {
    row(account, json!({
        "side": "bid", "order_id": order, "order_type": order_type, "is_trigger": false,
        "size": size, "remaining": remaining, "status": status,
    }))
}

fn algo(name: &str, alias: &str, enabled: bool, by: &str, at: i64) -> AlgoListed {
    serde_json::from_value(json!({
        "name": name, "alias": alias, "enabled": enabled, "changed_by": by, "changed_at": at,
    }))
    .unwrap()
}

/// A state that knows `a1` trades on `paper/p1`.
fn with_a1() -> StreamState {
    let mut s = StreamState::default();
    assert!(s.take_algos(&[algo("a1", "p1", true, "operator", 1)], 0).is_empty(), "the first read announces nothing");
    s
}

#[test]
fn a_filled_market_buy_is_one_message_with_the_position_after() {
    let mut s = with_a1();
    let c = cfg();
    let mut out = s.handle(&p1(), "order_updates", &[update(&p1(), "a1-r-1", "market", "15.61", "0", "filled")], &c, AT_MS);
    out.extend(s.handle(&p1(), "fills", &[fill(&p1(), "a1-r-1", "t1", "bid", "15.61", "64.04", Some("0"))], &c, AT_MS));
    let [a] = &out[..] else { panic!("one message at once: {out:?}") };
    assert_eq!(a.kind, Kind::AlgoTrade);
    assert_eq!(a.kind.topic(), Topic::Algos);
    assert_eq!(a.id, "algo-paper-p1-a1-r-1");
    assert_eq!((a.size, a.price), (Some(d("15.61")), Some(d("64.04"))));
    assert_eq!(a.text, "a1 bought 15.61 HYPE (hyperliquid) at 64.04\nposition 15.61 HYPE");
    assert!(!a.late);
}

#[test]
fn two_fills_of_one_order_are_one_message_at_their_average() {
    let mut s = with_a1();
    let c = cfg();
    let fills = [
        fill(&p1(), "a1-r-2", "t1", "ask", "10", "64.00", Some("20")),
        fill(&p1(), "a1-r-2", "t2", "ask", "5", "64.30", Some("10")),
    ];
    assert!(s.handle(&p1(), "fills", &fills, &c, AT_MS).is_empty(), "held: no update yet");
    let later = s.tick(&c, AT_MS + COMBINE_MS);
    let [a] = &later[..] else { panic!("{later:?}") };
    assert_eq!((a.kind, a.size, a.price), (Kind::AlgoTrade, Some(d("15")), Some(d("64.1"))));
    assert!(a.text.starts_with("a1 sold 15 HYPE (hyperliquid) at 64.1\nposition 5 HYPE"), "{}", a.text);
}

#[test]
fn a_fill_with_no_start_states_no_position_and_a_late_one_says_so() {
    let mut s = with_a1();
    let c = cfg();
    s.handle(&p1(), "fills", &[fill(&p1(), "a1-r-3", "t1", "bid", "1", "64", None)], &c, AT_MS);
    let found = AT_MS + LATE_MS + COMBINE_MS + 1;
    let later = s.tick(&c, found);
    let [a] = &later[..] else { panic!("{later:?}") };
    assert!(!a.text.contains("position"), "{}", a.text);
    assert!(a.late, "found more than three minutes after the fill");
}

#[test]
fn an_algo_account_never_makes_a_risk_alert() {
    // A stop-type order on an algo's account is still its trade.
    let mut s = with_a1();
    let c = cfg();
    s.handle(&p1(), "order_updates", &[update(&p1(), "a1-r-4", "Stop Market", "1", "0", "filled")], &c, AT_MS);
    let out = s.handle(&p1(), "fills", &[fill(&p1(), "a1-r-4", "t1", "bid", "1", "64", Some("0"))], &c, AT_MS);
    assert_eq!(out.iter().map(|a| a.kind).collect::<Vec<_>>(), [Kind::AlgoTrade]);
    // A fill whose order is never seen is the algo's trade, not unclassified.
    s.handle(&p1(), "fills", &[fill(&p1(), "a1-r-5", "t1", "bid", "1", "64", Some("1"))], &c, AT_MS);
    let later = s.tick(&c, AT_MS + COMBINE_MS);
    assert_eq!(later.iter().map(|a| a.kind).collect::<Vec<_>>(), [Kind::AlgoTrade]);
}

#[test]
fn a_hand_traded_paper_account_makes_nothing() {
    let mut s = with_a1();
    let c = cfg();
    let alpha = AccountRef::new("paper", "alpha");
    let mut out = s.handle(&alpha, "order_updates", &[update(&alpha, "o1", "limit", "1", "0", "filled")], &c, AT_MS);
    out.extend(s.handle(&alpha, "fills", &[fill(&alpha, "o1", "t1", "bid", "1", "64", Some("0"))], &c, AT_MS));
    out.extend(s.tick(&c, AT_MS + COMBINE_MS));
    assert!(out.is_empty(), "{out:?}");
}

#[test]
fn an_enable_or_disable_is_one_message_once() {
    let mut s = with_a1();
    assert!(s.take_algos(&[algo("a1", "p1", true, "operator", 1)], 10).is_empty(), "unchanged");
    let out = s.take_algos(&[algo("a1", "p1", false, "controlboard", 2_000_000)], 20);
    let [a]: &[Alert] = &out[..] else { panic!("{out:?}") };
    assert_eq!((a.kind, a.id.as_str()), (Kind::AlgoSwitch, "algo-a1-2000000"));
    assert_eq!(a.text, "a1 disabled by controlboard");
    assert_eq!(a.event_ms, 2_000);
    assert!(s.take_algos(&[algo("a1", "p1", false, "controlboard", 2_000_000)], 30).is_empty(), "said once");
    // A new algo is followed, and not announced.
    assert!(s.take_algos(&[algo("a1", "p1", false, "controlboard", 2_000_000), algo("a2", "p2", true, "operator", 3)], 40).is_empty());
    assert_eq!(s.algos.get("paper/p2").map(String::as_str), Some("a2"));
}

/// A stand-in galata-markets listing a real account and two paper ones, one
/// of them an algo's.
async fn stand_in() -> String {
    let app = Router::new()
        .route(
            "/v1/accounts",
            get(|| async {
                axum::Json(json!({"accounts": [
                    {"venue": "hyperliquid", "alias": "main", "paper": false},
                    {"venue": "paper", "alias": "p1", "paper": true},
                    {"venue": "paper", "alias": "alpha", "paper": true},
                ]}))
            }),
        )
        .route(
            "/v1/algos",
            get(|| async {
                axum::Json(json!({"algos": [
                    {"name": "a1", "alias": "p1", "strategy": "s1", "enabled": true,
                     "changed_by": "operator", "changed_at": 1},
                ]}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn paper_accounts_are_followed_as_algos_alone() {
    let client = Client::new(&stand_in().await, "t");
    let (watched, _) = stream::watched_named(&cfg(), &client).await.unwrap();
    assert_eq!(watched, [AccountRef::new("hyperliquid", "main")], "no paper account as the owner's");
    let listed = stream::algos(&client).await.unwrap();
    let mut s = StreamState::default();
    s.take_algos(&listed, 0);
    assert_eq!(s.algos.keys().collect::<Vec<_>>(), ["paper/p1"], "the algo's account, not the hand-traded one");
}
