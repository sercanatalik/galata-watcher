//! The tool the lane runs to offer a message: against a stand-in voice
//! service. Accounts and figures are invented.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::post;
use serde_json::{Value, json};

/// A stand-in voice service, keeping the bearer and body of each offer.
/// `slow` never answers.
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

fn service(slow: bool, status: StatusCode) -> (String, Seen) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async move {
            let app = Router::new().route(
                "/messages",
                post(move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                    let kept = kept.clone();
                    async move {
                        let bearer = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                        kept.lock().unwrap().push((bearer, body));
                        if slow {
                            tokio::time::sleep(Duration::from_secs(600)).await;
                        }
                        status
                    }
                }),
            );
            axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app).await.unwrap();
        });
    });
    (url, seen)
}

fn run(data: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    let token = data.join("token");
    std::fs::write(&token, "voice-token\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_galata-voice-offer"))
        .args(["--data", data.to_str().unwrap(), "--token-file", token.to_str().unwrap()])
        .args(args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin.unwrap_or("").as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn configure(data: &Path, url: &str, timeout_ms: u64) {
    std::fs::write(data.join("voice.json"), json!({"url": url, "timeout_ms": timeout_ms}).to_string()).unwrap();
}

fn offers(data: &Path) -> Vec<Value> {
    std::fs::read_to_string(data.join("voice/offers.jsonl")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// A stop-loss as the poll prints it, with the topic it belongs to.
const STOP_LOSS: &str = r#"{"id":"sl-1","kind":"stop_loss","topic":"risk","market":"ETH","side":"sell","size":"0.5","price":"2900","event_ms":1700000000000,"detected_ms":1700000000500,"late":false,"text":"ETH stop-loss filled on example: sold 0.5 at 2,900","html":"<b>ETH</b> stop-loss","account":"hyperliquid/example"}"#;
const HEALTH: &str = r#"{"id":"health-1","kind":"health_finding","topic":"ops","market":"ledger:example","event_ms":1700000000000,"detected_ms":1700000000000,"late":false,"text":"ledger:example is held for a rate refusal"}"#;

#[test]
fn an_alert_is_offered_with_its_identifier_topic_and_fields() {
    let dir = tempfile::tempdir().unwrap();
    let (url, seen) = service(false, StatusCode::ACCEPTED);
    configure(dir.path(), &url, 2000);
    let out = run(dir.path(), &["--alert"], Some(STOP_LOSS));
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "Bearer voice-token");
    let body = &seen[0].1;
    assert_eq!((body["id"].as_str(), body["kind"].as_str(), body["topic"].as_str(), body["time_ms"].as_u64()), (Some("sl-1"), Some("stop_loss"), Some("risk"), Some(1_700_000_000_000)));
    assert_eq!(body["text"], json!("ETH stop-loss filled on example: sold 0.5 at 2,900"));
    assert_eq!((body["alert"]["market"].as_str(), body["alert"]["size"].as_str(), body["alert"]["account"].as_str()), (Some("ETH"), Some("0.5"), Some("hyperliquid/example")));
    let recorded = offers(dir.path());
    assert_eq!(recorded.len(), 1);
    assert_eq!((recorded[0]["id"].as_str(), recorded[0]["ok"].as_bool()), (Some("sl-1"), Some(true)));
    // The record holds nothing of the message.
    assert!(!recorded[0].to_string().contains("2,900") && !recorded[0].to_string().contains("example"));
}

#[test]
fn a_health_message_is_offered_under_ops_without_alert_fields() {
    let dir = tempfile::tempdir().unwrap();
    let (url, seen) = service(false, StatusCode::ACCEPTED);
    configure(dir.path(), &url, 2000);
    assert_eq!(run(dir.path(), &["--alert"], Some(HEALTH)).status.code(), Some(0));
    let body = seen.lock().unwrap()[0].1.clone();
    assert_eq!((body["kind"].as_str(), body["topic"].as_str(), body["text"].as_str()), (Some("health_finding"), Some("ops"), Some("ledger:example is held for a rate refusal")));
    assert!(body.get("alert").is_none(), "{body}");
    // An older poll's alert carries no topic: its kind says it.
    let untopiced = HEALTH.replace(r#""topic":"ops","#, "").replace("health-1", "health-2");
    assert_eq!(run(dir.path(), &["--alert"], Some(&untopiced)).status.code(), Some(0));
    assert_eq!(seen.lock().unwrap()[1].1["topic"], json!("ops"));
}

#[test]
fn without_a_voice_service_configured_nothing_is_done() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), &["--alert"], Some(STOP_LOSS));
    assert_eq!(out.status.code(), Some(0));
    assert!(!dir.path().join("voice").exists(), "nothing is recorded where nothing was offered");
    assert_eq!(run(dir.path(), &["--liveness", "broken"], None).status.code(), Some(0));
}

