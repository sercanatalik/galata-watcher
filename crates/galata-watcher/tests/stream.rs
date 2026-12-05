//! Alerts from the account stream (`move-watcher-onto-markets`, tasks 4.2 to
//! 4.4), from recorded events: venue answers recorded from each venue, put
//! through galata-datawatch's own adapters into the envelopes galata-markets
//! streams (`tests/fixtures/README.md`).

use galata_watcher::alert::{Alert, Kind, LATE_MS};
use galata_watcher::client::{self, AccountRef, LiveEvent};
use galata_watcher::config::{self, Config};
use galata_watcher::stream::{COMBINE_MS, HOLD_MS, KINDS, StreamState};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn cfg(extra: Value) -> Config {
    let mut doc = json!({"telegram_chat": "1"});
    for (k, v) in extra.as_object().unwrap() {
        doc[k] = v.clone();
    }
    config::check(&doc).unwrap().config
}

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

/// A recorded file's envelopes as stream events, numbered from 1.
fn recorded(name: &str) -> Vec<LiveEvent> {
    let text = std::fs::read_to_string(format!("{}/tests/fixtures/stream/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    text.lines()
        .enumerate()
        .map(|(i, l)| client::envelope_rows(i as u64 + 1, &serde_json::from_str(l).unwrap()).unwrap())
        .collect()
}

fn acct() -> AccountRef {
    AccountRef::new("hyperliquid", "acct")
}

/// Every event in turn, then time enough for anything held.
fn run(events: &[LiveEvent], config: &Config, now: u64) -> (StreamState, Vec<Alert>, Vec<Alert>) {
    let mut s = StreamState::default();
    let mut at_once = Vec::new();
    for e in events {
        at_once.extend(s.handle_event(e, config, now));
    }
    let later = s.tick(config, now + COMBINE_MS);
    (s, at_once, later)
}

fn row(fields: Value) -> client::Row {
    let mut r = json!({"venue": "hyperliquid", "account": "acct", "dex": null, "ticker": "BTC", "at_micros": 1_000_000_000, "recv_micros": 1_000_000_000});
    for (k, v) in fields.as_object().unwrap() {
        r[k] = v.clone();
    }
    r.as_object().unwrap().clone()
}

fn fill(order: &str, trade: &str, size: &str, price: &str) -> client::Row {
    row(json!({"side": "ask", "size": size, "price": price, "order_id": order, "trade_id": trade, "direction": "Close Long"}))
}

fn update(order: &str, order_type: &str, size: &str, remaining: &str, status: &str) -> client::Row {
    row(json!({"side": "ask", "order_id": order, "order_type": order_type, "is_trigger": false, "size": size, "remaining": remaining, "status": status}))
}

// ---- 4.2 ----------------------------------------------------------------

#[test]
fn hyperliquids_recorded_triggers_are_one_alert_per_order_and_its_ordinary_fills_none() {
    let events = recorded("hyperliquid_triggers.jsonl");
    let fills: Vec<&LiveEvent> = events.iter().filter(|e| e.kind == "fills").collect();
    let now = fills.iter().map(|e| client::time_ms(&e.rows[0])).max().unwrap() + 1_000;
    let (state, at_once, later) = run(&events, &cfg(json!({})), now);

    let triggered: std::collections::BTreeMap<String, String> = events
        .iter()
        .filter(|e| e.kind == "order_updates" && client::text(&e.rows[0], "status") == Some("triggered"))
        .map(|e| (client::text(&e.rows[0], "order_id").unwrap().to_string(), client::text(&e.rows[0], "order_type").unwrap().to_string()))
        .collect();
    assert_eq!(triggered.len(), 6);
    let alerts: Vec<&Alert> = at_once.iter().chain(&later).collect();
    assert_eq!(alerts.len(), triggered.len(), "one per triggered order, none for the ordinary fills");
    for (oid, order_type) in &triggered {
        let a = alerts.iter().find(|a| a.id.ends_with(&format!("-{oid}"))).unwrap_or_else(|| panic!("{oid}"));
        let want = if order_type.starts_with("Take Profit") { Kind::TakeProfit } else { Kind::StopLoss };
        assert_eq!(a.kind, want, "{order_type}");
        assert_eq!(a.account.as_deref(), Some("hyperliquid/acct"));
        // Its size is all of its fills'.
        let sum: Decimal = fills
            .iter()
            .filter(|e| client::text(&e.rows[0], "order_id") == Some(oid))
            .map(|e| client::dec(&e.rows[0], "size").unwrap())
            .sum();
        assert_eq!(a.size, Some(sum.normalize()), "{oid}");
    }
    // An order stated filled whose fills account for all of it is alerted as
    // its last fill arrives. The recording holds only part of one order's
    // fills (598308351873: 0.0235 of 20.348): that one waits ten seconds.
    assert_eq!(at_once.len(), triggered.len() - 1, "{at_once:?}");
    assert_eq!(later.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["tp-hyperliquid-acct-598308351873"]);
    assert!(state.held.is_empty(), "nothing left held: {:?}", state.held.keys());
}

#[test]
fn a_derive_stop_loss_is_alerted_from_its_trigger_type_and_an_ordinary_fill_is_not() {
    let events = recorded("derive_stop.jsonl");
    let now = 1_790_370_585_567 + 2_000;
    let (state, at_once, later) = run(&events, &cfg(json!({})), now);
    let alerts: Vec<&Alert> = at_once.iter().chain(&later).collect();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    let a = alerts[0];
    assert_eq!((a.kind, a.market.as_str(), a.account.as_deref()), (Kind::StopLoss, "ETH-20261225-4000-C", Some("derive-xyz/purse_s3")));
    assert_eq!((a.size, a.price), (Some(d("457")), Some(d("451.1"))));
    assert_eq!(a.text, "ETH-20261225-4000-C stop-loss filled on purse_s3: sold 457 at 451.1");
    assert!(state.held.is_empty());
}

#[test]
fn the_overnight_stop_is_sent_as_its_fill_arrives() {
    let mut s = StreamState::default();
    let c = cfg(json!({}));
    let t = 1_000_000;
    assert!(s.handle(&acct(), "order_updates", &[update("7", "Stop Market", "0.5", "0", "filled")], &c, t).is_empty());
    let out = s.handle(&acct(), "fills", &[fill("7", "1", "0.5", "61240")], &c, t);
    assert_eq!(out.len(), 1, "within the second the fill arrived, not after a wait");
    assert_eq!(out[0].text, "BTC stop-loss filled on acct: sold 0.5 at 61,240");
    assert_eq!(out[0].id, "sl-hyperliquid-acct-7");
}

#[test]
fn three_partial_fills_within_ten_seconds_are_one_alert_at_the_average_price() {
    let c = cfg(json!({}));
    let t = 1_000_000;
    // The order still open after each: held until ten quiet seconds pass.
    let mut s = StreamState::default();
    s.handle(&acct(), "order_updates", &[update("9", "Take Profit Limit", "4", "4", "open")], &c, t);
    for (i, (size, price)) in [("1", "100"), ("1", "101"), ("2", "102")].iter().enumerate() {
        let at = t + i as u64 * 3_000;
        assert!(s.handle(&acct(), "fills", &[fill("9", &i.to_string(), size, price)], &c, at).is_empty());
        assert!(s.tick(&c, at + 2_000).is_empty());
    }
    assert!(s.tick(&c, t + 6_000 + COMBINE_MS - 1).is_empty(), "nine seconds after the last: still combining");
    let out = s.tick(&c, t + 6_000 + COMBINE_MS);
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].size, out[0].price), (Some(d("4")), Some(d("101.25"))));
    assert_eq!(out[0].text, "BTC take-profit filled on acct: sold 4 at 101.25");

    // The order stated filled after the third: alerted then, not ten seconds on.
    let mut s = StreamState::default();
    for (i, (size, price)) in [("1", "100"), ("1", "101"), ("2", "102")].iter().enumerate() {
        s.handle(&acct(), "fills", &[fill("9", &i.to_string(), size, price)], &c, t + i as u64 * 3_000);
    }
    let out = s.handle(&acct(), "order_updates", &[update("9", "Take Profit Limit", "4", "0", "filled")], &c, t + 6_500);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].size, Some(d("4")));
}

