//! The voice service against stand-ins for the voice server and the
//! language model. Every account, market level and figure here is invented.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use galata_voice::script::Wording;
use galata_voice::store::{Entry, Store};
use galata_voice::{App, Config, router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "voice-token";
const NOW: u64 = 1_700_000_000_000;
const DAY: u64 = 24 * 60 * 60 * 1000;

/// A WAV of silence: mono, 16-bit, 24 kHz.
fn silence(seconds: u32) -> Vec<u8> {
    let data = seconds * 24_000 * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    for field in [16u32, 0x0001_0001, 24_000, 48_000, 0x0010_0002] {
        wav.extend_from_slice(&field.to_le_bytes());
    }
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data.to_le_bytes());
    wav.resize(wav.len() + data as usize, 0);
    wav
}

/// How a stand-in server behaves.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Answers,
    Refuses,
    NeverAnswers,
}

/// A stand-in voice server: answers each script with silence, and keeps
/// what it was asked.
struct Voice {
    url: String,
    asked: Arc<Mutex<Vec<Value>>>,
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn voice(mode: Mode, seconds: u32) -> Voice {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let app = Router::new().route("/", get(|| async { "voice" })).route(
        "/v1/audio/speech",
        post(move |axum::Json(body): axum::Json<Value>| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(body);
                match mode {
                    Mode::Answers => ([(header::CONTENT_TYPE, "audio/wav")], silence(seconds)).into_response(),
                    Mode::Refuses => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    Mode::NeverAnswers => {
                        tokio::time::sleep(Duration::from_secs(600)).await;
                        StatusCode::OK.into_response()
                    }
                }
            }
        }),
    );
    Voice { url: serve(app).await, asked }
}

/// A stand-in language model: answers each request with the next of its
/// scripts, and keeps what it was asked.
struct Model {
    url: String,
    asked: Arc<Mutex<Vec<Value>>>,
}

async fn model(mode: Mode, scripts: &[&str]) -> Model {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let scripts: Arc<Vec<String>> = Arc::new(scripts.iter().map(|s| s.to_string()).collect());
    let next = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route("/v1/models", get(|| async { axum::Json(json!({"data": []})) })).route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| {
            let (seen, scripts, next) = (seen.clone(), scripts.clone(), next.clone());
            async move {
                seen.lock().unwrap().push(body);
                match mode {
                    Mode::Answers => {
                        let i = next.fetch_add(1, Ordering::SeqCst).min(scripts.len().saturating_sub(1));
                        axum::Json(json!({"choices": [{"message": {"content": scripts[i]}}]})).into_response()
                    }
                    Mode::Refuses => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    Mode::NeverAnswers => {
                        tokio::time::sleep(Duration::from_secs(600)).await;
                        StatusCode::OK.into_response()
                    }
                }
            }
        }),
    );
    Model { url: serve(app).await, asked }
}

