//! Publishing the market clips, against stand-ins for the voice server and
//! the public host. Every market, price and key here is invented.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Multipart, Path as PathPart, State};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use galata_voice::publish::{DEFAULT_KINDS, Key, Public, PublicEntry, selected};
use galata_voice::render::Clip;
use galata_voice::script::Wording;
use galata_voice::store::{Entry, Store};
use galata_voice::{App, Config, router};
use galata_watcher::alert::{Kind, Topic};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "voice-token";
const NOW: u64 = 1_700_000_000_000;
const HOUR: u64 = 60 * 60 * 1000;
/// An invented signing key.
const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const OTHER_KEY: &str = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

const ALL_KINDS: [Kind; 22] = [
    Kind::TakeProfit,
    Kind::StopLoss,
    Kind::TriggerUnclassified,
    Kind::FillUnclassified,
    Kind::Liquidation,
    Kind::NearLiquidation,
    Kind::Level,
    Kind::Digest,
    Kind::PnlSummary,
    Kind::OptionsDigest,
    Kind::MarketUpdate,
    Kind::PriceMove,
    Kind::HealthFinding,
    Kind::HealthRecovered,
    Kind::HealthUnreadable,
    Kind::HealthReadable,
    Kind::HostStatus,
    Kind::HostFinding,
    Kind::HostRecovered,
    Kind::AlgoTrade,
    Kind::AlgoSwitch,
    Kind::AlgoBook,
];

// ------------------------------------------------------------- stand-ins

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

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// A stand-in voice server: answers each script with a second of silence.
async fn voice() -> String {
    let app = Router::new()
        .route("/", get(|| async { "voice" }))
        .route("/v1/audio/speech", post(|| async { ([(header::CONTENT_TYPE, "audio/wav")], silence(1)).into_response() }));
    serve(app).await
}

/// A stand-in for the Mac's converter: copies the audio as it is.
fn converter(dir: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("converter.sh");
    std::fs::write(&path, "#!/bin/sh\ncp \"$7\" \"$8\"\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_string()
}

/// How the stand-in public host behaves.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Accepts,
    Fails,
    /// Stores what it is sent and then answers as if it had failed.
    LosesItsAnswer,
    NeverAnswers,
}

/// What the stand-in public host has seen and stored.
struct Seen {
    mode: Mode,
    /// Every upload that arrived, whatever came of it.
    arrived: usize,
    /// The entries stored, in order, one per public identifier.
    stored: Vec<Value>,
    /// The size of each stored entry's clip.
    clips: Vec<usize>,
    /// An upload whose signature or time was wrong.
    refused: usize,
}

#[derive(Clone)]
struct Host {
    url: String,
    seen: Arc<Mutex<Seen>>,
}

impl Host {
    fn set(&self, mode: Mode) {
        self.seen.lock().unwrap().mode = mode;
    }
    fn stored(&self) -> Vec<Value> {
        self.seen.lock().unwrap().stored.clone()
    }
    fn arrived(&self) -> usize {
        self.seen.lock().unwrap().arrived
    }
}

/// A stand-in public host. It checks the signature as the real one does,
/// and stores an entry once per identifier.
async fn host(mode: Mode) -> Host {
    let seen = Arc::new(Mutex::new(Seen { mode, arrived: 0, stored: Vec::new(), clips: Vec::new(), refused: 0 }));
    async fn publish(State(seen): State<Arc<Mutex<Seen>>>, PathPart(channel): PathPart<String>, headers: HeaderMap, mut parts: Multipart) -> StatusCode {
        let (mut entry, mut clip) = (Vec::new(), Vec::new());
        while let Some(part) = parts.next_field().await.unwrap() {
            match part.name().unwrap_or_default() {
                "entry" => entry = part.bytes().await.unwrap().to_vec(),
                "clip" => {
                    assert_eq!((part.file_name(), part.content_type()), (Some("clip.m4a"), Some("audio/mp4")), "the clip is sent as a file");
                    clip = part.bytes().await.unwrap().to_vec();
                }
                other => panic!("an unexpected part `{other}`"),
            }
        }
        let mode = {
            let mut seen = seen.lock().unwrap();
            seen.arrived += 1;
            seen.mode
        };
        match mode {
            Mode::Fails => return StatusCode::INTERNAL_SERVER_ERROR,
            Mode::NeverAnswers => {
                tokio::time::sleep(Duration::from_secs(600)).await;
                return StatusCode::OK;
            }
            Mode::Accepts | Mode::LosesItsAnswer => {}
        }
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        let sent_ms: u64 = header("x-squawk-time").parse().unwrap_or(0);
        let signed = Key::from_hex(KEY).unwrap().sign(sent_ms, &entry, &clip);
        let mut seen = seen.lock().unwrap();
        if channel != "example" || header("x-squawk-signature") != signed {
            seen.refused += 1;
            return StatusCode::UNAUTHORIZED;
        }
        let entry: Value = serde_json::from_slice(&entry).unwrap();
        if !seen.stored.iter().any(|e| e["id"] == entry["id"]) {
            seen.stored.push(entry);
            seen.clips.push(clip.len());
        }
        if mode == Mode::LosesItsAnswer { StatusCode::BAD_GATEWAY } else { StatusCode::OK }
    }
    let app = Router::new().route("/c/{channel}/publish", post(publish)).with_state(seen.clone());
    Host { url: serve(app).await, seen }
}

