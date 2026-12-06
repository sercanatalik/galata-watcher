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
                    {"venue": "hyperliquid", "alias": "acct", "paper": false},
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
    assert_eq!(watched, [AccountRef::new("hyperliquid", "acct")], "no paper account as the owner's");
    let listed = stream::algos(&client).await.unwrap();
    let mut s = StreamState::default();
    s.take_algos(&listed, 0);
    assert_eq!(s.algos.keys().collect::<Vec<_>>(), ["paper/p1"], "the algo's account, not the hand-traded one");
}

/// An algo on a real account, shared with the owner and other algos: only the
/// orders whose client id carries its number are its trades.
#[test]
fn on_a_shared_real_account_an_algos_order_is_told_by_its_client_id() {
    let real = AccountRef::new("hyperliquid", "sub1");
    let listed: Vec<AlgoListed> = serde_json::from_value(json!([
        {"name": "a2", "alias": "sub1", "account": "hyperliquid/sub1", "number": 2, "enabled": false},
        {"name": "a3", "alias": "sub1", "account": "hyperliquid/sub1", "number": 3, "enabled": true},
    ]))
    .unwrap();
    assert_eq!(listed[1].account(), real);
    let mut s = StreamState::default();
    assert!(s.take_algos(&listed, 0).is_empty());
    assert!(s.algos.is_empty(), "a real account is not one algo's");
    let c = cfg();
    let mut a3 = update(&real, "9001", "Limit", "2", "0", "filled");
    a3.insert("client_id".into(), json!("0x6761000300000001000000000000002a"));
    // The fill comes first and waits for its order's update.
    let mut out = s.handle(&real, "fills", &[fill(&real, "9001", "t1", "bid", "2", "64", Some("1"))], &c, AT_MS);
    assert!(out.is_empty(), "{out:?}");
    out.extend(s.handle(&real, "order_updates", &[a3], &c, AT_MS));
    let [a] = &out[..] else { panic!("{out:?}") };
    assert_eq!(a.kind, Kind::AlgoTrade);
    assert_eq!(a.id, "algo-hyperliquid-sub1-9001");
    assert_eq!(a.text, "a3 bought 2 HYPE (hyperliquid) at 64\nposition 3 HYPE");
    assert_eq!(a.standing, None, "a real account's algo trade is a new message (`edit-algo-position-message`)");
    assert!(s.algo_books.is_empty(), "and keeps no standing book");
    // The owner's own order on that account, no algo's mark: nothing.
    let mut own = update(&real, "9002", "Limit", "1", "0", "filled");
    own.insert("client_id".into(), json!("0x00000000000000000000000000000001"));
    let mut out = s.handle(&real, "order_updates", &[own], &c, AT_MS);
    out.extend(s.handle(&real, "fills", &[fill(&real, "9002", "t2", "bid", "1", "64", None)], &c, AT_MS));
    out.extend(s.tick(&c, AT_MS + COMBINE_MS));
    assert!(out.is_empty(), "{out:?}");
}

#[test]
fn an_algo_client_id_names_its_number_and_nothing_else_does() {
    assert_eq!(client::algo_number("0x6761000300000001000000000000002a"), Some(3));
    assert_eq!(client::algo_number("0x676100006b12a4e5000000000000023a"), None, "0 is no algo's");
    assert_eq!(client::algo_number("0x00000000000000000000000000000001"), None);
    assert_eq!(client::algo_number("algo1-r-651"), None);
}

// ---- the standing message (`edit-algo-position-message`) ----

/// One whole order of `a1` on `paper/p1`, filled at once.
fn trade(s: &mut StreamState, order: &str, ticker: &str, side: &str, size: &str, price: &str, start: Option<&str>) -> Alert {
    let c = cfg();
    let mut u = update(&p1(), order, "market", size, "0", "filled");
    u.insert("ticker".into(), json!(ticker));
    let mut f = fill(&p1(), order, &format!("{order}-t"), side, size, price, start);
    f.insert("ticker".into(), json!(ticker));
    let mut out = s.handle(&p1(), "order_updates", &[u], &c, AT_MS);
    out.extend(s.handle(&p1(), "fills", &[f], &c, AT_MS));
    let [a] = &out[..] else { panic!("{out:?}") };
    a.clone()
}