#[test]
fn an_ordinary_limit_fill_is_not_alerted() {
    let c = cfg(json!({}));
    let mut s = StreamState::default();
    s.handle(&acct(), "order_updates", &[update("5", "Limit", "1", "0", "filled")], &c, 0);
    assert!(s.handle(&acct(), "fills", &[fill("5", "1", "1", "1")], &c, 0).is_empty());
    assert!(s.tick(&c, HOLD_MS * 2).is_empty());
    assert!(s.held.is_empty());
}

#[test]
fn a_fill_before_its_orders_update_waits_for_it_and_one_never_named_is_unclassified() {
    let c = cfg(json!({}));
    let mut s = StreamState::default();
    assert!(s.handle(&acct(), "fills", &[fill("7", "1", "0.5", "61240")], &c, 0).is_empty());
    assert!(s.tick(&c, 5_000).is_empty());
    let out = s.handle(&acct(), "order_updates", &[update("7", "Stop Market", "0.5", "0", "filled")], &c, 6_000);
    assert_eq!(out[0].kind, Kind::StopLoss);

    let mut s = StreamState::default();
    s.handle(&acct(), "fills", &[fill("8", "1", "1", "2218")], &c, 0);
    assert!(s.tick(&c, HOLD_MS - 1).is_empty());
    let out = s.tick(&c, HOLD_MS);
    assert_eq!(out[0].kind, Kind::FillUnclassified);
    assert_eq!(out[0].text, "BTC fill (unclassified) on acct: sold 1 at 2,218");
}