struct Service {
    app: App,
    clock: Arc<AtomicU64>,
    data: PathBuf,
}

/// Start the service over `data` with the given arguments added, and its
/// publisher with short pauses.
fn start_in(data: &Path, voice_url: &str, extra: &[&str]) -> Service {
    std::fs::create_dir_all(data).unwrap();
    let model_dir = data.join("voice-model");
    std::fs::create_dir_all(&model_dir).unwrap();
    let mut args: Vec<String> = ["--data", data.to_str().unwrap(), "--voice-url", voice_url, "--voice-model", model_dir.to_str().unwrap(), "--voice-timeout-s", "1"]
        .map(String::from)
        .to_vec();
    args.extend(["--converter".to_string(), converter(data)]);
    args.extend(extra.iter().map(|s| s.to_string()));
    let config = Config::from_args(args).unwrap();
    let clock = Arc::new(AtomicU64::new(NOW));
    let time = clock.clone();
    let app = App::new(Store::open(data).unwrap(), TOKEN.into(), &config).with_clock(move || time.load(Ordering::SeqCst));
    app.publish_pausing(vec![Duration::from_millis(20)]);
    Service { app, clock, data: data.to_path_buf() }
}

/// The key in a file, and the arguments that turn publishing on.
fn key_file(dir: &Path) -> String {
    let path = dir.join("public_key");
    std::fs::write(&path, format!("{KEY}\n")).unwrap();
    path.to_str().unwrap().to_string()
}

fn on<'a>(host: &'a Host, key_file: &'a str) -> [&'a str; 6] {
    ["--public-url", &host.url, "--public-channel", "example", "--public-key-file", key_file]
}