fn standing_text(a: &Alert) -> String {
    let html = a.html.as_deref().unwrap();
    // As Telegram shows it: tags dropped, escapes undone.
    let mut out = String::new();
    let mut tag = false;
    for ch in html.chars() {
        match ch {
            '<' => tag = true,
            '>' if tag => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

#[test]
fn a_paper_algos_trades_edit_one_standing_message() {
    let mut s = with_a1();
    let first = trade(&mut s, "a1-r-10", "HYPE", "bid", "15.61", "64.04", Some("0"));
    let key = first.standing.clone().expect("a paper algo's trade stands");
    assert_eq!(key.key, "algo/a1");
    assert_eq!(first.text, "a1 bought 15.61 HYPE (hyperliquid) at 64.04\nposition 15.61 HYPE", "the history keeps the trade");
    assert_eq!(
        standing_text(&first),
        "🤖 a1\nHYPE (hyperliquid) 15.61\nlast: bought 15.61 HYPE at 64.04 · 1970-01-01 00:16 UTC"
    );
    // A second market, from flat.
    let second = trade(&mut s, "a1-r-11", "ETH", "ask", "0.5", "3400", Some("0"));
    let key2 = second.standing.clone().unwrap();
    assert_eq!(key2.key, "algo/a1");
    assert!(key2.seq > key.seq, "numbered in the order made");
    assert_eq!(
        standing_text(&second),
        "🤖 a1\nETH (hyperliquid) -0.5\nHYPE (hyperliquid) 15.61\nlast: sold 0.5 ETH at 3,400 · 1970-01-01 00:16 UTC"
    );
}

#[test]
fn a_paper_algo_that_closes_everything_is_flat() {
    let mut s = with_a1();
    trade(&mut s, "a1-r-20", "HYPE", "bid", "15.61", "64.04", Some("0"));
    let closed = trade(&mut s, "a1-r-21", "HYPE", "ask", "15.61", "65", Some("15.61"));
    assert_eq!(standing_text(&closed), "🤖 a1 flat\nlast: sold 15.61 HYPE at 65 · 1970-01-01 00:16 UTC");
    assert!(s.algo_books["a1"].positions.is_empty());
}

#[test]
fn a_fill_without_its_start_moves_the_known_position_or_states_it_unknown() {
    let mut s = with_a1();
    trade(&mut s, "a1-r-30", "HYPE", "bid", "2", "64", Some("1"));
    let moved = trade(&mut s, "a1-r-31", "HYPE", "bid", "1", "64", None);
    assert!(standing_text(&moved).contains("HYPE (hyperliquid) 4\n"), "{}", standing_text(&moved));
    let unknown = trade(&mut s, "a1-r-32", "SOL", "bid", "1", "140", None);
    assert!(standing_text(&unknown).contains("SOL (hyperliquid) ?\n"), "{}", standing_text(&unknown));
}

#[test]
fn a_restart_keeps_the_book_and_the_numbering() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream.json");
    let mut s = with_a1();
    let before = trade(&mut s, "a1-r-40", "HYPE", "bid", "15.61", "64.04", Some("0"));
    s.save(&path).unwrap();
    let mut s = StreamState::load(&path).unwrap();
    s.take_algos(&[algo("a1", "p1", true, "operator", 1)], 0);
    let after = trade(&mut s, "a1-r-41", "ETH", "bid", "1", "3400", Some("0"));
    assert!(after.standing.clone().unwrap().seq > before.standing.clone().unwrap().seq);
    let t = standing_text(&after);
    assert!(t.contains("HYPE (hyperliquid) 15.61") && t.contains("ETH (hyperliquid) 1"), "{t}");
}

#[test]
fn a_saved_state_from_before_loads_with_no_books() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream.json");
    std::fs::write(&path, json!({"last_id": 7, "last_event_ms": 1}).to_string()).unwrap();
    let s = StreamState::load(&path).unwrap();
    assert!(s.algo_books.is_empty());
    assert_eq!(s.standing_seq, 0);
}

#[test]
fn an_algo_the_registry_drops_is_forgotten() {
    let mut s = with_a1();
    trade(&mut s, "a1-r-50", "HYPE", "bid", "1", "64", Some("0"));
    assert!(s.algo_books.contains_key("a1"));
    s.take_algos(&[algo("a9", "p9", true, "operator", 1)], 0);
    assert!(!s.algo_books.contains_key("a1"));
}

#[test]
fn a_late_trade_says_so_in_the_standing_message() {
    let mut s = with_a1();
    let c = cfg();
    let now = AT_MS + LATE_MS + 1;
    let mut out = s.handle(&p1(), "order_updates", &[update(&p1(), "a1-r-60", "market", "1", "0", "filled")], &c, now);
    out.extend(s.handle(&p1(), "fills", &[fill(&p1(), "a1-r-60", "t", "bid", "1", "64", Some("0"))], &c, now));
    let [a] = &out[..] else { panic!("{out:?}") };
    assert!(standing_text(a).contains("[late: happened"), "{}", standing_text(a));
}