#[test]
fn a_voice_service_that_is_down_is_recorded_and_is_exit_one() {
    let dir = tempfile::tempdir().unwrap();
    // Nothing listens here.
    configure(dir.path(), "http://127.0.0.1:9", 2000);
    let out = run(dir.path(), &["--alert"], Some(STOP_LOSS));
    assert_eq!(out.status.code(), Some(1));
    let recorded = offers(dir.path());
    assert_eq!((recorded[0]["id"].as_str(), recorded[0]["ok"].as_bool(), recorded[0]["error"].as_str()), (Some("sl-1"), Some(false), Some("the voice service does not answer")));
}

#[test]
fn a_slow_voice_service_is_abandoned_at_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _seen) = service(true, StatusCode::ACCEPTED);
    configure(dir.path(), &url, 300);
    let started = Instant::now();
    let out = run(dir.path(), &["--alert"], Some(STOP_LOSS));
    assert!(started.elapsed() < Duration::from_secs(3), "abandoned at the limit, after {:?}", started.elapsed());
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(offers(dir.path())[0]["error"], json!("no answer within 300 ms"));
}

#[test]
fn a_refusal_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _seen) = service(false, StatusCode::UNAUTHORIZED);
    configure(dir.path(), &url, 2000);
    assert_eq!(run(dir.path(), &["--alert"], Some(STOP_LOSS)).status.code(), Some(1));
    assert_eq!(offers(dir.path())[0]["error"], json!("the voice service answered 401"));
}

#[test]
fn broken_and_recovered_are_each_offered_once() {
    let dir = tempfile::tempdir().unwrap();
    let (url, seen) = service(false, StatusCode::ACCEPTED);
    configure(dir.path(), &url, 2000);
    std::fs::write(dir.path().join("health.json"), r#"{"last_error": "venue: no connection"}"#).unwrap();
    // Recovered, with nothing broken: nothing is offered.
    assert_eq!(run(dir.path(), &["--liveness", "ok"], None).status.code(), Some(0));
    assert!(seen.lock().unwrap().is_empty());
    // Broken, then broken again: once.
    assert_eq!(run(dir.path(), &["--liveness", "broken"], None).status.code(), Some(0));
    assert_eq!(run(dir.path(), &["--liveness", "broken"], None).status.code(), Some(0));
    // Recovered, then again: once.
    assert_eq!(run(dir.path(), &["--liveness", "ok"], None).status.code(), Some(0));
    assert_eq!(run(dir.path(), &["--liveness", "ok"], None).status.code(), Some(0));
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!((seen[0].1["kind"].as_str(), seen[0].1["topic"].as_str()), (Some("health_finding"), Some("ops")));
    assert_eq!(seen[0].1["text"], json!("galata-watcher broken: 3 checks in a row failed. Last error: venue: no connection"));
    assert_eq!((seen[1].1["kind"].as_str(), seen[1].1["text"].as_str()), (Some("health_recovered"), Some("galata-watcher recovered: checks are succeeding again.")));
}

#[test]
fn a_broken_that_was_not_taken_is_offered_again() {
    let dir = tempfile::tempdir().unwrap();
    configure(dir.path(), "http://127.0.0.1:9", 500);
    assert_eq!(run(dir.path(), &["--liveness", "broken"], None).status.code(), Some(1));
    assert!(!dir.path().join("voice/broken").exists(), "not marked as said");
    let (url, seen) = service(false, StatusCode::ACCEPTED);
    configure(dir.path(), &url, 2000);
    assert_eq!(run(dir.path(), &["--liveness", "broken"], None).status.code(), Some(0));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn bad_arguments_and_a_bad_alert_are_exit_two() {
    let dir = tempfile::tempdir().unwrap();
    let (url, seen) = service(false, StatusCode::ACCEPTED);
    configure(dir.path(), &url, 2000);
    assert_eq!(run(dir.path(), &[], None).status.code(), Some(2));
    assert_eq!(run(dir.path(), &["--liveness", "maybe"], None).status.code(), Some(2));
    assert_eq!(run(dir.path(), &["--alert"], Some("not json")).status.code(), Some(2));
    assert_eq!(run(dir.path(), &["--alert"], Some(r#"{"id": "x"}"#)).status.code(), Some(2));
    assert!(seen.lock().unwrap().is_empty());
}