impl Service {
    /// Stop, as the process stopping does: the publisher goes with it.
    fn stop(self) {
        self.app.stop_publishing();
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, Value) {
        let response = router(self.app.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Offer a message and wait for its entry.
    async fn take(&self, body: &Value) -> Entry {
        let before = self.app.store().all().len();
        let request = Request::post("/messages")
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let (status, _) = self.send(request).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let started = Instant::now();
        loop {
            let got = self.app.store().all();
            if got.len() > before {
                return got.last().unwrap().clone();
            }
            assert!(started.elapsed() < Duration::from_secs(20), "the entry never appeared");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn publishing(&self) -> Value {
        let (status, health) = self.send(Request::get("/health").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        health["publishing"].clone()
    }
}

/// Wait until `done` holds.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(10), "never: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Wait until health's publishing section satisfies `done`.
async fn until_publishing(s: &Service, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let started = Instant::now();
    loop {
        let publishing = s.publishing().await;
        if done(&publishing) {
            return publishing;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "never: {what}: {publishing}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The `n`th market update of invented prices. Each moves the one market a
/// further two percent, so each says something new and is spoken.
fn update(n: u32) -> Value {
    let text = format!("Markets, 14:30\nlast 24h% H% L%\nBTC 100.5 -{}.00 -0.1 +0.1", 5 + 2 * n);
    json!({"id": format!("m-{n}"), "kind": "market_update", "topic": "markets", "time_ms": NOW, "text": text})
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

fn entry(kind: Kind) -> Entry {
    Entry {
        seq: 7,
        id: "private-7".into(),
        topic: kind.topic(),
        kind,
        time_ms: NOW,
        taken_ms: NOW,
        text: "Markets, 14:30\nlast 24h% H% L%\nBTC 100.5 -5.00 -0.1 +0.1".into(),
        script: "Bitcoin is down five percent.".into(),
        wording: Wording::Phrases,
        speak: true,
        clip: Some(Clip { ms: 1000, bytes: 48_044 }),
        clip_error: None,
    }
}

fn public(args: &[&str]) -> Public {
    let mut all = vec!["--data", "/d"];
    all.extend(args);
    Config::from_args(all.into_iter().map(String::from)).unwrap().public
}

// ------------------------------------------------------ 2.1 configuration

#[test]
fn with_no_public_arguments_publishing_is_off() {
    assert_eq!(public(&[]), Public::Off);
}

#[test]
fn the_public_arguments_are_read() {
    let Public::On(p) = public(&["--public-url", "https://squawk.example/", "--public-channel", "example", "--public-key-file", "/k"]) else { panic!("on") };
    assert_eq!((p.url.as_str(), p.channel.as_str(), p.key_file.as_str(), p.dry_run), ("https://squawk.example", "example", "/k", false));
    assert_eq!(p.kinds, DEFAULT_KINDS.to_vec(), "the market update and the price move unless told otherwise");
    let Public::On(p) =
        public(&["--public-url", "https://squawk.example", "--public-channel", "example", "--public-key-file", "/k", "--public-kinds", "price_move", "--public-dry-run", "on"])
    else {
        panic!("on")
    };
    assert_eq!((p.kinds, p.dry_run), (vec![Kind::PriceMove], true));
}

#[test]
fn an_incomplete_public_configuration_is_refused_and_the_service_still_starts() {
    for (args, names) in [
        (vec!["--public-channel", "example"], "--public-url"),
        (vec!["--public-url", "https://squawk.example", "--public-key-file", "/k"], "--public-channel"),
        (vec!["--public-url", "https://squawk.example", "--public-channel", "example"], "--public-key-file"),
        (vec!["--public-url", "squawk.example", "--public-channel", "example", "--public-key-file", "/k"], "--public-url"),
        (vec!["--public-url", "https://squawk.example", "--public-channel", "Ex ample", "--public-key-file", "/k"], "--public-channel"),
        (vec!["--public-url", "https://squawk.example", "--public-channel", "example", "--public-key-file", "/k", "--public-dry-run", "yes"], "--public-dry-run"),
    ] {
        match public(&args) {
            Public::Refused(why) => assert!(why.contains(names), "{why}"),
            other => panic!("{args:?} gave {other:?}"),
        }
    }
}

#[tokio::test]
async fn with_publishing_off_nothing_is_sent_and_health_says_off() {
    let dir = tempfile::tempdir().unwrap();
    let s = start_in(dir.path(), &voice().await, &[]);
    let taken = s.take(&update(1)).await;
    assert!(taken.speak && taken.clip.is_some());
    assert_eq!(s.publishing().await, json!({"state": "off"}));
    assert!(!dir.path().join("public.json").exists(), "no publishing state is kept");
}

#[tokio::test]
async fn a_missing_key_leaves_the_service_running_and_publishing_not_ready() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("no-such-key");
    let s = start_in(dir.path(), &voice().await, &on(&h, missing.to_str().unwrap()));
    let taken = s.take(&update(1)).await;
    assert!(taken.clip.is_some(), "the private feed is served as usual");
    let publishing = until_publishing(&s, "not ready, one waiting", |p| p["state"] == "not_ready" && p["waiting"] == 1).await;
    assert!(publishing["why"].as_str().unwrap().contains("no-such-key"), "the key file is named: {publishing}");
    assert_eq!((publishing["waiting"].as_u64(), h.arrived()), (Some(1), 0), "it waits, and nothing is sent");
}

#[tokio::test]
async fn a_key_that_is_not_a_key_is_named_and_never_shown() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("public_key");
    std::fs::write(&path, "not-a-key-but-secret").unwrap();
    let s = start_in(dir.path(), &voice().await, &on(&h, path.to_str().unwrap()));
    let publishing = until_publishing(&s, "not ready", |p| p["state"] == "not_ready").await;
    let why = publishing["why"].as_str().unwrap();
    assert!(why.contains("public_key") && !why.contains("not-a-key-but-secret"), "{why}");
}

#[tokio::test]
async fn the_key_is_in_neither_the_configuration_nor_health() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let config = Config::from_args(["--data", "/d"].into_iter().chain(on(&h, &key)).map(String::from)).unwrap();
    assert!(!format!("{config:?}").contains(KEY));
    assert_eq!(format!("{:?}", Key::from_hex(KEY).unwrap()), "Key(..)");
    let s = start_in(dir.path(), &voice().await, &on(&h, &key));
    s.take(&update(1)).await;
    until("published", || h.stored().len() == 1).await;
    let (_, health) = s.send(Request::get("/health").body(Body::empty()).unwrap()).await;
    assert!(!health.to_string().contains(KEY));
}

// ---------------------------------------------------------- 2.2 allowlist

#[test]
fn a_kind_of_another_topic_cannot_be_allowed() {
    let base = ["--public-url", "https://squawk.example", "--public-channel", "example", "--public-key-file", "/k", "--public-kinds"];
    for (kind, topic) in [("stop_loss", "risk"), ("level", "risk"), ("pnl_summary", "book"), ("digest", "book"), ("host_status", "ops"), ("algo_trade", "algos")] {
        let list = format!("market_update,{kind}");
        let mut args = base.to_vec();
        args.push(&list);
        match public(&args) {
            Public::Refused(why) => assert!(why.contains(kind) && why.contains(topic), "{why}"),
            other => panic!("{kind} gave {other:?}"),
        }
    }
    let mut args = base.to_vec();
    args.push("market_update,funding");
    assert!(matches!(public(&args), Public::Refused(why) if why.contains("funding")), "a name that is no kind");
}

#[test]
fn every_kind_that_can_be_allowed_belongs_to_markets() {
    let base = ["--public-url", "https://squawk.example", "--public-channel", "example", "--public-key-file", "/k", "--public-kinds"];
    for kind in ALL_KINDS {
        let name = json!(kind).as_str().unwrap().to_string();
        let mut args = base.to_vec();
        args.push(&name);
        assert_eq!(matches!(public(&args), Public::On(_)), kind.topic() == Topic::Markets, "{name}");
    }
}

#[tokio::test]
async fn a_refused_allowlist_publishes_nothing_and_health_names_the_kind() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let mut args = on(&h, &key).to_vec();
    args.extend(["--public-kinds", "market_update,pnl_summary"]);
    let s = start_in(dir.path(), &voice().await, &args);
    assert!(s.take(&update(1)).await.clip.is_some(), "the private feed is served as usual");
    let publishing = s.publishing().await;
    assert_eq!(publishing["state"], "not_ready");
    assert!(publishing["why"].as_str().unwrap().contains("pnl_summary"), "{publishing}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.arrived(), 0);
}

// ------------------------------------------------------- 2.3 public entry

#[test]
fn a_public_entry_holds_the_script_and_the_clip_and_nothing_private() {
    let key = Key::from_hex(KEY).unwrap();
    let private = entry(Kind::MarketUpdate);
    let public = PublicEntry::of(&private, 41, &key).unwrap();
    let doc = serde_json::to_value(&public).unwrap();
    let mut fields: Vec<&str> = doc.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(fields, ["clip", "id", "kind", "script", "seq", "time_ms", "topic"]);
    assert_eq!(doc["clip"], json!({"ms": 1000, "bytes": 48_044}));
    assert_eq!((doc["seq"].as_u64(), doc["script"].as_str(), doc["topic"].as_str(), doc["kind"].as_str()), (Some(41), Some("Bitcoin is down five percent."), Some("markets"), Some("market_update")));
    let written = doc.to_string();
    assert!(!written.contains("24h%") && !written.contains("Markets, 14:30"), "the message's text is not sent");
    assert!(!written.contains("private-7") && !written.contains("\"seq\":7"), "nor the private identifier or number");
}

#[test]
fn the_public_identifier_is_stable_and_depends_on_the_key() {
    let (key, other) = (Key::from_hex(KEY).unwrap(), Key::from_hex(OTHER_KEY).unwrap());
    let id = key.public_id("private-7");
    assert_eq!(id, key.public_id("private-7"));
    assert_eq!(id.len(), 32);
    assert_ne!(id, other.public_id("private-7"));
    assert_ne!(id, key.public_id("private-8"));
    assert!(Key::from_hex("short").is_none() && Key::from_hex(&"g".repeat(64)).is_none());
}

#[test]
fn an_upload_is_signed_as_the_public_host_checks_it() {
    // The same figures are checked in the public host's tests: the two must
    // agree.
    let key = Key::from_hex(KEY).unwrap();
    assert_eq!(key.sign(1_700_000_000_000, br#"{"a":1}"#, b"clip"), "fe495bf6cd7ac1f116f92f5347fcae40f9b0fd6fa49618d52957d74245c163d9");
    assert_eq!(key.public_id("private-7"), "7f5203d755c2ff69699e16f30a3e0f3c");
}

#[test]
fn an_entry_with_no_clip_has_no_public_form() {
    let mut private = entry(Kind::PriceMove);
    private.clip = None;
    assert_eq!(PublicEntry::of(&private, 1, &Key::from_hex(KEY).unwrap()), None);
}

// ---------------------------------------------------------- 2.4 selection

#[test]
fn of_every_kind_only_the_market_update_and_the_price_move_are_chosen() {
    let chosen: Vec<Kind> = ALL_KINDS.into_iter().filter(|k| selected(&entry(*k), &DEFAULT_KINDS)).collect();
    assert_eq!(chosen, [Kind::MarketUpdate, Kind::PriceMove]);
    // Allowing every kind there is still chooses only those of markets.
    let chosen: Vec<Kind> = ALL_KINDS.into_iter().filter(|k| selected(&entry(*k), &ALL_KINDS)).collect();
    assert_eq!(chosen, [Kind::MarketUpdate, Kind::PriceMove]);
}

#[test]
fn an_entry_filed_under_another_topic_or_unspoken_or_clipless_is_not_chosen() {
    let mut filed_elsewhere = entry(Kind::MarketUpdate);
    filed_elsewhere.topic = Topic::Risk;
    let mut wrongly_filed = entry(Kind::StopLoss);
    wrongly_filed.topic = Topic::Markets;
    let mut unspoken = entry(Kind::MarketUpdate);
    unspoken.speak = false;
    let mut clipless = entry(Kind::PriceMove);
    clipless.clip = None;
    for (e, what) in [(filed_elsewhere, "a market kind under risk"), (wrongly_filed, "a risk kind under markets"), (unspoken, "unspoken"), (clipless, "no clip")] {
        assert!(!selected(&e, &DEFAULT_KINDS), "{what}");
    }
    assert!(!selected(&entry(Kind::PriceMove), &[Kind::MarketUpdate]), "a kind the allowlist leaves out");
}

#[tokio::test]
async fn a_market_update_is_published_and_a_stop_loss_is_not() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let s = start_in(dir.path(), &voice().await, &on(&h, &key));
    s.take(&stop_loss("sl-1")).await;
    let private = s.take(&update(1)).await;
    s.take(&stop_loss("sl-2")).await;
    until("published", || h.stored().len() == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stored = h.stored();
    assert_eq!(stored.len(), 1, "the stop-losses are not sent");
    assert_eq!((stored[0]["kind"].as_str(), stored[0]["script"].as_str()), (Some("market_update"), Some(private.script.as_str())));
    assert_eq!(h.seen.lock().unwrap().clips[0] as u64, private.clip.unwrap().bytes, "the clip itself is sent");
    assert_eq!(h.seen.lock().unwrap().refused, 0, "the signature and channel are the host's");
    assert!(!stored[0].to_string().contains("24h%"), "the table is not sent");
}

#[tokio::test]
async fn an_unspoken_update_is_not_published() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let s = start_in(dir.path(), &voice().await, &on(&h, &key));
    s.take(&update(1)).await;
    let mut same = update(1);
    same["id"] = json!("m-again");
    assert!(!s.take(&same).await.speak);
    s.take(&update(2)).await;
    until("published", || h.stored().len() == 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.stored().len(), 2);
}

// ----------------------------------------------- 2.5 numbers and restarts

#[tokio::test]
async fn public_numbers_rise_by_one_whatever_is_recorded_privately() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let s = start_in(dir.path(), &voice().await, &on(&h, &key));
    let first = s.take(&update(1)).await;
    for n in 0..9 {
        s.take(&stop_loss(&format!("sl-{n}"))).await;
    }
    let second = s.take(&update(2)).await;
    until("published", || h.stored().len() == 2).await;
    let stored = h.stored();
    assert_eq!((stored[0]["seq"].as_u64(), stored[1]["seq"].as_u64()), (Some(1), Some(2)));
    assert_eq!(second.seq - first.seq, 10, "ten private numbers apart");
    assert_ne!(stored[0]["id"], stored[1]["id"]);
    assert!(!stored.iter().any(|e| e["id"] == json!("m-1") || e["id"] == json!("m-2")), "not the private identifiers");
}

#[tokio::test]
async fn a_restart_neither_republishes_nor_skips_and_numbers_continue() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let v = voice().await;
    let s = start_in(dir.path(), &v, &on(&h, &key));
    s.take(&update(1)).await;
    until("published", || h.stored().len() == 1).await;
    // One is recorded while the host is down, and the service stops.
    h.set(Mode::Fails);
    s.take(&update(2)).await;
    until_publishing(&s, "one waiting", |p| p["waiting"] == 1 && p["state"] == "not_ready").await;
    s.stop();
    h.set(Mode::Accepts);
    let s = start_in(dir.path(), &v, &on(&h, &key));
    until("published after the restart", || h.stored().len() == 2).await;
    s.take(&update(3)).await;
    until("published", || h.stored().len() == 3).await;
    let seqs: Vec<u64> = h.stored().iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, [1, 2, 3]);
    assert!(s.data.join("public.json").exists());
}

#[tokio::test]
async fn what_was_spoken_before_publishing_was_turned_on_is_not_sent() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let v = voice().await;
    let s = start_in(dir.path(), &v, &[]);
    s.take(&update(1)).await;
    s.stop();
    let s = start_in(dir.path(), &v, &on(&h, &key));
    s.take(&update(2)).await;
    until("published", || h.stored().len() == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.stored().len(), 1);
    assert_eq!(h.stored()[0]["seq"], 1);
}

// ------------------------------------------------- 2.6 upload and retries

#[tokio::test]
async fn after_a_brief_outage_what_waited_is_published_once_and_in_order() {
    let h = host(Mode::Fails).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let s = start_in(dir.path(), &voice().await, &on(&h, &key));
    let scripts: Vec<String> = [s.take(&update(1)).await, s.take(&update(2)).await, s.take(&update(3)).await].into_iter().map(|e| e.script).collect();
    until("tried", || h.arrived() >= 3).await;
    assert!(h.stored().is_empty());
    h.set(Mode::Accepts);
    until("published", || h.stored().len() == 3).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stored = h.stored();
    assert_eq!(stored.len(), 3, "once each");
    assert_eq!(stored.iter().map(|e| e["script"].as_str().unwrap().to_string()).collect::<Vec<_>>(), scripts, "in order");
    assert_eq!(stored.iter().map(|e| e["seq"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3]);
    until_publishing(&s, "ready again", |p| p["state"] == "ready" && p["waiting"] == 0).await;
}

#[tokio::test]
async fn what_waited_is_published_in_order_of_the_messages_times() {
    let h = host(Mode::Fails).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let s = start_in(dir.path(), &voice().await, &on(&h, &key));
    let later = s.take(&update(1)).await;
    // Recorded second, though its message is the earlier one.
    let mut earlier = update(2);
    earlier["time_ms"] = json!(NOW - 60_000);
    let earlier = s.take(&earlier).await;
    until_publishing(&s, "two waiting", |p| p["waiting"] == 2).await;
    h.set(Mode::Accepts);
    until("published", || h.stored().len() == 2).await;
    let scripts: Vec<String> = h.stored().iter().map(|e| e["script"].as_str().unwrap().to_string()).collect();
    assert_eq!(scripts, [earlier.script, later.script]);
}

#[test]
fn a_preview_lists_what_would_be_published_and_touches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("entries.jsonl");
    let mut second = entry(Kind::PriceMove);
    (second.seq, second.id, second.script) = (9, "private-9".into(), "Ether moved three percent.".into());
    let lines: Vec<String> = [entry(Kind::MarketUpdate), entry(Kind::StopLoss), second, entry(Kind::PnlSummary)].iter().map(|e| serde_json::to_string(e).unwrap()).collect();
    std::fs::write(&file, lines.join("\n") + "\n").unwrap();
    let before = std::fs::read(&file).unwrap();
    let would = galata_voice::publish::preview(&file, &DEFAULT_KINDS).unwrap();
    assert_eq!(would.iter().map(|e| (e.seq, e.kind)).collect::<Vec<_>>(), [(1, Kind::MarketUpdate), (2, Kind::PriceMove)]);
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "nothing is created beside it");
}

#[tokio::test]
async fn after_a_long_outage_what_waited_over_an_hour_is_dropped_and_counted() {
    let h = host(Mode::Fails).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let s = start_in(dir.path(), &voice().await, &on(&h, &key));
    s.take(&update(1)).await;
    s.take(&update(2)).await;
    until_publishing(&s, "two waiting", |p| p["waiting"] == 2).await;
    s.clock.store(NOW + 3 * HOUR, Ordering::SeqCst);
    until_publishing(&s, "both dropped", |p| p["waiting"] == 0 && p["dropped_today"] == 2).await;
    h.set(Mode::Accepts);
    // A new one, of the new moment, is published under the next number:
    // a dropped entry leaves no gap.
    let mut fresh = update(3);
    fresh["time_ms"] = json!(NOW + 3 * HOUR);
    s.take(&fresh).await;
    until("published", || h.stored().len() == 1).await;
    assert_eq!(h.stored()[0]["seq"], 1);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.stored().len(), 1, "the dropped ones are never sent");
}

#[tokio::test]
async fn an_upload_whose_answer_was_lost_makes_one_public_entry() {
    let h = host(Mode::LosesItsAnswer).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let s = start_in(dir.path(), &voice().await, &on(&h, &key));
    s.take(&update(1)).await;
    until("sent twice", || h.arrived() >= 2).await;
    h.set(Mode::Accepts);
    until_publishing(&s, "accepted", |p| p["waiting"] == 0 && p["state"] == "ready").await;
    s.take(&update(2)).await;
    until("published", || h.stored().len() == 2).await;
    let seqs: Vec<u64> = h.stored().iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, [1, 2], "one entry for the repeated message, and the next number follows");
}

