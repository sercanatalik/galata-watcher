//! galata-voice: take in the messages the watcher sends, turn each into a
//! spoken script and a clip, and serve them to be heard.
//!
//! | Request               | Token | Answers                                             |
//! |-----------------------|-------|-----------------------------------------------------|
//! | `GET /health`         | no    | the service's state; nothing about any message      |
//! | `POST /messages`      | yes   | 202 once a message is taken in                      |
//! | `GET /feed?after=N`   | yes   | the entries after N, in order; `&topics=risk,ops`   |
//! | `GET /topics`         | yes   | the topics served                                   |
//! | `GET /clips/{seq}`    | yes   | an entry's clip, AAC in an `.m4a` file              |
//! | `GET /settings`       | yes   | how many movers a market update names               |
//! | `PUT /settings`       | yes   | set it: `{"movers": 3}` or `5`                      |
//!
//! Started with a public host, it also publishes the spoken market clips
//! there: see [`publish`].

pub mod alerts;
pub mod algos;
pub mod check;
pub mod digest;
pub mod markets;
pub mod model;
pub mod pnl;
pub mod publish;
pub mod render;
pub mod say;
pub mod script;
pub mod store;
pub mod summary;
pub mod words;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as PathPart, Query, Request, State as Extract};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use galata_watcher::alert::{Alert, Kind, Topic};
use galata_watcher::files;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::ModelConfig;
use crate::publish::{Public, Publisher};
use crate::render::{VoiceConfig, VoiceState};
use crate::script::Scripter;
use crate::store::{Draft, Entry, Store};

/// Entries and clips are kept this long.
pub const KEEP_MS: u64 = 24 * 60 * 60 * 1000;
/// The clips together are kept under this size.
pub const CLIPS_CAP_BYTES: u64 = 500 * 1024 * 1024;
/// The most entries one read of the feed returns.
pub const FEED_LIMIT: usize = 500;

/// What the service is started with.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// The address and port to listen on.
    pub bind: String,
    /// Where entries and clips are kept.
    pub data: String,
    /// The file holding the token a client must present.
    pub token_file: String,
    /// The deployment's own names, phrases and model words, where it has
    /// any.
    pub words: Option<String>,
    pub voice: VoiceConfig,
    /// The language model, where one words the summaries.
    pub model: Option<ModelConfig>,
    /// Whether and where the market clips are published. Off unless asked.
    pub public: Public,
}

impl Config {
    pub const USAGE: &str = "usage: galata-voice --data DIR [--bind ADDR:PORT] [--token-file PATH] [--words DIR]\n\
        \x20      [--voice-url URL] [--voice-model DIR] [--voice NAME] [--voice-timeout-s N] [--converter PROGRAM]\n\
        \x20      [--model-url URL] [--model-name NAME] [--model-timeout-s N] [--model-kinds market_update,pnl_summary,digest|none]\n\
        \x20      [--public-url URL --public-channel NAME --public-key-file PATH] [--public-kinds market_update,price_move] [--public-dry-run on|off]";

