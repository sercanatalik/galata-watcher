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
        // The recorded positions, as galata-markets' rows state them: with
        // no mark, which Hyperliquid's account answer does not carry. Each
        // market's mark is served with its prices instead, a second old.
        let state: Value = serde_json::from_str(&fixture("clearinghouseState.json")).unwrap();
        let mut rows = Vec::new();
        for p in state["assetPositions"].as_array().unwrap() {
            let p = &p["position"];
            let size: Decimal = p["szi"].as_str().unwrap().parse().unwrap();
            let value: Decimal = p["positionValue"].as_str().unwrap().parse().unwrap();
            let mark = (value / size.abs()).to_string();
            let coin = p["coin"].as_str().unwrap().to_string();
            h.prices.insert(coin.clone(), json!({"price": support::seen(&mark, NOW - 1_000), "mark": support::seen(&mark, NOW - 1_000)}));
            rows.push(support::row("hyperliquid", "main", NOW, json!({"ticker": coin, "size": p["szi"], "mark": null,
                "position_value": p["positionValue"], "liquidation_price": p["liquidationPx"]})));
        }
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

/// Tokyo, so the fixture's 05:00 UTC is 14:00 local.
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
        &lines[..6],
        ["PnL summary, 14:00", "24h 30D All", "main -$8,027 +$72.5k +$4.4M", "Open positions ($):", "Δ 24h", "main"],
        "the recorded windows, as the venue states them"
    );
    // Both are short: their Δ is negative. BTC has a price a day ago on the
    // tape; ETH does not.
    let btc: Vec<&str> = lines[6].split_whitespace().collect();
    assert!(btc[0] == "BTC" && btc[1].starts_with('-') && btc[2] != "n/a", "{}", a.text);
    let eth: Vec<&str> = lines[7].split_whitespace().collect();
    assert!(eth[0] == "ETH" && eth[1].starts_with('-') && eth[2] == "n/a", "{}", a.text);
    let price_asks = held.lock().unwrap().asked.iter().filter(|q| q.starts_with("/v1/prices")).count();
    assert_eq!(price_asks, 1, "no option held: the only price ask is the positions' marks");
    assert!(!a.text.contains("closed / other"), "a position without a price drops it");
    // Then the last three trades, one line each.
    let at = lines.iter().position(|l| *l == "Last trades ($):").expect("a trades section");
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
    assert_eq!(&lines[..6], ["PnL summary, 14:00", "24h 30D All", "main -$8,027 +$72.5k +$4.4M", "Open positions ($):", "Δ 24h", "main"], "{}", a.text);
    assert!(!a.text.contains("owner_s3") && !a.text.contains("Value change"), "{}", a.text);
    let btc: Vec<&str> = lines[6].split_whitespace().collect();
    assert!(btc[0] == "BTC" && btc[1].starts_with('-') && btc[2].starts_with('-'), "{}", a.text);
    assert_rows_fit(a.html.as_deref().expect("sent as HTML"));
}

#[tokio::test]
async fn a_hyperliquid_position_opened_today_is_valued_at_its_markets_mark_and_an_old_derive_one_reads_n_a() {
    let (held, _d, paths, m) = setup(json!({})).await;
    {
        let mut h = held.lock().unwrap();
        // Bought 120 CL at 83.05 four hours ago; its row has no mark, and CL's
        // mark is 82.92: 120 × (82.92 − 83.05) = −15.60.
        let four_hours_ago = NOW - 4 * 60 * 60 * 1000;
        h.add_history("hyperliquid", "main", "fills", vec![support::row("hyperliquid", "main", four_hours_ago, json!({
            "dex": "xyz", "ticker": "CL", "side": "bid", "size": "120", "price": "83.05", "fee": "0",
            "order_id": "cl-1", "trade_id": "cl-1-1"}))]);
        h.now.get_mut("hyperliquid/main").unwrap().get_mut("positions").unwrap().push(support::row("hyperliquid", "main", NOW, json!({
            "dex": "xyz", "ticker": "CL", "size": "120", "mark": null, "liquidation_price": null})));
        h.prices.insert("CL".into(), json!({"price": support::seen("82.9205", NOW - 1_000), "mark": support::seen("82.92", NOW - 1_000)}));
        // owner_s3 has held ETH since before the day; no Derive price a day ago.
        h.set_now("derive-xyz", "owner_s3", "position_state", vec![support::row("derive-xyz", "owner_s3", NOW, json!({
            "ticker": "ETH-PERP", "amount": "0.5", "mark_price": "3000"}))]);
    }
    let a = pnl::run(&m, &paths, NOW).await.unwrap().expect("due").alert;
    let cl = a.text.lines().find(|l| l.contains("CL ")).unwrap_or_else(|| panic!("{}", a.text));
    // Δ: 120 × 82.92 = 9,950.40; 24h: −15.60, in whole dollars.
    assert!(cl.ends_with(" +9,950 -16"), "{cl:?} in\n{}", a.text);
    let eth = a.text.lines().skip_while(|l| *l != "owner_s3").nth(1).unwrap_or_else(|| panic!("{}", a.text));
    assert!(eth.starts_with(" ETH") && eth.ends_with("n/a"), "{eth:?} in\n{}", a.text);
}