#[test]
fn an_update_after_a_stop_triggers_does_not_make_it_ordinary() {
    let c = cfg(json!({}));
    let mut s = StreamState::default();
    let mut triggered = update("7", "Stop Market", "0.5", "0.5", "triggered");
    triggered.insert("is_trigger".into(), json!(true));
    s.handle(&acct(), "order_updates", &[triggered], &c, 0);
    // A later update in other words.
    s.handle(&acct(), "order_updates", &[update("7", "Market", "0.5", "0", "filled")], &c, 1);
    assert_eq!(s.handle(&acct(), "fills", &[fill("7", "1", "0.5", "1")], &c, 2)[0].kind, Kind::StopLoss);
}

#[test]
fn switched_off_no_take_profit_or_stop_is_alerted() {
    let c = cfg(json!({"stop_alerts": false}));
    let events = recorded("hyperliquid_triggers.jsonl");
    let (state, at_once, later) = run(&events, &c, u64::MAX / 4);
    assert!(at_once.is_empty() && later.is_empty());
    assert!(state.held.is_empty(), "handled, not held");
}

#[test]
fn a_fill_alerted_and_seen_again_is_not_alerted_twice() {
    let c = cfg(json!({}));
    let mut s = StreamState::default();
    s.handle(&acct(), "order_updates", &[update("7", "Stop Market", "0.5", "0", "filled")], &c, 0);
    assert_eq!(s.handle(&acct(), "fills", &[fill("7", "1", "0.5", "1")], &c, 0).len(), 1);
    // History read again after a restart holds it once more.
    assert!(s.handle(&acct(), "fills", &[fill("7", "1", "0.5", "1")], &c, 1).is_empty());
    assert!(s.tick(&c, HOLD_MS * 2).is_empty());
}

#[test]
fn an_event_found_more_than_three_minutes_late_says_so() {
    let c = cfg(json!({}));
    let mut s = StreamState::default();
    s.handle(&acct(), "order_updates", &[update("7", "Stop Market", "0.5", "0", "filled")], &c, 0);
    let out = s.handle(&acct(), "fills", &[fill("7", "1", "0.5", "61240")], &c, 1_000_000 + LATE_MS + 1);
    assert!(out[0].late);
    assert!(out[0].text.starts_with("[late: happened"), "{}", out[0].text);
}