#[tokio::test]
async fn a_public_host_that_never_answers_costs_the_private_feed_nothing() {
    let h = host(Mode::NeverAnswers).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let s = start_in(dir.path(), &voice().await, &on(&h, &key));
    let started = Instant::now();
    let first = s.take(&update(1)).await;
    until("the upload is hanging", || h.arrived() == 1).await;
    let second = s.take(&update(2)).await;
    let third = s.take(&stop_loss("sl-1")).await;
    assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
    assert!(first.clip.is_some() && second.clip.is_some() && third.clip.is_some());
    let feed = Request::get("/feed?after=0").header(header::AUTHORIZATION, format!("Bearer {TOKEN}")).body(Body::empty()).unwrap();
    let (status, feed) = s.send(feed).await;
    assert_eq!((status, feed["entries"].as_array().unwrap().len()), (StatusCode::OK, 3));
}

#[tokio::test]
async fn an_upload_signed_with_another_key_is_refused_by_the_host_and_waits() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("public_key");
    std::fs::write(&path, OTHER_KEY).unwrap();
    let s = start_in(dir.path(), &voice().await, &on(&h, path.to_str().unwrap()));
    s.take(&update(1)).await;
    let publishing = until_publishing(&s, "refused", |p| p["state"] == "not_ready" && p["waiting"] == 1).await;
    assert!(publishing["why"].as_str().unwrap().contains("401"), "{publishing}");
    assert!(h.stored().is_empty());
}