#[tokio::test]
async fn a_derive_positions_day_pnl_is_from_its_own_recorded_mark_a_day_ago() {
    let (held, _d, paths, m) = setup(json!({})).await;
    {
        let mut h = held.lock().unwrap();
        // 2 ETH-PERP held since yesterday: marked 3,000 a day ago (recorded
        // five minutes before the day began), 3,100 now: +200.
        let then = NOW - DAY - 5 * 60_000;
        let record = |ticker: &str, mark: &str| support::row("derive-xyz", "owner_s3", then, json!({"ticker": ticker, "amount": "2", "mark_price": mark}));
        // A later record than the day's start does not count.
        let late = support::row("derive-xyz", "owner_s3", NOW - DAY + 60_000, json!({"ticker": "ETH-PERP", "amount": "2", "mark_price": "9999"}));
        h.add_history("derive-xyz", "owner_s3", "position_state", vec![record("ETH-PERP", "3000"), late]);
        // A short put and a short call held then too, with no record from
        // then; ETH's Hyperliquid mark is 2,000.
        h.set_now("derive-xyz", "owner_s3", "position_state", vec![
            support::row("derive-xyz", "owner_s3", NOW, json!({"ticker": "ETH-PERP", "amount": "2", "mark_price": "3100", "delta": "1"})),
            support::row("derive-xyz", "owner_s3", NOW, json!({"ticker": "ETH-20270129-1600-P", "amount": "-15", "mark_price": "145", "delta": "-0.4"})),
            support::row("derive-xyz", "owner_s3", NOW, json!({"ticker": "ETH-20270129-1900-C", "amount": "-20", "mark_price": "70", "delta": "0.3"})),
        ]);
        h.prices.insert("ETH".into(), json!({"price": support::seen("2000.5", NOW - 1_000), "mark": support::seen("2000", NOW - 1_000)}));
    }
    let a = pnl::run(&m, &paths, NOW).await.unwrap().expect("due").alert;
    let group: Vec<&str> = a.text.lines().skip_while(|l| *l != "owner_s3").skip(1).take(3).collect();
    // The perpetual: Δ 2 × 3,100; 24h from its own mark a day ago.
    assert_eq!(group[0], " ETH +6,200 +200", "{group:?} in\n{}", a.text);
    // A short put is long delta, a short call short; no record a day ago.
    assert_eq!(group[1], " ETH 1600P +12.0k n/a", "{group:?} in\n{}", a.text);
    assert_eq!(group[2], " ETH 1900C -12.0k n/a", "{group:?} in\n{}", a.text);
    assert_rows_fit(a.html.as_deref().expect("sent as HTML"));
    // The options' underlying asked once, by itself.
    let asked = held.lock().unwrap().asked.clone();
    let tickers = |q: &String| q.strip_prefix("/v1/prices?")?.split('&').find_map(|kv| kv.strip_prefix("tickers=")).map(str::to_string);
    let underlying_asks = asked.iter().filter_map(tickers).filter(|t| t == "ETH").count();
    assert_eq!(underlying_asks, 1, "{asked:?}");
}