// ---- 4.3 ----------------------------------------------------------------

fn derive() -> AccountRef {
    AccountRef::new("derive-xyz", "purse_s3")
}

fn margin(value: &str, maintenance: &str, under: bool) -> client::Row {
    let mut r = row(json!({"value": value, "maintenance_margin": maintenance, "under_liquidation": under, "ticker": null}));
    r.insert("venue".into(), json!("derive-xyz"));
    r.insert("account".into(), json!("purse_s3"));
    r
}

#[test]
fn hyperliquids_recorded_liquidation_is_alerted_with_stop_alerts_off_and_the_liquidators_fill_is_not() {
    let events = recorded("hyperliquid_liquidation.jsonl");
    let c = cfg(json!({"stop_alerts": false}));
    let now = events.iter().map(|e| client::time_ms(&e.rows[0])).max().unwrap() + 1_000;
    let mut s = StreamState::default();
    let mut alerts = Vec::new();
    for e in &events {
        alerts.extend(s.handle_event(e, &c, now));
    }
    assert!(alerts.is_empty(), "held for the rest of its fills");
    alerts.extend(s.tick(&c, now + 3_000));
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    let a = &alerts[0];
    assert_eq!((a.kind, a.market.as_str(), a.account.as_deref()), (Kind::Liquidation, "BTC", Some("hyperliquid/acct")));
    let mine: Decimal = events
        .iter()
        .filter(|e| client::flag(&e.rows[0], "liquidated") == Some(true))
        .map(|e| client::dec(&e.rows[0], "size").unwrap())
        .sum();
    assert_eq!(a.size, Some(mine.normalize()), "the six fills that liquidated acct, not the liquidator's");
    assert!(a.text.starts_with("BTC long LIQUIDATED on acct: "), "{}", a.text);
}

#[test]
fn a_liquidation_of_sol_is_alerted_with_stop_alerts_off() {
    let c = cfg(json!({"stop_alerts": false}));
    let mut s = StreamState::default();
    let mut f = fill("41", "1", "3", "140");
    f.insert("ticker".into(), json!("SOL"));
    f.insert("liquidated".into(), json!(true));
    s.handle(&acct(), "fills", &[f], &c, 1_000_000);
    let out = s.tick(&c, 1_003_000);
    assert_eq!(out[0].text, "SOL long LIQUIDATED on acct: 3 at 140");
}

#[test]
fn a_derive_subaccount_under_liquidation_is_alerted_once_until_it_is_not() {
    let c = cfg(json!({"stop_alerts": false, "near_liquidation_pct": "2"}));
    let mut s = StreamState::default();
    let out = s.handle(&derive(), "margin_state", &[margin("10000", "-50", true)], &c, 1_000_000);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!((out[0].kind, out[0].account.as_deref()), (Kind::Liquidation, Some("derive-xyz/purse_s3")));
    assert_eq!(out[0].text, "purse_s3 UNDER LIQUIDATION: the venue is liquidating the subaccount");
    assert!(s.handle(&derive(), "margin_state", &[margin("9000", "-60", true)], &c, 1_005_000).iter().all(|a| a.kind != Kind::Liquidation), "still under: not again");
    s.handle(&derive(), "margin_state", &[margin("9000", "3000", false)], &c, 1_010_000);
    let again = s.handle(&derive(), "margin_state", &[margin("8000", "-10", true)], &c, 1_020_000);
    assert_eq!(again.iter().filter(|a| a.kind == Kind::Liquidation).count(), 1, "a second liquidation, after it ended");
}

// ---- 4.4 ----------------------------------------------------------------

fn position(ticker: &str, size: &str, mark: &str, liquidation: Option<&str>) -> client::Row {
    row(json!({"ticker": ticker, "size": size, "mark": mark, "liquidation_price": liquidation}))
}