// ------------------------------------------------------------- 2.7 health

#[tokio::test]
async fn health_reports_publishing_and_reveals_no_script() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let s = start_in(dir.path(), &voice().await, &on(&h, &key));
    let ready = until_publishing(&s, "ready", |p| p["state"] == "ready").await;
    assert_eq!((ready["waiting"].as_u64(), ready["dropped_today"].as_u64(), &ready["last_published_ms"]), (Some(0), Some(0), &Value::Null));
    let taken = s.take(&update(1)).await;
    let published = until_publishing(&s, "published", |p| p["last_published_ms"] == NOW).await;
    assert_eq!((published["state"].as_str(), published["channel"].as_str(), published["dry_run"].as_bool()), (Some("ready"), Some("example"), Some(false)));
    h.set(Mode::Fails);
    s.take(&update(2)).await;
    s.take(&update(3)).await;
    let down = until_publishing(&s, "two waiting", |p| p["state"] == "not_ready" && p["waiting"] == 2).await;
    assert!(down["why"].as_str().unwrap().contains("500"), "{down}");
    let (_, health) = s.send(Request::get("/health").body(Body::empty()).unwrap()).await;
    assert!(!health.to_string().contains(&taken.script), "no script in health");
}

// ----------------------------------------------- 2.8 dry run, and turning off