    /// Read the configuration from the command line's arguments.
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut given: HashMap<&'static str, String> = HashMap::new();
        const NAMES: [&str; 18] = [
            "--data", "--bind", "--token-file", "--words", "--voice-url", "--voice-model", "--voice", "--voice-timeout-s", "--converter", "--model-url",
            "--model-name", "--model-timeout-s", "--model-kinds", "--public-url", "--public-channel", "--public-key-file", "--public-kinds", "--public-dry-run",
        ];
        let mut it = args.into_iter();
        while let Some(a) = it.next() {
            if a == "--help" || a == "-h" {
                return Err(Self::USAGE.into());
            }
            let name = NAMES.iter().find(|n| **n == a).ok_or_else(|| format!("unknown argument `{a}`"))?;
            given.insert(name, it.next().ok_or_else(|| format!("{a} needs a value"))?);
        }
        let or = |name: &str, default: &str| given.get(name).cloned().unwrap_or_else(|| default.to_string());
        let seconds = |name: &str, default: u64| -> Result<Duration, String> {
            match given.get(name) {
                Some(v) => v.parse::<u64>().ok().filter(|s| *s > 0).map(Duration::from_secs).ok_or_else(|| format!("{name} needs a whole number of seconds")),
                None => Ok(Duration::from_secs(default)),
            }
        };
        let model = match given.get("--model-url") {
            None => None,
            Some(url) => {
                let kinds = match given.get("--model-kinds").map(String::as_str) {
                    None => vec![Kind::MarketUpdate, Kind::PnlSummary, Kind::Digest],
                    Some("none") => Vec::new(),
                    Some(list) => list
                        .split(',')
                        .map(|k| match serde_json::from_value::<Kind>(json!(k.trim())) {
                            Ok(kind @ (Kind::MarketUpdate | Kind::PnlSummary | Kind::Digest)) => Ok(kind),
                            _ => Err(format!("--model-kinds: `{k}` is not market_update, pnl_summary or digest")),
                        })
                        .collect::<Result<_, _>>()?,
                };
                Some(ModelConfig { url: url.clone(), name: or("--model-name", "local/inkling-2-mini"), timeout: seconds("--model-timeout-s", 60)?, kinds })
            }
        };
        Ok(Config {
            bind: or("--bind", "127.0.0.1:8795"),
            data: given.get("--data").cloned().ok_or("--data is required")?,
            token_file: or("--token-file", "/run/secrets/voice_token"),
            words: given.get("--words").cloned(),
            voice: VoiceConfig {
                url: or("--voice-url", "http://127.0.0.1:8432"),
                model: or("--voice-model", "var/voice/models/Kokoro-82M-bf16"),
                voice: or("--voice", "bf_emma"),
                timeout: seconds("--voice-timeout-s", 8)?,
                converter: or("--converter", "afconvert"),
            },
            model,
            public: Public::from_given(|name| given.get(name).cloned()),
        })
    }
}

/// A message as the watcher offers it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    /// The message's identifier: an alert's own, or one the lane gives a
    /// message that has none. The same message always carries the same one.
    pub id: String,
    pub kind: Kind,
    pub topic: Topic,
    /// When the message's event happened, in milliseconds since 1970.
    pub time_ms: u64,
    /// The message as sent, in plain text.
    pub text: String,
    /// The alert's fields, where the message is an alert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert: Option<Alert>,
}

type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;
/// The publisher and the task it runs in, once started.
type Running = Arc<Mutex<Option<(Arc<Publisher>, tokio::task::AbortHandle)>>>;

#[derive(Clone)]
pub struct App {
    token: Arc<String>,
    store: Arc<Store>,
    scripter: Arc<Scripter>,
    voice: Arc<VoiceConfig>,
    http: reqwest::Client,
    clock: Clock,
    /// How many movers a market update names: three or five.
    movers: Arc<Mutex<usize>>,
    /// When a message was last taken in; 0 before the first.
    last_intake_ms: Arc<AtomicU64>,
    keep_ms: u64,
    cap_bytes: u64,
    /// One clip is rendered at a time, in the order asked: a burst then
    /// costs each clip its own render and no more, and a clip's limit counts
    /// from when its own render begins.
    rendering: Arc<tokio::sync::Mutex<()>>,
    /// Whether the voice is being warmed now.
    warming: Arc<std::sync::atomic::AtomicBool>,
    /// What the service was told about publishing.
    public: Arc<Public>,
    /// The publisher, once [`App::publish`] has started it.
    publisher: Running,
}

/// How long the voice model is given to load, on its first render.
const WARM_LIMIT: Duration = Duration::from_secs(30);
/// How long between tries to warm a voice server that does not answer.
const WARM_EVERY: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
struct Settings {
    movers: usize,
}