/// A stand-in for the Mac's converter, so these tests run where it is not:
/// it is called as the converter is, and copies the audio as it is.
fn converter(dir: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("converter.sh");
    std::fs::write(&path, "#!/bin/sh\ncp \"$7\" \"$8\"\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_string()
}

struct Service {
    app: App,
    clock: Arc<AtomicU64>,
    _dir: Option<tempfile::TempDir>,
    data: PathBuf,
}

/// Start the service over `data` with the given arguments added.
fn start_in(data: &Path, voice_url: &str, extra: &[&str]) -> Service {
    std::fs::create_dir_all(data).unwrap();
    let model_dir = data.join("voice-model");
    std::fs::create_dir_all(&model_dir).unwrap();
    let mut args: Vec<String> = ["--data", data.to_str().unwrap(), "--voice-url", voice_url, "--voice-model", model_dir.to_str().unwrap(), "--voice-timeout-s", "1"]
        .map(String::from)
        .to_vec();
    if !extra.contains(&"--converter") {
        args.extend(["--converter".to_string(), converter(data)]);
    }
    args.extend(extra.iter().map(|s| s.to_string()));
    let config = Config::from_args(args).unwrap();
    let clock = Arc::new(AtomicU64::new(NOW));
    let time = clock.clone();
    let app = App::new(Store::open(data).unwrap(), TOKEN.into(), &config).with_clock(move || time.load(Ordering::SeqCst));
    Service { app, clock, _dir: None, data: data.to_path_buf() }
}

fn start(voice_url: &str, extra: &[&str]) -> Service {
    let dir = tempfile::tempdir().unwrap();
    let mut service = start_in(&dir.path().join("data"), voice_url, extra);
    service._dir = Some(dir);
    service
}

impl Service {
    async fn send(&self, request: Request<Body>) -> (StatusCode, Value) {
        let (status, bytes) = self.raw(request).await;
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn raw(&self, request: Request<Body>) -> (StatusCode, Vec<u8>) {
        let response = router(self.app.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        (status, response.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.send(Request::get(path).header(header::AUTHORIZATION, format!("Bearer {TOKEN}")).body(Body::empty()).unwrap()).await
    }

    async fn offer(&self, body: &Value) -> (StatusCode, Value) {
        self.send(with_token(Request::post("/messages"), body)).await
    }

    /// Offer a message and wait for its entry.
    async fn take(&self, body: &Value) -> Entry {
        let before = self.app.store().all().len();
        let (status, answer) = self.offer(body).await;
        assert_eq!((status, &answer), (StatusCode::ACCEPTED, &json!({"taken": true})), "{body}");
        self.entries(before + 1).await.pop().unwrap()
    }

    /// Wait until the store holds `count` entries: an offer is answered
    /// before its entry is made.
    async fn entries(&self, count: usize) -> Vec<Entry> {
        let started = Instant::now();
        loop {
            let got = self.app.store().all();
            if got.len() >= count {
                return got;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "the store never held {count} entries");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn health(&self) -> Value {
        let (status, health) = self.send(Request::get("/health").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        health
    }
}

fn with_token(request: axum::http::request::Builder, body: &Value) -> Request<Body> {
    request
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn stop_loss(id: &str) -> Value {
    json!({
        "id": id, "kind": "stop_loss", "topic": "risk", "time_ms": NOW - 1000,
        "text": "ETH stop-loss filled on example: sold 0.5 at 2,900",
        "alert": {
            "id": id, "kind": "stop_loss", "market": "ETH", "side": "sell", "size": "0.5", "price": "2900",
            "event_ms": NOW - 1000, "detected_ms": NOW - 500, "late": false,
            "text": "ETH stop-loss filled on example: sold 0.5 at 2,900", "account": "hyperliquid/example"
        }
    })
}

fn algo_trade(id: &str) -> Value {
    json!({
        "id": id, "kind": "algo_trade", "topic": "algos", "time_ms": NOW,
        "text": "algo1 bought 15.61 HYPE at 64.04",
        "alert": {
            "id": id, "kind": "algo_trade", "market": "HYPE", "side": "buy", "size": "15.61", "price": "64.04",
            "event_ms": NOW, "detected_ms": NOW, "late": false, "text": "algo1 bought 15.61 HYPE at 64.04", "account": "hyperliquid/example"
        }
    })
}

fn summary(id: &str, kind: &str, topic: &str, text: &str) -> Value {
    json!({"id": id, "kind": kind, "topic": topic, "time_ms": NOW, "text": text})
}

/// A market update of invented prices: `rows` are `market change`.
fn markets(id: &str, rows: &[(&str, &str)]) -> Value {
    let rows: Vec<String> = rows.iter().map(|(m, c)| format!("{m} 100.5 {c} -0.1 +0.1")).collect();
    summary(id, "market_update", "markets", &format!("Markets, 14:30\nlast 24h% H% L%\n{}", rows.join("\n")))
}

const SIX: [(&str, &str); 6] = [("BTC", "-8.94"), ("ETH", "-3.10"), ("NVDA", "-8.10"), ("AMD", "-9.18"), ("GOLD", "-1.30"), ("EUR", "+0.12")];

fn pnl(id: &str, total: &str, extra: &str) -> Value {
    let text = format!(
        "PnL summary, 17:00\nPnL ($) 24h 30D All\nOptions +500 n/a +1,000\nMain +2,950 +3,000 +3,000\nTotal {total} n/a +4,100\n\
         Risk unavailable.\nPositions ($) Δ 24h\nMain\n BTC +50.0k +2,100\n NVDA -9,000 -370{extra}"
    );
    summary(id, "pnl_summary", "book", &text)
}

// ---------------------------------------------------------------- skeleton

#[test]
fn the_configuration_is_read_from_the_arguments() {
    let args = [
        "--data", "/d", "--bind", "100.64.0.7:8795", "--token-file", "/t", "--words", "/w", "--voice-url", "http://127.0.0.1:9", "--voice-model", "/m", "--voice",
        "bm_george", "--model-url", "http://127.0.0.1:8", "--model-name", "local/other", "--model-timeout-s", "12", "--model-kinds", "market_update,digest",
    ];
    let config = Config::from_args(args.map(String::from)).unwrap();
    assert_eq!((config.bind.as_str(), config.data.as_str(), config.token_file.as_str(), config.words.as_deref()), ("100.64.0.7:8795", "/d", "/t", Some("/w")));
    assert_eq!((config.voice.url.as_str(), config.voice.model.as_str(), config.voice.voice.as_str()), ("http://127.0.0.1:9", "/m", "bm_george"));
    let m = config.model.unwrap();
    assert_eq!((m.url.as_str(), m.name.as_str(), m.timeout, m.kinds.len()), ("http://127.0.0.1:8", "local/other", Duration::from_secs(12), 2));

    let defaults = Config::from_args(["--data", "/d"].map(String::from)).unwrap();
    assert_eq!(defaults.voice.voice, "bf_emma");
    assert_eq!(defaults.model, None, "no language model unless one is given");
    let off = Config::from_args(["--data", "/d", "--model-url", "http://127.0.0.1:8", "--model-kinds", "none"].map(String::from)).unwrap();
    assert!(off.model.unwrap().kinds.is_empty());
    let on = Config::from_args(["--data", "/d", "--model-url", "http://127.0.0.1:8"].map(String::from)).unwrap();
    assert_eq!(on.model.unwrap().timeout, Duration::from_secs(60));

    assert!(Config::from_args(Vec::new()).unwrap_err().contains("--data"));
    assert!(Config::from_args(["--nope".to_string()]).unwrap_err().contains("--nope"));
    assert!(Config::from_args(["--bind".to_string()]).unwrap_err().contains("needs a value"));
    assert!(Config::from_args(["--data", "/d", "--model-url", "u", "--model-kinds", "stop_loss"].map(String::from)).unwrap_err().contains("stop_loss"));
    assert!(Config::from_args(["--data", "/d", "--voice-timeout-s", "soon"].map(String::from)).unwrap_err().contains("seconds"));
}

#[tokio::test]
async fn health_answers_without_a_token_and_reveals_no_message() {
    let v = voice(Mode::Answers, 2).await;
    let s = start(&v.url, &[]);
    s.take(&stop_loss("sl-1")).await;
    let health = s.health().await;
    assert_eq!(health["taking_in"], json!(true));
    assert_eq!(health["last_intake_ms"], json!(NOW));
    let said = health.to_string();
    for secret in ["ETH", "Ethereum", "2,900", "2900", "example", "top-loss", "sl-1", "0.5"] {
        assert!(!said.contains(secret), "health reveals `{secret}`: {said}");
    }
}

#[tokio::test]
async fn the_feed_topics_clips_settings_and_offers_need_the_token() {
    let v = voice(Mode::Answers, 2).await;
    let s = start(&v.url, &[]);
    s.take(&stop_loss("sl-1")).await;
    for (method, path) in [("GET", "/feed"), ("GET", "/topics"), ("GET", "/clips/1"), ("GET", "/settings"), ("PUT", "/settings"), ("POST", "/messages")] {
        for bearer in [None, Some("Bearer other"), Some("voice-token")] {
            let mut request = Request::builder().method(method).uri(path).header(header::CONTENT_TYPE, "application/json");
            if let Some(b) = bearer {
                request = request.header(header::AUTHORIZATION, b);
            }
            let (status, bytes) = s.raw(request.body(Body::from(stop_loss("sl-2").to_string())).unwrap()).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path} with {bearer:?}");
            assert!(bytes.is_empty(), "a refusal says nothing");
        }
    }
    assert_eq!(s.app.store().all().len(), 1);
    assert_eq!(s.health().await["taking_in"], json!(true));
}

#[tokio::test]
async fn a_valid_message_is_taken_in() {
    let v = voice(Mode::Answers, 2).await;
    let s = start(&v.url, &[]);
    let e = s.take(&stop_loss("sl-1")).await;
    assert_eq!((e.seq, e.id.as_str(), e.topic.name(), e.time_ms, e.taken_ms), (1, "sl-1", "risk", NOW - 1000, NOW));
    assert_eq!(e.text, "ETH stop-loss filled on example: sold 0.5 at 2,900");
    // A health message has no alert fields.
    let health = json!({"id": "health-1", "kind": "health_recovered", "topic": "ops", "time_ms": NOW, "text": "galata-markets recovered"});
    let e = s.take(&health).await;
    assert_eq!((e.topic.name(), e.script.as_str(), &e.wording), ("ops", "galata-markets recovered.", &Wording::AsWorded));
}

#[tokio::test]
async fn a_malformed_message_is_refused() {
    let v = voice(Mode::Answers, 2).await;
    let s = start(&v.url, &[]);
    let mut no_topic = stop_loss("sl-1");
    no_topic.as_object_mut().unwrap().remove("topic");
    let mut unknown_kind = stop_loss("sl-2");
    unknown_kind["kind"] = json!("rumour");
    let mut no_id = stop_loss("x");
    no_id["id"] = json!("  ");
    let mut no_text = stop_loss("sl-3");
    no_text["text"] = json!("");
    for bad in [no_topic, unknown_kind, no_id, no_text, json!("not a message")] {
        let (status, body) = s.offer(&bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert!(body["error"].is_string(), "{body}");
    }
    let not_json = Request::post("/messages").header(header::AUTHORIZATION, format!("Bearer {TOKEN}")).header(header::CONTENT_TYPE, "application/json").body(Body::from("{")).unwrap();
    assert_eq!(s.send(not_json).await.0, StatusCode::BAD_REQUEST);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(s.app.store().all().is_empty());
}

#[tokio::test]
async fn a_repeated_message_is_accepted_without_a_second_entry() {
    let v = voice(Mode::Answers, 2).await;
    let dir = tempfile::tempdir().unwrap();
    let s = start_in(dir.path(), &v.url, &[]);
    s.take(&stop_loss("sl-1")).await;
    assert_eq!(s.offer(&stop_loss("sl-1")).await, (StatusCode::ACCEPTED, json!({"taken": false})));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(s.app.store().all().len(), 1);
    assert_eq!(v.asked.lock().unwrap().len(), 1, "one clip");
    // Nor after a restart.
    drop(s);
    let s = start_in(dir.path(), &v.url, &[]);
    assert_eq!(s.offer(&stop_loss("sl-1")).await.1, json!({"taken": false}));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(s.app.store().all().len(), 1);
}

#[tokio::test]
async fn entries_and_clips_survive_a_restart_and_identifiers_continue() {
    let v = voice(Mode::Answers, 2).await;
    let dir = tempfile::tempdir().unwrap();
    let first = start_in(dir.path(), &v.url, &[]);
    for id in ["sl-1", "sl-2", "sl-3"] {
        first.take(&stop_loss(id)).await;
    }
    let before = first.app.store().all();
    assert_eq!(before.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2, 3]);
    drop(first);

    let second = start_in(dir.path(), &v.url, &[]);
    assert_eq!(second.app.store().all(), before);
    let (status, clip) = second.raw(Request::get("/clips/2").header(header::AUTHORIZATION, format!("Bearer {TOKEN}")).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!clip.is_empty());
    assert_eq!(second.take(&stop_loss("sl-4")).await.seq, 4);
}

#[tokio::test]
async fn identifiers_continue_from_the_highest_used_even_when_entries_are_gone() {
    let v = voice(Mode::Answers, 2).await;
    let dir = tempfile::tempdir().unwrap();
    let first = start_in(dir.path(), &v.url, &[]);
    first.take(&stop_loss("sl-1")).await;
    first.take(&stop_loss("sl-2")).await;
    drop(first);
    std::fs::write(dir.path().join("entries.jsonl"), "").unwrap();
    let second = start_in(dir.path(), &v.url, &[]);
    assert!(second.app.store().all().is_empty());
    assert_eq!(second.take(&stop_loss("sl-9")).await.seq, 3);
}

// ------------------------------------------------------------------- clips

#[tokio::test]
async fn an_alert_is_rendered_with_the_configured_voice() {
    let v = voice(Mode::Answers, 5).await;
    let s = start(&v.url, &[]);
    let e = s.take(&stop_loss("sl-1")).await;
    assert!(e.script.contains("Ethereum") && e.script.contains("example") && e.script.contains("sold 0.5 at 2,900"), "{}", e.script);
    assert_eq!((&e.wording, e.speak, e.clip.map(|c| c.ms), &e.clip_error), (&Wording::Phrases, true, Some(5_000), &None));
    let asked = v.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!((asked[0]["voice"].as_str(), asked[0]["lang_code"].as_str(), asked[0]["response_format"].as_str()), (Some("bf_emma"), Some("b"), Some("wav")));
    assert_eq!(asked[0]["input"].as_str(), Some(e.script.as_str()));
    // The model is a path on this machine, never a name to fetch.
    assert!(asked[0]["model"].as_str().unwrap().starts_with('/'), "{}", asked[0]["model"]);
    assert!(s.app.store().clip_path(e.seq).exists());
}

#[tokio::test]
async fn k_is_spelled_out_for_the_voice_and_not_in_the_script() {
    let v = voice(Mode::Answers, 5).await;
    let s = start(&v.url, &[]);
    let e = s.take(&pnl("pnl-1", "+3,420", "")).await;
    assert!(e.script.contains("3k"), "{}", e.script);
    let input = v.asked.lock().unwrap()[0]["input"].as_str().unwrap().to_string();
    assert!(input.contains("3 K") && !input.contains("3k"), "{input}");
}

#[tokio::test]
async fn a_voice_server_that_never_answers_leaves_the_entry_without_a_clip() {
    let v = voice(Mode::NeverAnswers, 5).await;
    let s = start(&v.url, &[]);
    let started = Instant::now();
    let e = s.take(&stop_loss("sl-1")).await;
    assert!(started.elapsed() < Duration::from_secs(5), "an alert's entry within five seconds");
    assert_eq!((e.clip, e.speak), (None, true));
    assert_eq!(e.clip_error.as_deref(), Some("no clip within 1 seconds"));
    assert!(e.script.contains("Ethereum"), "the script is kept: {}", e.script);
    // The next message is still taken in.
    assert_eq!(s.take(&stop_loss("sl-2")).await.seq, 2);
    assert_eq!(s.health().await["today"]["failed_renders"], json!(2));
}

#[tokio::test]
async fn a_voice_server_that_refuses_leaves_the_entry_without_a_clip() {
    let v = voice(Mode::Refuses, 5).await;
    let s = start(&v.url, &[]);
    let e = s.take(&stop_loss("sl-1")).await;
    assert_eq!((e.clip, e.clip_error.as_deref()), (None, Some("the voice server answered 500")));
    let (status, _) = s.get("/clips/1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(s.health().await["today"]["failed_renders"], json!(1));
    assert!(std::fs::read_dir(s.data.join("clips")).unwrap().next().is_none(), "nothing half-made is left");
}

#[tokio::test]
async fn an_absent_voice_server_is_reported_and_messages_are_still_taken_in() {
    // Nothing listens here.
    let s = start("http://127.0.0.1:9", &[]);
    let health = s.health().await;
    assert_eq!(health["voice_model"]["state"], json!("not_answering"));
    assert_eq!(health["taking_in"], json!(true));
    let e = s.take(&stop_loss("sl-1")).await;
    assert_eq!((e.clip, e.clip_error.as_deref()), (None, Some("the voice server does not answer")));
    assert!(e.script.contains("Ethereum"));
}

#[tokio::test]
async fn a_missing_voice_model_is_named() {
    let v = voice(Mode::Answers, 2).await;
    let s = start(&v.url, &["--voice-model", "/nowhere/Kokoro-82M-bf16"]);
    let health = s.health().await;
    assert_eq!(health["voice_model"], json!({"state": "missing", "voice": "bf_emma", "missing": "/nowhere/Kokoro-82M-bf16"}));
    assert_eq!(health["taking_in"], json!(true));
    let ready = start(&v.url, &[]);
    assert_eq!(ready.health().await["voice_model"]["state"], json!("ready"));
}

/// With the Mac's own converter: a fifteen-second clip is AAC, well under
/// 150 KB, and its recorded length is the audio's.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_fifteen_second_clip_is_stored_compressed() {
    let v = voice(Mode::Answers, 15).await;
    let s = start(&v.url, &["--converter", "afconvert", "--voice-timeout-s", "8"]);
    let e = s.take(&stop_loss("sl-1")).await;
    let clip = e.clip.unwrap_or_else(|| panic!("no clip: {:?}", e.clip_error));
    assert_eq!(clip.ms, 15_000);
    assert!(clip.bytes < 150 * 1024, "{} bytes", clip.bytes);
    let (status, bytes) = s.raw(Request::get("/clips/1").header(header::AUTHORIZATION, format!("Bearer {TOKEN}")).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes.len() as u64, clip.bytes);
    assert_eq!(&bytes[4..8], b"ftyp", "an MPEG-4 file");
    assert!(silence(15).len() as u64 > 4 * clip.bytes);
}

// -------------------------------------------------------------------- feed

#[tokio::test]
async fn the_feed_is_read_from_a_marker() {
    let v = voice(Mode::Answers, 2).await;
    let s = start(&v.url, &[]);
    s.take(&stop_loss("sl-1")).await;
    s.take(&algo_trade("algo-1")).await;
    s.take(&stop_loss("sl-2")).await;

    let (status, all) = s.get("/feed").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(all["entries"].as_array().unwrap().iter().map(|e| e["seq"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(all["last"], json!(3));
    let first = &all["entries"][0];
    for field in ["seq", "id", "topic", "kind", "time_ms", "taken_ms", "text", "script", "wording", "speak", "clip"] {
        assert!(!first[field].is_null(), "an entry lacks `{field}`: {first}");
    }
    assert_eq!(first["clip"], json!({"ms": 2000, "bytes": first["clip"]["bytes"], "url": "/clips/1"}));
    assert_eq!(first["wording"], json!({"by": "phrases"}));

    // Resuming: what follows the marker, and nothing earlier.
    let (_, resumed) = s.get("/feed?after=1").await;
    assert_eq!(resumed["entries"].as_array().unwrap().iter().map(|e| e["seq"].as_u64().unwrap()).collect::<Vec<_>>(), [2, 3]);
    // Nothing new.
    let (_, none) = s.get("/feed?after=3").await;
    assert_eq!((none["entries"].as_array().unwrap().len(), &none["last"]), (0, &json!(3)));
    // One topic.
    let (_, risk) = s.get("/feed?topics=risk").await;
    assert_eq!(risk["entries"].as_array().unwrap().iter().map(|e| e["topic"].as_str().unwrap()).collect::<Vec<_>>(), ["risk", "risk"]);
    let (_, two) = s.get("/feed?after=1&topics=algos,ops").await;
    assert_eq!(two["entries"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap()).collect::<Vec<_>>(), ["algo-1"]);

    assert_eq!(s.get("/feed?topics=gossip").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(s.get("/feed?after=soon").await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_topics_are_listed() {
    let s = start("http://127.0.0.1:9", &[]);
    assert_eq!(s.get("/topics").await, (StatusCode::OK, json!({"topics": ["risk", "markets", "book", "ops", "algos"]})));
}

#[tokio::test]
async fn a_clip_is_fetched_by_its_entry_and_a_clip_that_is_gone_is_not_found() {
    let v = voice(Mode::Answers, 2).await;
    let s = start(&v.url, &[]);
    s.take(&stop_loss("sl-1")).await;
    let fetch = |path: &'static str| Request::get(path).header(header::AUTHORIZATION, format!("Bearer {TOKEN}")).body(Body::empty()).unwrap();
    let (status, bytes) = s.raw(fetch("/clips/1")).await;
    assert_eq!((status, bytes), (StatusCode::OK, silence(2)));
    assert_eq!(s.raw(fetch("/clips/7")).await.0, StatusCode::NOT_FOUND);
    assert_eq!(s.raw(fetch("/clips/first")).await.0, StatusCode::BAD_REQUEST);
    std::fs::remove_file(s.app.store().clip_path(1)).unwrap();
    assert_eq!(s.raw(fetch("/clips/1")).await.0, StatusCode::NOT_FOUND);
}

// --------------------------------------------------------------- retention

#[tokio::test]
async fn a_day_old_entry_and_its_clip_are_removed() {
    let v = voice(Mode::Answers, 2).await;
    let dir = tempfile::tempdir().unwrap();
    let s = start_in(dir.path(), &v.url, &[]);
    s.take(&stop_loss("sl-old")).await;
    s.clock.store(NOW + DAY / 2, Ordering::SeqCst);
    s.take(&stop_loss("sl-mid")).await;
    // A moment short of a day: both are kept.
    s.clock.store(NOW + DAY - 1, Ordering::SeqCst);
    assert_eq!(s.get("/feed").await.1["entries"].as_array().unwrap().len(), 2);
    assert_eq!(s.get("/clips/1").await.0, StatusCode::OK);
    // A day on: the first is gone, with its clip.
    s.clock.store(NOW + DAY + 1, Ordering::SeqCst);
    let (_, feed) = s.get("/feed").await;
    assert_eq!(feed["entries"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap()).collect::<Vec<_>>(), ["sl-mid"]);
    assert_eq!(s.get("/clips/1").await.0, StatusCode::NOT_FOUND);
    assert!(!s.app.store().clip_path(1).exists());
    assert_eq!(s.get("/clips/2").await.0, StatusCode::OK);
    // And stays gone after a restart, the numbers going on from the highest.
    drop(s);
    let s = start_in(dir.path(), &v.url, &[]);
    s.clock.store(NOW + DAY + 2, Ordering::SeqCst);
    assert_eq!(s.app.store().all().len(), 1);
    assert_eq!(s.take(&stop_loss("sl-new")).await.seq, 3);
}

#[tokio::test]
async fn over_the_cap_the_oldest_clips_go_and_their_entries_stay() {
    let v = voice(Mode::Answers, 1).await;
    let mut s = start(&v.url, &[]);
    let one = silence(1).len() as u64;
    // Room for two clips and a little.
    s.app = s.app.clone().with_cap(2 * one + 100);
    for id in ["sl-1", "sl-2", "sl-3", "sl-4"] {
        s.take(&stop_loss(id)).await;
    }
    let entries = s.app.store().all();
    assert_eq!(entries.len(), 4, "every entry is still listed");
    assert_eq!(entries.iter().map(|e| e.clip.is_some()).collect::<Vec<_>>(), [false, false, true, true]);
    assert!(entries.iter().all(|e| e.script.contains("Ethereum")), "the text and script are kept");
    assert_eq!(s.get("/clips/1").await.0, StatusCode::NOT_FOUND);
    assert_eq!(s.get("/clips/4").await.0, StatusCode::OK);
    let held: u64 = std::fs::read_dir(s.data.join("clips")).unwrap().map(|f| f.unwrap().metadata().unwrap().len()).sum();
    assert!(held <= 2 * one + 100, "{held} bytes of clips");
    let (_, feed) = s.get("/feed").await;
    assert!(feed["entries"][0]["clip"].is_null() && feed["entries"][0]["script"].is_string());
}

// ---------------------------------------------------------------- settings

#[tokio::test]
async fn the_number_of_movers_is_three_or_five_and_is_kept() {
    let v = voice(Mode::Answers, 2).await;
    let dir = tempfile::tempdir().unwrap();
    let s = start_in(dir.path(), &v.url, &[]);
    assert_eq!(s.get("/settings").await, (StatusCode::OK, json!({"movers": 3})));
    let e = s.take(&markets("m-1", &SIX)).await;
    for (name, named) in [("A M D", true), ("Bitcoin", true), ("Nvidia", true), ("Ethereum", false), ("gold", false)] {
        assert_eq!(e.script.contains(name), named, "{name}: {}", e.script);
    }
    // Four is refused, and nothing changes.
    for bad in [json!({"movers": 4}), json!({"movers": "five"}), json!({})] {
        assert_eq!(s.send(with_token(Request::put("/settings"), &bad)).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(s.get("/settings").await.1, json!({"movers": 3}));
    // Five: reported, and the next update follows it.
    assert_eq!(s.send(with_token(Request::put("/settings"), &json!({"movers": 5}))).await, (StatusCode::OK, json!({"movers": 5})));
    let e = s.take(&markets("m-2", &SIX)).await;
    for name in ["A M D", "Bitcoin", "Nvidia", "Ethereum", "gold"] {
        assert!(e.script.contains(name), "{name}: {}", e.script);
    }
    assert!(!e.script.contains("euro"), "{}", e.script);
    drop(s);
    let s = start_in(dir.path(), &v.url, &[]);
    assert_eq!(s.get("/settings").await.1, json!({"movers": 5}));
}

// ----------------------------------------------------------------- scripts

#[tokio::test]
async fn an_unrecognised_summary_is_a_fixed_line_recorded_and_counted() {
    let v = voice(Mode::Answers, 2).await;
    let s = start(&v.url, &[]);
    let altered = pnl("pnl-1", "+3,420", "\nFunding paid today: 12.");
    let e = s.take(&altered).await;
    assert_eq!(e.script, "A P and L summary arrived and could not be read out.");
    assert!(matches!(&e.wording, Wording::Unreadable { reason } if reason.contains("Funding paid today")), "{:?}", e.wording);
    assert!(e.speak && e.clip.is_some());
    // Nothing of the parts it did recognise.
    assert!(!e.script.contains("3k") && !e.script.contains("book is"), "{}", e.script);
    assert_eq!(s.health().await["today"], json!({"unrecognised": 1, "failed_renders": 0, "fallbacks": 0}));
    // The next unreadable one is recorded and counted, and not said again.
    let e = s.take(&pnl("pnl-2", "+3,420", "\nFunding paid today: 12.")).await;
    assert_eq!((e.speak, e.clip), (false, None));
    assert_eq!(s.health().await["today"]["unrecognised"], json!(2));
    // A kind with no rules, and an alert without its fields.
    let e = s.take(&summary("opt-1", "options_digest", "book", "Options digest\nETH 3400C")).await;
    assert_eq!(e.script, "An options digest arrived and could not be read out.");
    let mut bare = stop_loss("sl-bare");
    bare.as_object_mut().unwrap().remove("alert");
    assert_eq!(s.take(&bare).await.script, "A stop-loss alert arrived and could not be read out.");
    assert_eq!(s.health().await["today"]["unrecognised"], json!(4));
}

#[tokio::test]
async fn an_algo_book_update_is_spoken_when_it_says_something_new() {
    let v = voice(Mode::Answers, 2).await;
    let s = start(&v.url, &[]);
    let book = |id: &str, day: &str, age: &str| {
        let text = format!("Algo book, 14:00\nPnL ($) 24h 30D All\nPaper {day} +70 +870\n algo1 {day} +70 +870\nPositions ($) Δ uPnL\nalgo1\n BTC -2,100 +30\nLast trades ($):\nalgo1\n BTC {age} -2,100 @61,240\n24h/30D realised; All with open.");
        summary(id, "algo_book", "algos", &text)
    };
    let e = s.take(&book("algo-book-1", "+70", "5m")).await;
    assert!(e.speak && e.clip.is_some(), "{}", e.script);
    assert_eq!(e.wording, Wording::Phrases);
    for part in ["Algo1", "100 dollars", "900 dollars", "one position, Bitcoin, short 2k", "algo1 sold Bitcoin, 5 minutes ago"] {
        assert!(e.script.contains(part), "`{part}` missing: {}", e.script);
    }
    // An hour on with nothing but the trade's age changed: kept, not said.
    let e = s.take(&book("algo-book-2", "+70", "1h")).await;
    assert_eq!((e.speak, e.clip), (false, None));
    assert!(e.script.contains("1 hour ago"), "recorded with its script: {}", e.script);
    // A figure that reads differently is said.
    assert!(s.take(&book("algo-book-3", "+400", "2h")).await.speak);
    assert_eq!(s.health().await["today"]["unrecognised"], json!(0));
}

#[tokio::test]
async fn a_market_update_is_spoken_only_when_it_says_something_new() {
    let v = voice(Mode::Answers, 2).await;
    let dir = tempfile::tempdir().unwrap();
    let s = start_in(dir.path(), &v.url, &[]);
    let base = [("BTC", "-8.94"), ("NVDA", "-8.10"), ("AMD", "-9.18"), ("EUR", "+0.12")];
    assert!(s.take(&markets("m-1", &base)).await.speak, "the first after a start");
    // The same three in the same order, none a further 1% on.
    let same = s.take(&markets("m-2", &[("BTC", "-8.50"), ("NVDA", "-8.40"), ("AMD", "-9.90"), ("EUR", "+0.30")])).await;
    assert_eq!((same.speak, same.clip, &same.wording), (false, None, &Wording::Phrases));
    assert!(same.script.contains("A M D") && same.script.contains("9.9 percent"), "recorded with its script: {}", same.script);
    // A further move of 1% in a market named.
    assert!(s.take(&markets("m-3", &[("BTC", "-8.50"), ("NVDA", "-8.40"), ("AMD", "-10.20"), ("EUR", "+0.30")])).await.speak);
    // A new leader.
    assert!(s.take(&markets("m-4", &[("BTC", "-10.30"), ("NVDA", "-8.40"), ("AMD", "-10.20"), ("EUR", "+0.30")])).await.speak);
    assert!(!s.take(&markets("m-5", &[("BTC", "-10.40"), ("NVDA", "-8.30"), ("AMD", "-10.10"), ("EUR", "+0.30")])).await.speak);
    // A market joins the three.
    assert!(s.take(&markets("m-6", &[("BTC", "-10.40"), ("NVDA", "-8.30"), ("AMD", "-10.10"), ("EUR", "-9.00")])).await.speak);
    assert_eq!(v.asked.lock().unwrap().len(), 4, "no clip is rendered for an unspoken update");
    // After a restart the first is spoken, though it says the same.
    drop(s);
    let s = start_in(dir.path(), &v.url, &[]);
    assert!(s.take(&markets("m-7", &[("BTC", "-10.40"), ("NVDA", "-8.30"), ("AMD", "-10.10"), ("EUR", "-9.00")])).await.speak);
    assert!(!s.take(&markets("m-8", &[("BTC", "-10.40"), ("NVDA", "-8.30"), ("AMD", "-10.10"), ("EUR", "-9.00")])).await.speak);
    assert!(dir.path().join("spoken.json").exists(), "what was last spoken is kept on disk");
}

#[tokio::test]
async fn a_pnl_summary_is_spoken_when_its_total_or_a_warning_changes() {
    let v = voice(Mode::Answers, 2).await;
    let s = start(&v.url, &[]);
    assert!(s.take(&pnl("p-1", "+3,420", "")).await.speak);
    // 3,420 and 3,180 are both said as 3k.
    assert!(!s.take(&pnl("p-2", "+3,180", "")).await.speak);
    // 3,600 is said as 4k.
    assert!(s.take(&pnl("p-3", "+3,600", "")).await.speak);
    assert!(!s.take(&pnl("p-4", "+3,610", "")).await.speak);
    // A warning appears, stays, and goes.
    let warning = "\n⚠ algo1: its record holds GOLD the venue does not; left out of its risk.";
    let warned = s.take(&pnl("p-5", "+3,610", warning)).await;
    assert!(warned.speak && warned.script.contains("algo1"), "{}", warned.script);
    assert!(!s.take(&pnl("p-6", "+3,610", warning)).await.speak);
    assert!(s.take(&pnl("p-7", "+3,610", "")).await.speak);
    // The total turns down by the same amount.
    assert!(s.take(&pnl("p-8", "-3,610", "")).await.speak);
}

// --------------------------------------------------------------- the model

const MARKETS_GOOD: &str = "A M D is the biggest mover, off [f1] and trading at [f2]. Bitcoin is lower by [f3], and Nvidia has shed [f4].";

#[tokio::test]
async fn a_summary_is_worded_by_the_model_around_the_rules_figures() {
    let v = voice(Mode::Answers, 2).await;
    let m = model(Mode::Answers, &[MARKETS_GOOD]).await;
    let s = start(&v.url, &["--model-url", &m.url]);
    let e = s.take(&markets("m-1", &SIX)).await;
    assert_eq!(e.wording, Wording::Model);
    assert_eq!(e.script, "A M D is the biggest mover, off 9.2 percent and trading at 100.5. Bitcoin is lower by 8.9 percent, and Nvidia has shed 8.1 percent.");
    assert!(e.clip.is_some());
    // The model was given the chosen facts as tags, and no figure or other
    // line of the message.
    let asked = m.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    let sent = asked[0].to_string();
    for absent in ["9.18", "9.2", "100.5", "8.94", "Ethereum", "ETH", "gold", "GOLD", "euro", "EUR", "3.10", "Markets, 14:30"] {
        assert!(!sent.contains(absent), "the model was sent `{absent}`: {sent}");
    }
    assert!(sent.contains("A M D: FALLING by [f1]") && sent.contains("Bitcoin: FALLING by [f3]"), "{sent}");
    assert_eq!((asked[0]["model"].as_str(), asked[0]["reasoning_effort"].as_str()), (Some("local/inkling-2-mini"), Some("none")));
    let health = s.health().await;
    assert_eq!(health["language_model"], json!({"state": "ready", "model": "local/inkling-2-mini"}));
    assert_eq!(health["today"]["fallbacks"], json!(0));
    assert_eq!(s.get("/feed").await.1["entries"][0]["wording"], json!({"by": "model"}));
}

#[tokio::test]
async fn a_refused_script_falls_back_to_the_phrase_banks_with_the_same_figures() {
    let v = voice(Mode::Answers, 2).await;
    let m = model(Mode::Answers, &["Heading into the close, A M D is off [f1] at [f2], Bitcoin lower by [f3], Nvidia down [f4]."]).await;
    let s = start(&v.url, &["--model-url", &m.url]);
    let e = s.take(&markets("m-1", &SIX)).await;
    assert_eq!(e.wording, Wording::Fallback { reason: "refused: an added claim: `close`".into() });
    for part in ["A M D", "9.2 percent", "100.5", "Bitcoin", "8.9 percent", "Nvidia", "8.1 percent"] {
        assert!(e.script.contains(part), "`{part}` missing: {}", e.script);
    }
    assert!(!e.script.contains("close"), "{}", e.script);
    assert!(e.clip.is_some());
    assert_eq!(s.health().await["today"]["fallbacks"], json!(1));
    assert_eq!(s.get("/feed").await.1["entries"][0]["wording"], json!({"by": "fallback", "reason": "refused: an added claim: `close`"}));
}

#[tokio::test]
async fn a_model_that_never_answers_is_given_up_at_its_limit_and_the_clip_still_comes() {
    let v = voice(Mode::Answers, 2).await;
    let m = model(Mode::NeverAnswers, &[]).await;
    let s = start(&v.url, &["--model-url", &m.url, "--model-timeout-s", "1"]);
    let started = Instant::now();
    let e = s.take(&pnl("p-1", "+3,420", "")).await;
    assert!(started.elapsed() < Duration::from_secs(30), "a summary's clip within thirty seconds");
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(e.wording, Wording::Fallback { reason: "late".into() });
    assert!(e.script.contains("3k") && e.clip.is_some(), "{}", e.script);
    assert_eq!(s.health().await["today"]["fallbacks"], json!(1));
}

#[tokio::test]
async fn the_limits_as_configured_bound_a_summary_to_seventy_seconds() {
    // Sixty seconds for the model and eight for the voice, unless set.
    let config = Config::from_args(["--data", "/d", "--model-url", "http://127.0.0.1:8"].map(String::from)).unwrap();
    assert!(config.model.unwrap().timeout + config.voice.timeout < Duration::from_secs(70));
}

#[tokio::test]
async fn a_model_that_is_not_running_falls_back_and_is_reported() {
    let v = voice(Mode::Answers, 2).await;
    // Nothing listens here.
    let s = start(&v.url, &["--model-url", "http://127.0.0.1:9"]);
    let e = s.take(&markets("m-1", &SIX)).await;
    assert_eq!(e.wording, Wording::Fallback { reason: "not running: no connection".into() });
    assert!(e.script.contains("A M D") && e.clip.is_some());
    let health = s.health().await;
    assert_eq!(health["language_model"]["state"], json!("not_ready"));
    assert_eq!((&health["taking_in"], &health["today"]["fallbacks"]), (&json!(true), &json!(1)));

    let m = model(Mode::Refuses, &[]).await;
    let s = start(&v.url, &["--model-url", &m.url]);
    assert_eq!(s.take(&markets("m-1", &SIX)).await.wording, Wording::Fallback { reason: "not running: it answered 503".into() });
}

#[tokio::test]
async fn with_the_model_switched_off_the_phrase_banks_are_used_and_nothing_is_counted() {
    let v = voice(Mode::Answers, 2).await;
    let m = model(Mode::Answers, &[MARKETS_GOOD]).await;
    // No model configured at all.
    let none = start(&v.url, &[]);
    assert_eq!(none.take(&markets("m-1", &SIX)).await.wording, Wording::Phrases);
    assert_eq!(none.health().await["language_model"], json!({"state": "off"}));
    assert_eq!(none.health().await["today"]["fallbacks"], json!(0));
    // Configured, and switched off for every kind.
    let off = start(&v.url, &["--model-url", &m.url, "--model-kinds", "none"]);
    assert_eq!(off.take(&markets("m-1", &SIX)).await.wording, Wording::Phrases);
    assert_eq!(off.health().await["language_model"], json!({"state": "off"}));
    // On for the digest only: a market update is not sent to it.
    let digest_only = start(&v.url, &["--model-url", &m.url, "--model-kinds", "digest"]);
    assert_eq!(digest_only.take(&markets("m-1", &SIX)).await.wording, Wording::Phrases);
    assert_eq!(digest_only.health().await["today"]["fallbacks"], json!(0));
    assert!(m.asked.lock().unwrap().is_empty(), "the model was never asked");
}

#[tokio::test]
async fn an_alert_a_health_message_and_an_unspoken_or_figureless_summary_never_reach_the_model() {
    let v = voice(Mode::Answers, 2).await;
    let m = model(Mode::NeverAnswers, &[]).await;
    let s = start(&v.url, &["--model-url", &m.url, "--model-timeout-s", "1"]);
    let started = Instant::now();
    assert_eq!(s.take(&stop_loss("sl-1")).await.wording, Wording::Phrases);
    assert_eq!(s.take(&algo_trade("algo-1")).await.wording, Wording::Phrases);
    s.take(&json!({"id": "h-1", "kind": "health_recovered", "topic": "ops", "time_ms": NOW, "text": "galata-markets recovered"})).await;
    // No change given for any market: said from the phrase banks.
    let unavailable = summary("m-0", "market_update", "markets", "Markets, 14:30\nlast 24h% H% L%\nBTC 100.5 n/a n/a n/a\nETH 100.5 n/a n/a n/a");
    let e = s.take(&unavailable).await;
    assert_eq!(e.wording, Wording::Phrases);
    assert!(!e.script.contains("Bitcoin") && !e.script.contains("Ethereum"), "{}", e.script);
    // An unreadable summary.
    s.take(&summary("p-0", "pnl_summary", "book", "PnL summary, 17:00\nSomething else entirely")).await;
    assert!(started.elapsed() < Duration::from_millis(900), "none of them waited on the model");
    assert!(m.asked.lock().unwrap().is_empty(), "the model was never asked");
}

#[tokio::test]
async fn the_deployments_own_words_are_heard_on_the_next_message() {
    let v = voice(Mode::Answers, 2).await;
    let dir = tempfile::tempdir().unwrap();
    let words = dir.path().join("words");
    std::fs::create_dir_all(&words).unwrap();
    let s = start_in(&dir.path().join("data"), &v.url, &["--words", words.to_str().unwrap()]);
    assert!(s.take(&stop_loss("sl-1")).await.script.contains("Ethereum"));
    std::fs::write(words.join("names.json"), r#"{"markets": {"ETH": "Ethereum"}}"#).unwrap();
    std::fs::write(words.join("phrases.json"), r#"{"stop_loss": ["Stopped out of {market}."]}"#).unwrap();
    assert_eq!(s.take(&stop_loss("sl-2")).await.script, "Stopped out of Ethereum.");
    // A broken file leaves the service's own words in use.
    std::fs::write(words.join("phrases.json"), "{").unwrap();
    assert!(s.take(&stop_loss("sl-3")).await.script.contains("Ethereum"));
}

#[tokio::test]
async fn a_cold_voice_is_warmed_so_the_first_alert_still_has_its_clip() {
    // The voice server's first render takes longer than a clip's limit of
    // one second; every later one is quick.
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let cold = first.clone();
    let stub = Router::new().route(
        "/v1/audio/speech",
        axum::routing::post(move || {
            let cold = cold.clone();
            async move {
                if cold.swap(false, Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(2500)).await;
                }
                silence(1)
            }
        }),
    );
    let url = serve(stub).await;
    // Unwarmed, the first alert has no clip.
    let unwarmed = start(&url, &[]);
    let e = unwarmed.take(&stop_loss("sl-0")).await;
    assert_eq!((e.clip.is_some(), e.clip_error.as_deref()), (false, Some("no clip within 1 seconds")));
    // Warmed at start, an alert that arrives while the voice is still
    // loading waits its turn and has its clip.
    first.store(true, Ordering::SeqCst);
    let s = start(&url, &[]);
    s.app.warm();
    let e = s.take(&stop_loss("sl-1")).await;
    assert_eq!((e.clip.map(|c| c.ms), &e.clip_error), (Some(1_000), &None));
    // No warming clip is left behind.
    let left: Vec<_> = std::fs::read_dir(s.data.join("clips")).unwrap().flatten().map(|f| f.file_name()).collect();
    assert_eq!(left.len(), 1, "{left:?}");
}
