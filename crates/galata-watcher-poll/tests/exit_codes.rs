//! The binary's exit codes and output, against a local stand-in for
//! galata-markets (galata-watcher's `tests/support`, shared by path).

#[path = "../../galata-watcher/tests/support/mod.rs"]
mod support;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use support::{Held, Shared, seen};

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

async fn markets() -> (Shared, String) {
    let held: Shared = Arc::new(Mutex::new(Held::default()));
    let url = support::serve(held.clone()).await;
    (held, url)
}

/// A data folder for `url` with `extra` in its configuration, last checked a
/// minute ago.
fn data(url: &str, extra: Value) -> tempfile::TempDir {
    let (dir, _token) = support::data(url, extra);
    let last = now_ms() - 60_000;
    std::fs::write(dir.path().join("state.json"), json!({"last_ok_ms": last}).to_string()).unwrap();
    dir
}

/// One run of the poll in `mode`, with the folder's galata-markets token.
fn poll(dir: &tempfile::TempDir, mode: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_galata-watcher-poll"))
        .args(["--data", dir.path().to_str().unwrap()])
        .args(["--markets-token-file", dir.path().join("markets_token").to_str().unwrap()])
        .args(mode)
        .env_clear()
        .output()
        .unwrap();
    (out.status.code().unwrap(), String::from_utf8(out.stdout).unwrap())
}