impl App {
    /// The service over a store, with the token a client must present.
    pub fn new(store: Store, token: String, config: &Config) -> Self {
        let settings: Option<Settings> = files::read_json(&store.dir().join("settings.json")).ok().flatten();
        let movers = settings.map(|s| s.movers).filter(|m| *m == 3 || *m == 5).unwrap_or(3);
        Self {
            token: Arc::new(token),
            scripter: Arc::new(Scripter::new(store.dir(), config.words.as_ref().map(PathBuf::from), config.model.clone())),
            store: Arc::new(store),
            voice: Arc::new(config.voice.clone()),
            http: reqwest::Client::new(),
            clock: Arc::new(|| SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)),
            movers: Arc::new(Mutex::new(movers)),
            last_intake_ms: Arc::new(AtomicU64::new(0)),
            keep_ms: KEEP_MS,
            cap_bytes: CLIPS_CAP_BYTES,
            rendering: Arc::new(tokio::sync::Mutex::new(())),
            warming: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            public: Arc::new(config.public.clone()),
            publisher: Arc::new(Mutex::new(None)),
        }
    }

    /// Start publishing the market clips, where the service was told to.
    /// Runs beside the service: nothing it does is waited on by a message.
    pub fn publish(&self) {
        self.publish_pausing(publish::PAUSES.to_vec());
    }

    /// As [`App::publish`], with other pauses between tries, for tests.
    pub fn publish_pausing(&self, pauses: Vec<Duration>) {
        let Public::On(config) = &*self.public else { return };
        let mut slot = self.publisher.lock().expect("lock");
        if slot.is_some() {
            return;
        }
        let publisher = Arc::new(Publisher::new(config.clone(), self.store.clone(), self.http.clone(), self.clock.clone()).with_pauses(pauses));
        let task = tokio::spawn(publisher.clone().run());
        *slot = Some((publisher, task.abort_handle()));
    }

    /// Stop publishing, as stopping the service does. What waits is kept.
    pub fn stop_publishing(&self) {
        if let Some((_, task)) = self.publisher.lock().expect("lock").take() {
            task.abort();
        }
    }

    /// With another clock, for tests that move time.
    pub fn with_clock(mut self, clock: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// With another size cap on the clips, for tests.
    pub fn with_cap(mut self, cap_bytes: u64) -> Self {
        self.cap_bytes = cap_bytes;
        self
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Remove what is no longer kept.
    pub fn tidy(&self) {
        let now = (self.clock)();
        if let Err(e) = self.store.tidy(now.saturating_sub(self.keep_ms), self.cap_bytes) {
            eprintln!("could not tidy the store: {e}");
        }
    }

    /// Load the voice model before a message needs it, in the background.
    ///
    /// The voice server loads its model on the first render it is asked
    /// for, which takes longer than a clip's limit (measured 2026-12-04: the
    /// first two alerts after a start were listed without a clip). So a
    /// word is rendered and thrown away at start, and again after a render
    /// fails, since the voice server may have been restarted.
    ///
    /// **Only the first try holds the others back**: a message that arrives
    /// while the model loads at start waits its turn behind it rather than
    /// failing. A voice server that hangs must not hold every message for
    /// the warming's long limit, so later tries render beside them.
    pub fn warm(&self) {
        self.warm_holding(true);
    }

    fn warm_holding(&self, first: bool) {
        if self.warming.swap(true, Ordering::SeqCst) {
            return;
        }
        let app = self.clone();
        tokio::spawn(async move {
            let patient = VoiceConfig { timeout: WARM_LIMIT, ..(*app.voice).clone() };
            let mut holding = first;
            loop {
                let out = app.store.scratch_clip();
                let warmed = if std::mem::take(&mut holding) {
                    let _turn = app.rendering.lock().await;
                    render::render(&app.http, &patient, "Ready.", &out).await
                } else {
                    render::render(&app.http, &patient, "Ready.", &out).await
                };
                let _ = tokio::fs::remove_file(&out).await;
                match warmed {
                    Ok(_) => break,
                    Err(_) => tokio::time::sleep(WARM_EVERY).await,
                }
            }
            app.warming.store(false, Ordering::SeqCst);
        });
    }

    /// Make an entry of a message that was taken in: its script, then its
    /// clip. Runs after the offer has been answered, so the watcher never
    /// waits on it.
    async fn work(&self, offer: Offer, taken_ms: u64) {
        let movers = *self.movers.lock().expect("lock");
        // Every random draw follows from the message and the moment.
        let seed = offer.id.bytes().fold(taken_ms ^ 0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3));
        let scripted = self.scripter.script(offer.kind, &offer.text, offer.alert.as_ref(), movers, seed).await;
        let (clip, clip_error) = if scripted.speak {
            let out = self.store.scratch_clip();
            let rendered = {
                let _turn = self.rendering.lock().await;
                render::render(&self.http, &self.voice, &scripted.text, &out).await
            };
            match rendered {
                Ok(clip) => (Some((clip, out)), None),
                Err(why) => {
                    self.warm_holding(false);
                    (None, Some(why))
                }
            }
        } else {
            (None, None)
        };
        let draft = Draft {
            id: offer.id.clone(),
            topic: offer.topic,
            kind: offer.kind,
            time_ms: offer.time_ms,
            taken_ms,
            text: offer.text,
            script: scripted.text,
            wording: scripted.wording,
            speak: scripted.speak,
            clip,
            clip_error,
        };
        if let Err(e) = self.store.append(draft) {
            eprintln!("could not record message {}: {e}", offer.id);
        }
        if let Some((publisher, _)) = &*self.publisher.lock().expect("lock") {
            publisher.wake();
        }
        self.tidy();
    }
}