/// A Hyperliquid position's near liquidation is the minute check's
/// (`hyperliquid-marks-from-market-prices`): the stream raises none, even
/// from a row that is near and carries a mark.
#[test]
fn a_hyperliquid_position_event_raises_no_near_liquidation_alert() {
    let c = cfg(json!({}));
    let mut s = StreamState::default();
    let out = s.handle(&acct(), "positions", &[position("ETH", "2", "3000", Some("2600")), position("ETH", "1", "3000", Some("2990"))], &c, 0);
    assert!(out.is_empty(), "{out:?}");
    assert!(s.near.is_empty());
    assert!(!KINDS.contains(&"positions"), "not followed");
}

#[test]
fn a_derive_subaccount_near_liquidation_names_its_value_and_margin_on_one_side_of_the_distance_only() {
    let c = cfg(json!({}));
    let mut s = StreamState::default();
    let out = s.handle(&derive(), "margin_state", &[margin("10000", "1200", false)], &c, 0);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].kind, Kind::NearLiquidation);
    assert_eq!(out[0].text, "purse_s3 near liquidation: value 10,000, net maintenance margin 1,200, 12% of value");
    assert!(s.handle(&derive(), "margin_state", &[margin("10000", "1100", false)], &c, 60_000).is_empty(), "rate-limited");
    assert_eq!(s.handle(&derive(), "margin_state", &[margin("10000", "600", false)], &c, 120_000).len(), 1, "under half the distance: at once");

    let mut s = StreamState::default();
    assert!(s.handle(&derive(), "margin_state", &[margin("10000", "1600", false)], &c, 0).is_empty(), "16%: outside");
    assert!(s.handle(&derive(), "margin_state", &[margin("0", "0", false)], &c, 0).is_empty(), "no value: nothing to measure");
}

// ---- show-venue-account-labels ------------------------------------------

fn named(pairs: &[(&AccountRef, &str)]) -> galata_watcher::names::Display {
    let listed: Vec<client::Listed> = pairs
        .iter()
        .map(|(a, name)| client::Listed { venue: a.venue.clone(), alias: a.alias.clone(), name: Some(name.to_string()), kinds: Default::default() })
        .collect();
    galata_watcher::names::Display::from_listing(&listed)
}

#[test]
fn alerts_name_an_account_by_its_label_and_keep_its_alias_in_their_ids() {
    let c = cfg(json!({}));
    let mut s = StreamState { display: named(&[(&acct(), "hedge book"), (&derive(), "vol book")]), ..Default::default() };
    let t = 1_000_000;
    s.handle(&acct(), "order_updates", &[update("7", "Stop Market", "0.5", "0", "filled")], &c, t);
    let out = s.handle(&acct(), "fills", &[fill("7", "1", "0.5", "61240")], &c, t);
    assert_eq!(out[0].text, "BTC stop-loss filled on hedge book: sold 0.5 at 61,240");
    assert_eq!((out[0].id.as_str(), out[0].account.as_deref()), ("sl-hyperliquid-acct-7", Some("hyperliquid/acct")));

    let mut f = fill("41", "1", "3", "140");
    f.insert("ticker".into(), json!("SOL"));
    f.insert("liquidated".into(), json!(true));
    s.handle(&acct(), "fills", &[f], &c, t);
    assert_eq!(s.tick(&c, t + 3_000)[0].text, "SOL long LIQUIDATED on hedge book: 3 at 140");

    let out = s.handle(&derive(), "margin_state", &[margin("10000", "-50", true)], &c, t);
    assert!(out[0].text.starts_with("vol book "), "{}", out[0].text);
    assert_eq!(out[0].account.as_deref(), Some("derive-xyz/purse_s3"));
}

// ---- recorded liquidations (`capture-liquidations-and-transfers`) ----------

/// A state that has followed recorded liquidations since `from`.
fn following(from: u64) -> StreamState {
    StreamState { liquidations_from_ms: Some(from), ..StreamState::default() }
}