#[tokio::test]
async fn a_dry_run_sends_nothing_and_leaves_the_real_numbering_alone() {
    let h = host(Mode::Accepts).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let v = voice().await;
    let mut dry = on(&h, &key).to_vec();
    dry.extend(["--public-dry-run", "on"]);
    let s = start_in(dir.path(), &v, &dry);
    s.take(&update(1)).await;
    let publishing = until_publishing(&s, "examined", |p| p["last_published_ms"] == NOW).await;
    assert_eq!((publishing["dry_run"].as_bool(), publishing["state"].as_str(), h.arrived()), (Some(true), Some("ready"), 0));
    assert!(!s.data.join("public.json").exists(), "the dry run keeps its own state");
    s.stop();
    let s = start_in(dir.path(), &v, &on(&h, &key));
    s.take(&update(2)).await;
    until("published", || h.stored().len() == 1).await;
    assert_eq!(h.stored()[0]["seq"], 1);
}

#[tokio::test]
async fn with_publishing_removed_what_waited_is_not_sent() {
    let h = host(Mode::Fails).await;
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let v = voice().await;
    let s = start_in(dir.path(), &v, &on(&h, &key));
    s.take(&update(1)).await;
    until_publishing(&s, "one waiting", |p| p["waiting"] == 1).await;
    until("tried", || h.arrived() >= 1).await;
    s.stop();
    // An upload already on its way when the service stopped may still land.
    tokio::time::sleep(Duration::from_millis(100)).await;
    h.set(Mode::Accepts);
    let before = h.arrived();
    let s = start_in(dir.path(), &v, &[]);
    s.take(&update(2)).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!((h.arrived(), s.publishing().await), (before, json!({"state": "off"})));
}