fn level() -> Value {
    json!({"levels": [{"id": "btc-58k", "market": "BTC", "price": "58000", "direction": "below", "note": "support"}]})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crossed_level_prints_one_alert_and_exits_0_then_3() {
    let (held, url) = markets().await;
    held.lock().unwrap().prices.insert("BTC".into(), json!({"price": seen("58100", now_ms()), "high": seen("58300", now_ms()), "low": seen("57990", now_ms())}));
    let dir = data(&url, level());
    let (code, out) = poll(&dir, &[]);
    assert_eq!(code, 0, "{out}");
    let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["kind"], "level");
    assert_eq!(lines[0]["topic"], "risk");
    assert_eq!(lines[0]["text"], "BTC crossed below 58,000: support");

    let (code, out) = poll(&dir, &[]);
    assert_eq!((code, out.as_str()), (3, ""), "fired: nothing new the second time");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_galata_markets_failure_exits_1_and_leaves_state_alone() {
    let (held, url) = markets().await;
    held.lock().unwrap().down = true;
    let dir = data(&url, level());
    let before = std::fs::read(dir.path().join("state.json")).unwrap();
    let (code, out) = poll(&dir, &[]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert_eq!(std::fs::read(dir.path().join("state.json")).unwrap(), before);
    let health: Value = serde_json::from_slice(&std::fs::read(dir.path().join("health.json")).unwrap()).unwrap();
    assert!(health["last_error"].as_str().unwrap().contains("503"), "{health}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalid_configuration_or_no_galata_markets_exits_2() {
    let (_held, url) = markets().await;
    let dir = data(&url, json!({"address": "0x1"}));
    assert_eq!(poll(&dir, &[]).0, 2, "an address");

    let dir = data(&url, level());
    std::fs::write(dir.path().join("config.json"), json!({"telegram_chat": "1", "levels": level()["levels"]}).to_string()).unwrap();
    assert_eq!(poll(&dir, &[]).0, 2, "an armed level, and no markets_url");

    let dir = data(&url, level());
    std::fs::remove_file(dir.path().join("markets_token")).unwrap();
    assert_eq!(poll(&dir, &[]).0, 2, "no token");
}

#[test]
fn an_unknown_argument_exits_2() {
    let out = Command::new(env!("CARGO_BIN_EXE_galata-watcher-poll")).arg("--bogus").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = Command::new(env!("CARGO_BIN_EXE_galata-watcher-poll")).args(["--data", "/x", "--info-url", "http://x"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "the venue's address is no longer an argument");
}

/// galata-markets holding one account, `acct`, with no positions and the
/// windows its PnL history states.
async fn markets_for_a_summary() -> (Shared, String) {
    let (held, url) = markets().await;
    {
        let mut h = held.lock().unwrap();
        h.account("hyperliquid", "acct");
        h.set_now("hyperliquid", "acct", "positions", vec![]);
        let at = now_ms() - 60_000;
        let point = |w: &str, pnl: &str| support::row("hyperliquid", "acct", at, json!({"window": w, "pnl": pnl, "account_value": "1"}));
        h.add_history("hyperliquid", "acct", "pnl_history", vec![point("day", "1234.6"), point("month", "-4102.2"), point("allTime", "18870")]);
    }
    (held, url)
}

/// A fixed-offset zone whose local hour is `hour` now.
fn zone_at(hour: i64) -> String {
    let utc_hour = (now_ms() / 3_600_000 % 24) as i64;
    let offset = (hour - utc_hour + 36) % 24 - 12; // -12..=11
    // Etc/GMT names are sign-inverted: Etc/GMT-3 is UTC+3.
    match offset {
        0 => "Etc/GMT".into(),
        o if o > 0 => format!("Etc/GMT-{o}"),
        o => format!("Etc/GMT+{}", -o),
    }
}

fn zoned(zone: &str) -> Value {
    json!({"digest": {"time": "07:00", "zone": zone}})
}

/// Exit 0 needs the wall clock inside a slot's first ten minutes, which no
/// zone can arrange; outside them the run must exit 3. The 0 path itself is
/// covered without a clock by galata-watcher's `tests/pnl.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_due_summary_prints_one_alert_and_exits_0_then_3() {
    let (_held, url) = markets_for_a_summary().await;
    let dir = data(&url, zoned(&zone_at(12)));
    let minute = now_ms() / 60_000 % 15;
    if minute == 9 {
        return; // the grace ends within this minute: either outcome is right
    }
    let in_grace = minute < 9;
    let (code, out) = poll(&dir, &["--pnl"]);
    if !in_grace {
        assert_eq!((code, out.as_str()), (3, ""), "past the slot's grace");
        return;
    }
    assert_eq!(code, 0);
    let line: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(line["kind"], "pnl_summary");
    assert_eq!(line["topic"], "book");
    assert!(line["id"].as_str().unwrap().starts_with("pnl-"));
    // One grid, a row per account (`redesign-pnl-summary-message`).
    let text = line["text"].as_str().unwrap();
    assert!(text.contains("24h 30D All\nacct +$1,235 -$4,102 +$18.9k\n"), "{text}");
    assert_eq!(poll(&dir, &["--pnl"]), (3, String::new()), "once per slot");
}

#[test]
fn two_modes_together_exit_2() {
    for modes in [["--digest", "--pnl"], ["--pnl", "--markets"], ["--digest", "--markets"], ["--markets", "--moves"], ["--moves", "--services"], ["--services", "--host"], ["--pnl", "--options"], ["--options", "--host"], ["--pnl", "--algos"], ["--algos", "--host"], ["--host", "--limits"], ["--pnl", "--limits"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_galata-watcher-poll"))
            .args(["--data", "/nonexistent"])
            .args(modes)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{modes:?}");
    }
}

/// galata-markets serving BTC now, and a day ago on the tape.
/// The options digest switched off is quiet whatever the hour: exit 3,
/// nothing printed, nothing kept. The exit-0 path needs the wall clock in a
/// UTC slot's first fifteen minutes, and is covered with a clock by
/// galata-watcher's `tests/options.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_options_digest_switched_off_exits_3() {
    let (_held, url) = markets().await;
    let dir = data(&url, json!({"options_digest": false}));
    assert_eq!(poll(&dir, &["--options"]), (3, String::new()));
    assert!(!dir.path().join("options.json").exists());
}

/// galata-markets holding one algo, `a1`, on its paper account, having made
/// 12 today (`add-algo-book-update`). Every name and figure is invented.
async fn markets_for_an_algo_book() -> (Shared, String) {
    let (held, url) = markets().await;
    {
        let mut h = held.lock().unwrap();
        h.algos = Some(vec![json!({"name": "a1", "alias": "p1", "enabled": true})]);
        let row = |total: &str| vec![json!({"strategy": "a1", "total": total, "exposure": {}, "unvalued": []})];
        h.strategies.insert("paper/p1".into(), [("24h", "12"), ("30d", "40"), ("all", "55")].into_iter().map(|(p, t)| (p.to_string(), row(t))).collect());
    }
    (held, url)
}

fn algos_topic(zone: &str) -> Value {
    json!({"digest": {"time": "07:00", "zone": zone}, "telegram_topics": {"algos": 77}})
}

/// As for the summary, exit 0 needs the wall clock inside an hour's first
/// ten minutes; outside them the run must exit 3. The 0 path is covered
/// with a clock by galata-watcher's `tests/algo_book.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_due_algo_book_update_prints_one_alert_and_exits_0_then_3() {
    let (_held, url) = markets_for_an_algo_book().await;
    let dir = data(&url, algos_topic("Etc/GMT"));
    let minute = now_ms() / 60_000 % 60;
    if minute == 9 {
        return; // the grace ends within this minute: either outcome is right
    }
    let (code, out) = poll(&dir, &["--algos"]);
    if minute > 9 {
        assert_eq!((code, out.as_str()), (3, ""), "past the hour's grace");
        assert!(!dir.path().join("algo-book.json").exists());
        return;
    }
    assert_eq!(code, 0);
    let line: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!((line["kind"].as_str(), line["topic"].as_str()), (Some("algo_book"), Some("algos")));
    assert!(line["id"].as_str().unwrap().starts_with("algo-book-"));
    let text = line["text"].as_str().unwrap();
    assert!(text.contains("24h 30D All\nPaper +12 +40 +55\n a1 +12 +40 +55\n"), "{text}");
    assert_eq!(poll(&dir, &["--algos"]), (3, String::new()), "once per hour");
}

/// Switched off, or with no algos topic, the update is quiet whatever the
/// hour: exit 3, nothing printed, nothing kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_algo_book_update_switched_off_or_without_its_topic_exits_3() {
    let (_held, url) = markets_for_an_algo_book().await;
    let mut off = algos_topic("Etc/GMT");
    off["algo_book"] = json!(false);
    for config in [off, json!({"digest": {"time": "07:00", "zone": "Etc/GMT"}})] {
        let dir = data(&url, config);
        assert_eq!(poll(&dir, &["--algos"]), (3, String::new()));
        assert!(!dir.path().join("algo-book.json").exists());
    }
}

async fn markets_for_an_update() -> (Shared, String) {
    let (held, url) = markets().await;
    {
        let mut h = held.lock().unwrap();
        h.prices.insert("BTC".into(), json!({"price": seen("64798.5", now_ms())}));
        let day_ago = now_ms() - 24 * 60 * 60 * 1000;
        h.candles.insert("BTC".into(), vec![json!({"start_micros": (day_ago - 30_000) * 1_000, "close": "64609.0"})]);
        h.watch(&["BTC"]);
    }
    (held, url)
}

fn update(zone: &str) -> Value {
    json!({"digest": {"time": "07:00", "zone": zone}})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_market_update_with_nothing_watched_exits_3() {
    let (held, url) = markets_for_an_update().await;
    held.lock().unwrap().watch(&[]);
    let unwatched = data(&url, update(&zone_at(12)));
    assert_eq!(poll(&unwatched, &["--markets"]), (3, String::new()));
}

/// As for the summary: exit 0 needs the wall clock inside a slot's first
/// ten minutes. The 0 path itself is covered without a clock by
/// galata-watcher's `tests/markets.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_due_market_update_prints_one_alert_and_exits_0_then_3() {
    let (_held, url) = markets_for_an_update().await;
    let dir = data(&url, update(&zone_at(12)));
    let minute = now_ms() / 60_000 % 10;
    if minute == 9 {
        return; // the grace ends within this minute: either outcome is right
    }
    let in_grace = minute < 9;
    let (code, out) = poll(&dir, &["--markets"]);
    if !in_grace {
        assert_eq!((code, out.as_str()), (3, ""), "past the slot's grace");
        return;
    }
    assert_eq!(code, 0);
    let line: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(line["kind"], "market_update");
    assert_eq!(line["topic"], "markets");
    assert!(line["id"].as_str().unwrap().starts_with("markets-"));
    // The stand-in serves no hour bars, so the 24-hour high and low
    // distances read n/a; the header row carries the %.
    assert!(line["text"].as_str().unwrap().ends_with("\nBTC 64,799 +0.29 n/a n/a"), "{line}");
    assert_eq!(poll(&dir, &["--markets"]), (3, String::new()), "once per slot");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moves_pin_first_then_a_move_prints_one_alert_and_exits_0_then_3() {
    let (held, url) = markets().await;
    held.lock().unwrap().prices.insert("BTC".into(), json!({"price": seen("60000", now_ms())}));
    held.lock().unwrap().watch(&["BTC"]);
    let dir = data(&url, json!({}));

    assert_eq!(poll(&dir, &["--moves"]), (3, String::new()), "pinned silently");
    assert!(dir.path().join("moves.json").exists());

    held.lock().unwrap().prices.insert("BTC".into(), json!({"price": seen("61800", now_ms())}));
    let (code, out) = poll(&dir, &["--moves"]);
    assert_eq!(code, 0);
    let line: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(line["kind"], "price_move");
    assert_eq!(line["topic"], "markets");
    assert_eq!(line["text"], "BTC up 3.0% to 61,800 (pinned 60,000)");
    assert_eq!(poll(&dir, &["--moves"]), (3, String::new()), "measured from the new pin");
    assert!(!dir.path().join("health.json").exists(), "the check's health is its own");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moves_with_galata_markets_down_exit_1_and_save_nothing() {
    let (held, url) = markets().await;
    held.lock().unwrap().prices.insert("BTC".into(), json!({"price": seen("60000", now_ms())}));
    held.lock().unwrap().watch(&["BTC"]);
    let dir = data(&url, json!({}));
    assert_eq!(poll(&dir, &["--moves"]).0, 3, "BTC pinned, and the watchlist kept");
    let pins = std::fs::read(dir.path().join("moves.json")).unwrap();
    // Down: the kept watchlist is checked, its prices fail, and the pins stay.
    held.lock().unwrap().down = true;
    assert_eq!(poll(&dir, &["--moves"]).0, 1);
    assert_eq!(std::fs::read(dir.path().join("moves.json")).unwrap(), pins);
}

/// galata-markets' `/v1/health` on a free port, answering every GET with
/// `body`. Returns its address.
fn health(body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    url
}

fn poll_services(dir: &tempfile::TempDir) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_galata-watcher-poll"))
        .args(["--data", dir.path().to_str().unwrap(), "--services"])
        .env_clear()
        .output()
        .unwrap();
    (out.status.code().unwrap(), String::from_utf8(out.stdout).unwrap())
}

#[test]
fn a_new_health_finding_prints_one_alert_and_exits_0_then_3() {
    let url = health(r#"{"at_micros":1,"state":"down","services":[{"service":"ledger:derive-xyz","state":"down","findings":[{"id":"ledger:derive-xyz/not-reporting","kind":"not-reporting","observed":"ledger:derive-xyz last reported long ago","expected":"a report every 660 s"}]}]}"#);
    let dir = data(&url, json!({}));
    let (code, out) = poll_services(&dir);
    assert_eq!(code, 0, "{out}");
    let alert: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(alert["kind"], "health_finding");
    assert_eq!(alert["topic"], "ops");
    assert_eq!(alert["market"], "ledger:derive-xyz");
    assert_eq!(poll_services(&dir), (3, String::new()), "said once");
}

#[test]
fn health_with_no_markets_url_is_quiet() {
    let dir = data("http://127.0.0.1:9", json!({}));
    std::fs::write(dir.path().join("config.json"), json!({"telegram_chat": "1"}).to_string()).unwrap();
    assert_eq!(poll_services(&dir), (3, String::new()));
}

/// One run of the poll's host mode: it needs no galata-markets and no token.
fn poll_host(dir: &tempfile::TempDir) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_galata-watcher-poll"))
        .args(["--data", dir.path().to_str().unwrap(), "--host"])
        .env_clear()
        .output()
        .unwrap();
    (out.status.code().unwrap(), String::from_utf8(out.stdout).unwrap())
}

/// A snapshot taken now with the Data volume `pct`% used, as the collector
/// writes it.
fn host_snapshot(dir: &tempfile::TempDir, pct: u64) {
    let gib: u64 = 1 << 30;
    let snapshot = json!({
        "schema": 1, "taken_ms": now_ms(), "host": "studio", "uptime_s": 3600,
        "mem_total_b": 64 * gib, "mem_used_b": 40 * gib, "pressure": "normal",
        "swap_total_b": 2 * gib, "swap_used_b": 0, "load": [1.0, 1.0, 1.0], "cores": 18,
        "cpu_busy_pct": 10.0, "data_used_b": 20 * gib * pct,
        "container_size_b": 2000 * gib, "container_free_b": 20 * gib * (100 - pct)
    });
    std::fs::write(dir.path().join("host-snapshot.json"), snapshot.to_string()).unwrap();
}

#[test]
fn a_host_never_measured_is_quiet_and_keeps_nothing() {
    // 01:00 local is never a status slot, so only findings can be said.
    let dir = data("http://127.0.0.1:9", zoned(&zone_at(1)));
    assert_eq!(poll_host(&dir), (3, String::new()));
    assert!(!dir.path().join("host.json").exists());
}

#[test]
fn a_full_disk_prints_one_ops_alert_and_exits_0_then_3() {
    let dir = data("http://127.0.0.1:9", zoned(&zone_at(1)));
    host_snapshot(&dir, 95);
    let (code, out) = poll_host(&dir);
    assert_eq!(code, 0, "{out}");
    let alert: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(alert["kind"], "host_finding");
    assert_eq!(alert["topic"], "ops");
    assert!(alert["text"].as_str().unwrap().contains("Data volume 95% used"), "{alert}");
    assert_eq!(poll_host(&dir), (3, String::new()), "said once");
    let kept: Value = serde_json::from_slice(&std::fs::read(dir.path().join("host.json")).unwrap()).unwrap();
    assert_eq!(kept["seen"], true);
    assert!(kept["alerted"]["disk_high"].is_object(), "{kept}");
}

/// `/v1/risk`'s answer stating the VaR limit `state`, at placeholder
/// figures: never the real limit or book.
fn limits_answer(state: &str) -> Value {
    json!({"measurement": {
        "measured_at": (now_ms() as i64 - 60_000) * 1000,
        "var_99_usd": 1.0,
        "factors": [{"factor": "AAA", "share_pct": 40.0}],
        "limits": {
            "var_99": {"state": state, "figure": 1200.0, "limit": 1000.0},
            "gross": {"state": "not_set"},
            "factor_share": {"state": "not_set"}
        }
    }})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_limit_breach_prints_one_risk_alert_and_exits_0_then_3() {
    let (held, url) = markets().await;
    held.lock().unwrap().risk = Some(limits_answer("breached"));
    let dir = data(&url, json!({}));
    let (code, out) = poll(&dir, &["--limits"]);
    assert_eq!(code, 0);
    let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 1, "{out}");
    assert_eq!((&lines[0]["kind"], &lines[0]["topic"]), (&json!("risk_limit_breached"), &json!("risk")));
    assert_eq!(poll(&dir, &["--limits"]), (3, String::new()), "said once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limits_with_no_risk_answer_exit_3_and_keep_the_saved_states() {
    let (held, url) = markets().await;
    held.lock().unwrap().risk = Some(limits_answer("within"));
    let dir = data(&url, json!({}));
    assert_eq!(poll(&dir, &["--limits"]), (3, String::new()), "the first run keeps a state within, silently");
    let kept = std::fs::read(dir.path().join("limits.json")).unwrap();
    held.lock().unwrap().risk = None;
    assert_eq!(poll(&dir, &["--limits"]).0, 3);
    held.lock().unwrap().down = true;
    assert_eq!(poll(&dir, &["--limits"]).0, 3);
    assert_eq!(std::fs::read(dir.path().join("limits.json")).unwrap(), kept);
}

#[test]
fn limits_is_named_in_the_usage() {
    let out = Command::new(env!("CARGO_BIN_EXE_galata-watcher-poll")).args(["--limits", "--help"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stderr).unwrap().contains("--limits"));
}
