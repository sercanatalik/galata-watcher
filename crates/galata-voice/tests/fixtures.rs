//! The rules read every stored message in the fixtures: one of each kind
//! and layout the watcher sends, with invented accounts and figures.

use std::path::PathBuf;

use galata_voice::check;
use galata_voice::words::Words;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

#[test]
fn every_fixture_message_is_read() {
    let report = check::run(&[fixtures()], 0, &Words::built_in()).unwrap();
    assert!(report.passed(), "{:#?}", report.unread);
    assert_eq!(report.read(), 27);
    // Every kind the rules cover is among them.
    for kind in [
        "take_profit", "stop_loss", "trigger_unclassified", "fill_unclassified", "liquidation", "near_liquidation", "level", "price_move", "algo_trade",
        "algo_switch", "health_finding", "health_recovered", "host_finding", "host_recovered", "host_status", "market_update", "pnl_summary", "digest",
    ] {
        assert!(report.kinds.contains_key(kind), "no fixture of kind {kind}");
    }
}

#[test]
fn a_message_the_rules_cannot_read_fails_the_check_without_its_figures() {
    let dir = tempfile::tempdir().unwrap();
    let altered = r#"{"id":"pnl-9","kind":"pnl_summary","market":"","event_ms":1700000000000,"detected_ms":1700000000000,"late":false,"text":"PnL summary, 17:00\nPnL ($) 24h 30D All\nMain +2,950 +3,000 +3,000\nFunding paid today: 1234."}"#;
    std::fs::write(dir.path().join("history.jsonl"), format!("{altered}\nnot json\n")).unwrap();
    let report = check::run(&[dir.path().to_path_buf()], 0, &Words::built_in()).unwrap();
    assert!(!report.passed());
    assert_eq!(report.kinds["pnl_summary"], (1, 1));
    assert_eq!(report.unread[0], ("pnl-9".to_string(), "PnL summary: line `Funding paid today: ####.`".to_string()));
    assert!(report.unread[1].1.starts_with("not a stored message"));
    // Messages before the given moment are left out.
    let later = check::run(&[dir.path().join("history.jsonl")], 1_700_000_000_001, &Words::built_in()).unwrap();
    assert_eq!(later.read(), 0);
}

#[test]
fn the_command_fails_on_an_unread_message_and_passes_on_the_fixtures() {
    let run = |path: &std::path::Path| std::process::Command::new(env!("CARGO_BIN_EXE_galata-voice")).arg("check").arg(path).output().unwrap();
    let ok = run(&fixtures());
    assert_eq!(ok.status.code(), Some(0), "{}", String::from_utf8_lossy(&ok.stdout));
    assert!(String::from_utf8_lossy(&ok.stdout).contains("27 messages read, 0 the rules could not read"));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("h.jsonl"), r#"{"id":"d-1","kind":"digest","market":"","event_ms":1,"detected_ms":1,"late":false,"text":"Daily digest, 2026-01-15\nSomething new"}"#).unwrap();
    assert_eq!(run(dir.path()).status.code(), Some(1));
}