// ------------------------------------------------ against the real host

/// Publish to a public host that is really running, and read it back.
/// Start one from galata-squawk's `worker/` with the invented key above:
///
/// ```sh
/// npx wrangler dev --port 8799 --var CHANNEL_KEY_EXAMPLE:<KEY>
/// SQUAWK_TEST_HOST=http://127.0.0.1:8799 cargo test -p galata-voice --test publish -- --ignored
/// ```
#[tokio::test]
#[ignore = "needs a running public host named by SQUAWK_TEST_HOST"]
async fn the_real_public_host_stores_what_is_published() {
    use std::os::unix::fs::PermissionsExt;
    let url = std::env::var("SQUAWK_TEST_HOST").expect("SQUAWK_TEST_HOST");
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    // A converter whose output has the form of an .m4a file, which the
    // host insists on.
    let m4a = dir.path().join("m4a.sh");
    std::fs::write(&m4a, "#!/bin/sh\nprintf '\\000\\000\\000\\030ftypM4A ' > \"$8\"\ncat \"$7\" >> \"$8\"\n").unwrap();
    std::fs::set_permissions(&m4a, std::fs::Permissions::from_mode(0o755)).unwrap();
    let args = ["--public-url", &url, "--public-channel", "example", "--public-key-file", &key, "--converter", m4a.to_str().unwrap()];
    let s = start_in(&dir.path().join("data"), &voice().await, &args);
    // The host's clock is the real one, and so must the upload's be.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    s.clock.store(now, Ordering::SeqCst);
    let mut first = update(1);
    (first["id"], first["time_ms"]) = (json!(format!("real-{now}-1")), json!(now));
    let mut second = update(2);
    (second["id"], second["time_ms"]) = (json!(format!("real-{now}-2")), json!(now));
    let taken = [s.take(&first).await, s.take(&second).await];
    let publishing = until_publishing(&s, "both published", |p| p["waiting"] == 0 && p["state"] == "ready" && p["last_published_ms"] == now).await;
    assert_eq!(publishing["dropped_today"], 0);

    let http = reqwest::Client::new();
    let feed: Value = http.get(format!("{url}/c/example/feed")).send().await.unwrap().json().await.unwrap();
    let listed: Vec<&Value> = feed["entries"].as_array().unwrap().iter().rev().take(2).rev().collect();
    for (listed, taken) in listed.iter().zip(&taken) {
        assert_eq!(listed["script"].as_str(), Some(taken.script.as_str()));
        assert_eq!(listed["clip"]["bytes"].as_u64(), Some(taken.clip.unwrap().bytes));
        let clip = http.get(format!("{url}{}", listed["clip"]["url"].as_str().unwrap())).send().await.unwrap();
        assert_eq!(clip.status(), 200);
        assert_eq!(clip.bytes().await.unwrap().to_vec(), std::fs::read(s.app.store().clip_path(taken.seq)).unwrap(), "the clip read back is the clip kept");
    }
    assert_eq!(listed[1]["seq"].as_u64().unwrap(), listed[0]["seq"].as_u64().unwrap() + 1);
}