/// A Derive liquidation as the stream sends it: one row, its balances listed.
fn derive_liquidation(phase: &str, id: &str, at_ms: u64, share: Option<&str>, instruments: &[&str]) -> client::Row {
    let positions: Vec<Value> = instruments.iter().map(|m| json!({"dex": null, "market": m, "amount": "-1", "price": null, "realised_pnl": null})).collect();
    let mut r = row(json!({"phase": phase, "id": id, "auction": "a1", "method": "solvent", "share": share, "cash": "1", "fee": null,
        "positions": positions, "collateral": [], "trade_ids": [], "ticker": null, "at_micros": at_ms * 1_000}));
    r.insert("venue".into(), json!("derive-xyz"));
    r.insert("account".into(), json!("purse_s3"));
    r
}

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

#[test]
fn a_derive_liquidation_no_flag_stated_is_alerted_and_three_in_a_day_are_three() {
    let c = cfg(json!({"stop_alerts": false}));
    let mut s = following(1_000);
    let t = 10 * DAY_MS;
    let out = s.handle(&derive(), "liquidations", &[derive_liquidation("taken", "op-1", t, Some("0.1"), &["ETH-PERP", "ETH-20261225-4000-C"])], &c, t + 60_000);
    assert_eq!(out.len(), 1, "{out:?}");
    let a = &out[0];
    assert_eq!((a.kind, a.account.as_deref(), a.late), (Kind::Liquidation, Some("derive-xyz/purse_s3"), false));
    assert_eq!(a.text, "purse_s3 LIQUIDATED: 10% taken: ETH-PERP, ETH-20261225-4000-C");
    assert_eq!((a.size, a.price), (None, None), "no size, cash or value");
    assert!(!a.text.contains("cash") && !a.text.contains("value"), "{}", a.text);
    // The HTML says the same words.
    let html = a.html.as_deref().unwrap();
    let mut said = String::new();
    let mut tag = false;
    for ch in html.chars() {
        match ch {
            '<' => tag = true,
            '>' => tag = false,
            _ if !tag => said.push(ch),
            _ => {}
        }
    }
    assert!(said.ends_with(&a.text), "{said}");
    for (i, id) in ["op-2", "op-3"].iter().enumerate() {
        let at = t + (i as u64 + 1) * 3_600_000;
        let again = s.handle(&derive(), "liquidations", &[derive_liquidation("taken", id, at, Some("0.25"), &["ETH-PERP"])], &c, at + 1_000);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].text, "purse_s3 LIQUIDATED: 25% taken: ETH-PERP");
    }
    assert_eq!(s.liquidations.len(), 3);
}

#[test]
fn a_liquidation_delivered_again_after_a_restart_is_not_alerted_again() {
    let c = cfg(json!({}));
    let mut s = following(1_000);
    let t = 10 * DAY_MS;
    let taking = derive_liquidation("taken", "op-1", t, Some("0.1"), &["ETH-PERP"]);
    assert_eq!(s.handle(&derive(), "liquidations", std::slice::from_ref(&taking), &c, t + 1_000).len(), 1);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream.json");
    s.save(&path).unwrap();
    let mut restarted = StreamState::load(&path).unwrap();
    assert!(restarted.handle(&derive(), "liquidations", &[taking], &c, t + 90_000).is_empty());
    // History's rows of it, one a balance, are the same liquidation.
    let mut by_balance = derive_liquidation("taken", "op-1", t, Some("0.1"), &[]);
    by_balance.insert("entry".into(), json!("position"));
    by_balance.insert("ticker".into(), json!("ETH-PERP"));
    by_balance.insert("amount".into(), json!("-1"));
    assert!(restarted.handle(&derive(), "liquidations", &[by_balance], &c, t + 95_000).is_empty());
    assert_eq!(restarted.tick(&c, t + 20 * DAY_MS).len(), 0);
    assert_eq!(restarted.liquidations.len(), 1, "remembered past the longest history read");
}