pub fn router(app: App) -> Router {
    let guarded = Router::new()
        .route("/messages", post(post_message))
        .route("/feed", get(get_feed))
        .route("/topics", get(get_topics))
        .route("/clips/{seq}", get(get_clip))
        .route("/settings", get(get_settings).put(put_settings))
        .layer(middleware::from_fn_with_state(app.clone(), require_token));
    Router::new().route("/health", get(get_health)).merge(guarded).with_state(app)
}

/// Compare without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn require_token(Extract(app): Extract<App>, request: Request, next: Next) -> Response {
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if given.is_empty() || !same(given.as_bytes(), app.token.as_bytes()) {
        // Nothing about any message.
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

fn refused(why: impl std::fmt::Display) -> Response {
    (StatusCode::BAD_REQUEST, axum::Json(json!({"error": why.to_string()}))).into_response()
}

/// The start of the local day that `now_ms` falls in.
fn day_start_ms(now_ms: u64) -> u64 {
    let start = jiff::Timestamp::from_millisecond(now_ms as i64).ok().and_then(|t| t.to_zoned_datetime(jiff::tz::TimeZone::system()).start_of_day().ok());
    start.map_or(now_ms.saturating_sub(24 * 60 * 60 * 1000), |z| z.timestamp().as_millisecond().max(0) as u64)
}

async fn get_health(Extract(app): Extract<App>) -> Response {
    let last = app.last_intake_ms.load(Ordering::Relaxed);
    let voice = match render::state(&app.http, &app.voice).await {
        VoiceState::Ready => json!({"state": "ready", "voice": app.voice.voice}),
        VoiceState::Missing(path) => json!({"state": "missing", "voice": app.voice.voice, "missing": path}),
        VoiceState::NotAnswering => json!({"state": "not_answering", "voice": app.voice.voice}),
    };
    let language = match app.scripter.model() {
        None => json!({"state": "off"}),
        Some(m) if m.kinds.is_empty() => json!({"state": "off"}),
        Some(m) => {
            let asked = app.http.get(format!("{}/v1/models", m.url.trim_end_matches('/'))).timeout(Duration::from_millis(800)).send().await;
            let ready = asked.is_ok_and(|r| r.status().is_success());
            json!({"state": if ready { "ready" } else { "not_ready" }, "model": m.name})
        }
    };
    let today = day_start_ms((app.clock)());
    let publisher = app.publisher.lock().expect("lock").as_ref().map(|(publisher, _)| publisher.clone());
    // The state and the counts only: no script, no figure, and never the key.
    let publishing = match (&*app.public, publisher) {
        (Public::Off, _) => json!({"state": "off"}),
        (Public::Refused(why), _) => json!({"state": "not_ready", "why": why}),
        (Public::On(_), None) => json!({"state": "not_ready", "why": "not started"}),
        (Public::On(config), Some(publisher)) => {
            let status = publisher.status();
            json!({
                "state": if status.not_ready.is_none() { "ready" } else { "not_ready" },
                "why": status.not_ready,
                "channel": config.channel,
                "dry_run": status.dry_run,
                "last_published_ms": status.last_published_ms,
                "waiting": status.waiting,
                "dropped_today": status.dropped_ms.iter().filter(|at| **at >= today).count(),
            })
        }
    };
    let counts = app.store.counts(today);
    axum::Json(json!({
        "taking_in": true,
        "last_intake_ms": if last == 0 { None } else { Some(last) },
        "voice_model": voice,
        "language_model": language,
        "publishing": publishing,
        "today": {
            "unrecognised": counts.unrecognised,
            "failed_renders": counts.failed_renders,
            "fallbacks": counts.fallbacks,
        },
    }))
    .into_response()
}

async fn post_message(Extract(app): Extract<App>, body: Result<axum::Json<Offer>, JsonRejection>) -> Response {
    let offer = match body {
        Ok(axum::Json(offer)) => offer,
        Err(e) => return refused(e.body_text()),
    };
    if offer.id.trim().is_empty() {
        return refused("a message needs an id");
    }
    if offer.text.trim().is_empty() {
        return refused("a message needs its text");
    }
    let taken_ms = (app.clock)();
    app.last_intake_ms.store(taken_ms, Ordering::Relaxed);
    if !app.store.claim(&offer.id) {
        // Taken in before: accepted, and nothing more is made of it.
        return (StatusCode::ACCEPTED, axum::Json(json!({"taken": false}))).into_response();
    }
    let worker = app.clone();
    tokio::spawn(async move { worker.work(offer, taken_ms).await });
    (StatusCode::ACCEPTED, axum::Json(json!({"taken": true}))).into_response()
}

/// An entry as the feed gives it: with where to fetch its clip.
fn listed(entry: &Entry) -> Value {
    let mut doc = serde_json::to_value(entry).expect("an entry serialises");
    if let Some(clip) = doc.get_mut("clip") {
        clip["url"] = json!(format!("/clips/{}", entry.seq));
    }
    doc
}

async fn get_feed(Extract(app): Extract<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let after = match query.get("after").map(|a| a.parse::<u64>()) {
        None => 0,
        Some(Ok(n)) => n,
        Some(Err(_)) => return refused("after needs an entry's number"),
    };
    let topics = match query.get("topics") {
        None => None,
        Some(list) => {
            let named: Result<Vec<Topic>, String> =
                list.split(',').map(|t| Topic::from_name(t.trim()).ok_or_else(|| format!("no topic `{t}`"))).collect();
            match named {
                Ok(topics) => Some(topics),
                Err(e) => return refused(e),
            }
        }
    };
    app.tidy();
    let entries = app.store.after(after, topics.as_deref(), FEED_LIMIT);
    axum::Json(json!({
        "entries": entries.iter().map(listed).collect::<Vec<_>>(),
        // The newest entry of any topic: a client that asked for some
        // topics may move its marker here once it has read to the end.
        "last": app.store.last(),
        "more": entries.len() == FEED_LIMIT,
    }))
    .into_response()
}

async fn get_topics() -> Response {
    axum::Json(json!({"topics": Topic::ALL.iter().map(|t| t.name()).collect::<Vec<_>>()})).into_response()
}

async fn get_clip(Extract(app): Extract<App>, PathPart(seq): PathPart<u64>) -> Response {
    app.tidy();
    if app.store.get(seq).is_none_or(|e| e.clip.is_none()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(app.store.clip_path(seq)).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "audio/mp4")], bytes).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn get_settings(Extract(app): Extract<App>) -> Response {
    axum::Json(json!({"movers": *app.movers.lock().expect("lock")})).into_response()
}

async fn put_settings(Extract(app): Extract<App>, body: Result<axum::Json<Value>, JsonRejection>) -> Response {
    let movers = match body {
        Ok(axum::Json(doc)) => doc["movers"].as_u64(),
        Err(e) => return refused(e.body_text()),
    };
    let Some(movers @ (3 | 5)) = movers else {
        return refused("movers is 3 or 5");
    };
    let movers = movers as usize;
    if let Err(e) = files::write_json(&app.store.dir().join("settings.json"), &Settings { movers }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": e.to_string()}))).into_response();
    }
    *app.movers.lock().expect("lock") = movers;
    axum::Json(json!({"movers": movers})).into_response()
}