#[tokio::test]
async fn a_labelled_subaccount_heads_its_rows_by_its_label() {
    let (held, _d, paths, m) = setup(json!({})).await;
    {
        let mut h = held.lock().unwrap();
        h.names.insert("derive-xyz/owner_s3".into(), "hedge book".into());
        h.set_now("derive-xyz", "owner_s3", "position_state", vec![
            support::row("derive-xyz", "owner_s3", NOW, json!({"ticker": "ETH-PERP", "amount": "2", "mark_price": "3100", "delta": "1"})),
        ]);
    }
    let a = pnl::run(&m, &paths, NOW).await.unwrap().expect("due").alert;
    // The grid's wide figures leave the label shortened, as any name is.
    assert!(a.text.contains("\nhedge bo… "), "its grid row: {}", a.text);
    assert!(a.text.contains("Value change: hedge book"), "{}", a.text);
    assert!(a.text.contains("\nhedge book\n ETH "), "its positions group: {}", a.text);
    assert!(!a.text.contains("owner_s3"), "{}", a.text);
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
    let past_grace = NOW + 12 * 60_000; // 14:14 in Tokyo
    assert!(pnl::run(&m, &paths, past_grace).await.unwrap().is_none());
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

/// A made-up algo `a1`, reset ten hours before `NOW`: HYPE held, BTC traded
/// and closed out since the reset, and a fill before the reset that must not
/// count (`summary-algo-windows-usd-trades`).
fn with_algo(held: &Shared) -> i64 {
    let reset = ((NOW - 10 * 60 * 60_000) * 1_000) as i64;
    let mut h = held.lock().unwrap();
    h.algos = Some(vec![json!({"name": "a1", "alias": "a1", "enabled": true})]);
    h.reset.insert("paper/a1".into(), reset);
    let at = |ms: u64| support::row("paper", "a1", ms, json!({}));
    let point = |ms: u64, pnl: &str| {
        let mut r = at(ms);
        r["window"] = json!("paper");
        r["pnl"] = json!(pnl);
        r["account_value"] = json!((pnl.parse::<Decimal>().unwrap() + Decimal::from(100_000)).to_string());
        r
    };
    let reset_ms = reset as u64 / 1_000;
    h.add_history("paper", "a1", "pnl_history", vec![point(reset_ms, "0"), point(NOW - 60_000, "20.45")]);
    let fill = |ms: u64, ticker: &str, pnl: &str, fee: &str| {
        let mut r = at(ms);
        r["ticker"] = json!(ticker);
        r["closed_pnl"] = json!(pnl);
        r["fee"] = json!(fee);
        r
    };
    h.add_history(
        "paper",
        "a1",
        "fills",
        vec![
            fill(reset_ms - 3_600_000, "BTC", "1000", "0"),
            fill(reset_ms + 60_000, "HYPE", "0", "0.5"),
            fill(reset_ms + 120_000, "HYPE", "30", "0.5"),
            fill(reset_ms + 180_000, "BTC", "0", "0.4"),
            fill(NOW - DAY / 4, "BTC", "-12", "0.4"),
        ],
    );
    let mut hype = at(NOW);
    for (k, v) in [("ticker", "HYPE"), ("size", "10"), ("mark", "70"), ("unrealised_pnl", "4"), ("funding_all_time", "-0.25")] {
        hype[k] = json!(v);
    }
    h.set_now("paper", "a1", "positions", vec![hype]);
    // Marked now, the account is worth what its newest point says.
    let mut margin = at(NOW);
    margin["account_value"] = json!("100020.45");
    h.set_now("paper", "a1", "margin", vec![margin]);
    reset
}

#[tokio::test]
async fn an_algo_has_its_windows_in_the_grid_and_its_all_reconciled_in_its_table() {
    let (held, _d, paths, m) = setup(json!({"accounts": [{"venue": "hyperliquid", "alias": "main"}]})).await;
    let reset = with_algo(&held);

    let a = pnl::run(&m, &paths, NOW).await.unwrap().expect("due").alert;
    let lines: Vec<&str> = a.text.lines().collect();
    assert_eq!(&lines[..5], ["PnL summary, 14:00", "24h 30D All", "main -$8,027 +$72.5k +$4.4M", "a1 +$20 +$20 +$20", "Algos: since last reset."], "{}", a.text);
    let at = lines.iter().position(|l| *l == "Algos ($):").expect("an algos table");
    assert_eq!(&lines[at + 1..at + 6], ["Δ All", "a1", " HYPE +700 +33", " BTC -13", " total +700 +20"], "{}", a.text);
    assert!(!a.text.contains("closed / other"), "{}", a.text);
    assert_rows_fit(a.html.as_deref().unwrap());
    let asked = held.lock().unwrap().asked.clone();
    assert!(asked.iter().any(|q| q.starts_with(&format!("/v1/accounts/paper/a1/fills?from={reset}"))), "fills from the reset: {asked:?}");
}

#[tokio::test]
async fn an_algos_pnl_now_is_its_live_value_so_a_lagging_point_leaves_no_residual() {
    let (held, _d, paths, m) = setup(json!({"accounts": [{"venue": "hyperliquid", "alias": "main"}]})).await;
    with_algo(&held);
    // The newest point lags: it states 17.45 while the positions say 20.45.
    {
        let mut h = held.lock().unwrap();
        let points = h.history.get_mut("paper/a1/pnl_history").unwrap();
        let last = points.last_mut().unwrap();
        last["pnl"] = json!("17.45");
        last["account_value"] = json!("100017.45");
    }
    let a = pnl::run(&m, &paths, NOW).await.unwrap().expect("due").alert;
    assert!(a.text.contains("\na1 +$20 +$20 +$20\n"), "{}", a.text);
    assert!(a.text.contains(" total +700 +20") && !a.text.contains("closed / other"), "{}", a.text);
}

#[tokio::test]
async fn an_algo_whose_history_cannot_be_read_is_n_a_and_the_summary_is_sent() {
    let (held, _d, paths, m) = setup(json!({"accounts": [{"venue": "hyperliquid", "alias": "main"}]})).await;
    with_algo(&held);
    held.lock().unwrap().refused.push("/v1/accounts/paper/a1/pnl_history".into());

    let a = pnl::run(&m, &paths, NOW).await.unwrap().expect("due").alert;
    assert!(a.text.contains("\na1 n/a n/a n/a\n"), "{}", a.text);
    assert!(a.text.contains("Algos ($):"), "the rest is sent: {}", a.text);
    assert!(a.text.contains(" total +700 n/a"), "{}", a.text);
}

/// A spot sale on `main`, the newest trade: 200 of `@107` sold at 70.
fn with_spot_sale(held: &Shared) {
    let mut sale = support::row("hyperliquid", "main", NOW - 60_000, json!({}));
    for (k, v) in [("ticker", "@107"), ("side", "ask"), ("size", "200"), ("price", "70"), ("order_id", "9001"), ("trade_id", "9001")] {
        sale[k] = json!(v);
    }
    held.lock().unwrap().add_history("hyperliquid", "main", "fills", vec![sale]);
}

fn spot_listing(read_ms: u64) -> Value {
    json!({"venue": "hyperliquid", "read_at_micros": read_ms * 1_000, "refresh_secs": 300,
        "pairs": [{"name": "@107", "base": "HYPE", "quote": "USDC", "active": true, "mark": "69.5"}]})
}

/// The summary's first trade, as its words.
fn first_trade(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let at = lines.iter().position(|l| *l == "Last trades ($):").expect("a trades section");
    lines[at + 1].to_string()
}

#[tokio::test]
async fn a_spot_trade_is_named_by_its_pair_and_priced_from_a_fresh_spot_mark() {
    let (held, _d, paths, m) = setup(json!({"accounts": [{"venue": "hyperliquid", "alias": "main"}]})).await;
    with_spot_sale(&held);
    held.lock().unwrap().spot_pairs.insert("hyperliquid".into(), spot_listing(NOW - 4 * 60_000));
    let a = pnl::run(&m, &paths, NOW).await.unwrap().expect("due").alert;
    // Named by its pair: shortened to fit beside the recorded trades' wider
    // figures, as any name is.
    let trade = first_trade(&a.text);
    assert!(trade.starts_with("1m HYPE ") && trade.ends_with(" -14.0k @70 +100"), "{}", a.text);
    let asked = held.lock().unwrap().asked.clone();
    assert_eq!(asked.iter().filter(|q| q.starts_with("/v1/spot-pairs/hyperliquid")).count(), 1, "asked once: {asked:?}");
    assert!(asked.iter().filter(|q| q.starts_with("/v1/prices")).all(|q| !q.contains("%40107") && !q.contains("@107")), "{asked:?}");
}

#[tokio::test]
async fn a_stale_spot_mark_prices_nothing_and_no_spot_pairs_keep_the_venues_name() {
    let (held, _d, paths, m) = setup(json!({"accounts": [{"venue": "hyperliquid", "alias": "main"}]})).await;
    with_spot_sale(&held);
    held.lock().unwrap().spot_pairs.insert("hyperliquid".into(), spot_listing(NOW - 12 * 60_000));
    let a = pnl::run(&m, &paths, NOW).await.unwrap().expect("due").alert;
    let trade = first_trade(&a.text);
    assert!(trade.starts_with("1m HYPE ") && trade.ends_with(" -14.0k @70 n/a"), "{}", a.text);

    // A galata-markets with no spot pairs: the venue's name, and still sent.
    let (held, _d, paths, m) = setup(json!({"accounts": [{"venue": "hyperliquid", "alias": "main"}]})).await;
    with_spot_sale(&held);
    let a = pnl::run(&m, &paths, NOW).await.unwrap().expect("due").alert;
    assert_eq!(first_trade(&a.text), "1m @107 -14.0k @70 n/a", "{}", a.text);
}

#[tokio::test]
async fn no_spot_market_asks_for_no_spot_pairs() {
    let (held, _d, paths, m) = setup(json!({"accounts": [{"venue": "hyperliquid", "alias": "main"}]})).await;
    pnl::run(&m, &paths, NOW).await.unwrap().expect("due");
    assert_eq!(held.lock().unwrap().asked_of("/v1/spot-pairs"), 0);
}