#[test]
fn historys_rows_of_one_liquidation_are_one_alert_naming_each_instrument() {
    let c = cfg(json!({}));
    let mut s = following(1_000);
    let t = 10 * DAY_MS;
    let rows: Vec<client::Row> = ["ETH-PERP", "ETH-20261225-4000-C", "BTC-PERP", "SOL-PERP", "ETH-20261225-3000-P", "USDC"]
        .iter()
        .map(|name| {
            let mut r = derive_liquidation("taken", "op-9", t, Some("0.5"), &[]);
            r.remove("positions");
            r.insert("entry".into(), json!(if *name == "USDC" { "collateral" } else { "position" }));
            r.insert("ticker".into(), json!(name));
            r.insert("amount".into(), json!("-2"));
            r
        })
        .collect();
    let out = s.handle(&derive(), "liquidations", &rows, &c, t + 1_000);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].text, "purse_s3 LIQUIDATED: 50% taken: ETH-PERP, ETH-20261225-4000-C, BTC-PERP, SOL-PERP and 1 more");
}

#[test]
fn an_auctions_opening_is_alerted_unless_the_subaccount_is_already_said_under_liquidation() {
    let c = cfg(json!({"near_liquidation_pct": "2"}));
    let t = 10 * DAY_MS;
    let mut s = following(1_000);
    let out = s.handle(&derive(), "liquidations", &[derive_liquidation("opened", "1790000000", t, None, &[])], &c, t + 1_000);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].text, "purse_s3 LIQUIDATION OPENED: the venue opened an auction on the subaccount");
    assert!(s.handle(&derive(), "margin_state", &[margin("9000", "-50", true)], &c, t + 2_000).is_empty(), "the opening said it");

    let mut s = following(1_000);
    assert_eq!(s.handle(&derive(), "margin_state", &[margin("9000", "-50", true)], &c, t).len(), 1);
    assert!(s.handle(&derive(), "liquidations", &[derive_liquidation("opened", "1790000000", t, None, &[])], &c, t + 1_000).is_empty());
    // What was taken in it is still said.
    assert_eq!(s.handle(&derive(), "liquidations", &[derive_liquidation("taken", "op-1", t + 60_000, Some("0.1"), &["ETH-PERP"])], &c, t + 61_000).len(), 1);
}

/// Hyperliquid's recorded liquidation of the fixture's fills.
fn hyperliquid_recorded(events: &[LiveEvent]) -> client::Row {
    let mine: Vec<&client::Row> = events.iter().map(|e| &e.rows[0]).filter(|r| client::flag(r, "liquidated") == Some(true)).collect();
    let ids: Vec<&str> = mine.iter().map(|r| client::text(r, "trade_id").unwrap()).collect();
    let size: Decimal = mine.iter().map(|r| client::dec(r, "size").unwrap()).sum();
    let at = mine[0]["at_micros"].clone();
    row(json!({"phase": "taken", "id": "BTC:1", "method": "market", "share": null, "trade_ids": ids, "collateral": [], "ticker": null, "at_micros": at,
        "positions": [{"dex": null, "market": "BTC", "amount": (-size).to_string(), "price": "1", "realised_pnl": null}]}))
}

#[test]
fn a_recorded_hyperliquid_liquidation_its_fills_alerted_is_dropped() {
    let events = recorded("hyperliquid_liquidation.jsonl");
    let c = cfg(json!({"stop_alerts": false}));
    let now = events.iter().map(|e| client::time_ms(&e.rows[0])).max().unwrap() + 1_000;
    let record = hyperliquid_recorded(&events);
    // The fills alerted, then the record a minute later.
    let mut s = following(1);
    let mut alerts = Vec::new();
    for e in &events {
        alerts.extend(s.handle_event(e, &c, now));
    }
    alerts.extend(s.tick(&c, now + 3_000));
    alerts.extend(s.handle(&acct(), "liquidations", std::slice::from_ref(&record), &c, now + 60_000));
    assert_eq!(alerts.iter().filter(|a| a.kind == Kind::Liquidation).count(), 1, "{alerts:?}");
    // The record while its fills are still held.
    let mut s = following(1);
    let mut alerts = Vec::new();
    for e in &events {
        alerts.extend(s.handle_event(e, &c, now));
    }
    alerts.extend(s.handle(&acct(), "liquidations", std::slice::from_ref(&record), &c, now + 100));
    alerts.extend(s.tick(&c, now + 3_000));
    assert_eq!(alerts.iter().filter(|a| a.kind == Kind::Liquidation).count(), 1, "{alerts:?}");
    assert!(alerts[0].text.starts_with("BTC long LIQUIDATED on acct: "), "the fills' own: {}", alerts[0].text);
    // The record before its fills: it is said, and the fills are not.
    let mut s = following(1);
    let mut alerts = s.handle(&acct(), "liquidations", std::slice::from_ref(&record), &c, now);
    assert_eq!(alerts.len(), 1);
    assert_eq!((alerts[0].market.as_str(), alerts[0].price), ("BTC", None));
    for e in &events {
        alerts.extend(s.handle_event(e, &c, now + 100));
    }
    alerts.extend(s.tick(&c, now + COMBINE_MS));
    assert_eq!(alerts.iter().filter(|a| a.kind == Kind::Liquidation).count(), 1, "{alerts:?}");
}

#[test]
fn a_liquidation_delivered_forty_minutes_on_is_late_with_the_venues_time() {
    let c = cfg(json!({}));
    let mut s = following(1_000);
    let t = 1_790_000_000_000;
    let out = s.handle(&derive(), "liquidations", &[derive_liquidation("taken", "op-1", t, Some("0.1"), &["ETH-PERP"])], &c, t + 40 * 60_000);
    assert_eq!(out.len(), 1);
    assert!(out[0].late);
    assert_eq!(out[0].event_ms, t);
    assert!(out[0].text.starts_with("[late: happened ") && out[0].text.ends_with("purse_s3 LIQUIDATED: 10% taken: ETH-PERP"), "{}", out[0].text);
    const { assert!(LATE_MS < 40 * 60_000) };
}

#[test]
fn a_first_start_over_a_record_of_past_liquidations_alerts_none() {
    let c = cfg(json!({}));
    let t = 1_790_000_000_000;
    // A state from before recorded liquidations were followed.
    let mut s = StreamState::default();
    let past: Vec<client::Row> = (0..3).map(|i| derive_liquidation("taken", &format!("op-{i}"), t - (i + 1) * 3_600_000, Some("0.1"), &["ETH-PERP"])).collect();
    assert!(s.handle(&derive(), "liquidations", &past, &c, t).is_empty());
    assert_eq!(s.liquidations_from_ms, Some(t));
    assert!(s.handle(&derive(), "liquidations", &past, &c, t + 60_000).is_empty(), "nor when read again");
    // One after the start is alerted.
    assert_eq!(s.handle(&derive(), "liquidations", &[derive_liquidation("taken", "op-new", t + 120_000, Some("0.1"), &["ETH-PERP"])], &c, t + 130_000).len(), 1);
}

#[test]
fn the_liquidation_messages_fit_the_table_width_a_line_wraps_at() {
    use galata_watcher::alert;
    // The longest instrument name the venue gives is an option's.
    let instruments: Vec<String> = (0..9).map(|i| format!("ETH-20261225-{}-C", 4000 + i)).collect();
    let m = alert::liquidation_taken_message("purse_s3", "0.125".parse().ok(), &instruments, false, 0);
    let text = m.plain();
    assert_eq!(text.lines().count(), 1);
    assert_eq!(text.matches("ETH-").count(), alert::LIQUIDATION_NAMED, "{text}");
    assert!(text.ends_with(" and 5 more"), "{text}");
    assert!(text.starts_with("purse_s3 LIQUIDATED: 12.5% taken: "), "{text}");
    for word in text.split(' ') {
        assert!(word.chars().count() <= galata_watcher::host::TABLE_WIDTH, "{word} cannot wrap");
    }
    assert_eq!(Kind::Liquidation.topic(), alert::Topic::Risk);
}

#[test]
fn an_event_of_a_kind_this_build_does_not_read_changes_nothing() {
    let c = cfg(json!({}));
    let mut s = following(1);
    let before = s.clone();
    assert!(s.handle(&derive(), "settlements", &[row(json!({"phase": "taken", "id": "x"}))], &c, 5).is_empty());
    assert_eq!(s, before);
    assert!(KINDS.contains(&"liquidations"));
}
