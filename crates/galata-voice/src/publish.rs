//! Publishing the spoken market clips to a public host.
//!
//! Off unless the service is started with a public host, a channel and a
//! signing key. What goes out is decided here and nowhere else:
//!
//! - only an entry whose topic is markets and whose kind is on the
//!   allowlist, and only when it was spoken and has its clip;
//! - as a [`PublicEntry`], built field by field: the script and the clip's
//!   length, never the message's text, its alert fields or the private
//!   feed's number or identifier;
//! - numbered by a counter of its own, so the private feed's numbers and
//!   how many private entries exist are not shown.
//!
//! The publisher runs beside the service and reads the store after an entry
//! is recorded, so a public host that is down, slow or refusing costs the
//! private feed nothing.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use galata_watcher::alert::{Kind, Topic};
use galata_watcher::files;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::store::{Entry, Store};

/// An entry still unpublished this long after its message's time is given
/// up: squawk that late is noise.
pub const STALE_MS: u64 = 60 * 60 * 1000;
/// The pauses between tries at a public host that fails; the last repeats.
pub const PAUSES: [Duration; 3] = [Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(60)];
/// How long one upload is given.
const UPLOAD_LIMIT: Duration = Duration::from_secs(20);
/// The kinds published where the allowlist is not given.
pub const DEFAULT_KINDS: [Kind; 2] = [Kind::MarketUpdate, Kind::PriceMove];

/// Where and what to publish.
#[derive(Debug, Clone, PartialEq)]
pub struct PublicConfig {
    /// The public host's address, without a trailing path.
    pub url: String,
    pub channel: String,
    /// The file holding the signing key: 64 hex characters.
    pub key_file: String,
    /// The kinds that may be published. Every one belongs to markets.
    pub kinds: Vec<Kind>,
    /// Build and log each public entry, and send nothing.
    pub dry_run: bool,
}

/// What the service was told about publishing.
#[derive(Debug, Clone, PartialEq)]
pub enum Public {
    /// Nothing was configured: no request is ever made.
    Off,
    /// The configuration is wrong, and why. Nothing is published.
    Refused(String),
    On(PublicConfig),
}

impl Public {
    /// Read the publishing arguments. A wrong one refuses publishing and
    /// never the service: the private feed must not depend on these.
    pub fn from_given(get: impl Fn(&str) -> Option<String>) -> Self {
        const OTHERS: [&str; 4] = ["--public-channel", "--public-key-file", "--public-kinds", "--public-dry-run"];
        let Some(url) = get("--public-url") else {
            return match OTHERS.iter().find(|n| get(n).is_some()) {
                Some(name) => Public::Refused(format!("{name} is given without --public-url")),
                None => Public::Off,
            };
        };
        let url = url.trim_end_matches('/').to_string();
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Public::Refused("--public-url is not an http or https address".into());
        }
        let Some(channel) = get("--public-channel") else {
            return Public::Refused("--public-url is given without --public-channel".into());
        };
        if channel.is_empty() || !channel.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Public::Refused("--public-channel is lower-case letters, digits and hyphens".into());
        }
        let Some(key_file) = get("--public-key-file") else {
            return Public::Refused("--public-url is given without --public-key-file".into());
        };
        let kinds = match get("--public-kinds") {
            None => DEFAULT_KINDS.to_vec(),
            Some(list) => {
                let mut kinds = Vec::new();
                for name in list.split(',').map(str::trim) {
                    let Ok(kind) = serde_json::from_value::<Kind>(json!(name)) else {
                        return Public::Refused(format!("--public-kinds: `{name}` is not a kind"));
                    };
                    if kind.topic() != Topic::Markets {
                        return Public::Refused(format!("--public-kinds: `{name}` belongs to {}, and only markets is published", kind.topic().name()));
                    }
                    kinds.push(kind);
                }
                kinds
            }
        };
        let dry_run = match get("--public-dry-run").as_deref() {
            None | Some("off") => false,
            Some("on") => true,
            Some(other) => return Public::Refused(format!("--public-dry-run is on or off, not `{other}`")),
        };
        Public::On(PublicConfig { url, channel, key_file, kinds, dry_run })
    }
}

/// The signing key. Never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Key(Vec<u8>);

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(..)")
    }
}

impl Key {
    /// From its written form: 64 hex characters.
    pub fn from_hex(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.len() != 64 || !text.is_ascii() {
            return None;
        }
        let bytes: Option<Vec<u8>> = (0..32).map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()).collect();
        bytes.map(Key)
    }

    /// Read it from its file. The refusal names the file and never its
    /// content.
    pub fn read(path: &str) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("key file {path}: {}", e.kind()))?;
        Self::from_hex(&text).ok_or_else(|| format!("key file {path} does not hold 64 hex characters"))
    }

    fn mac(&self, message: &[u8]) -> Vec<u8> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("a key of any length");
        mac.update(message);
        mac.finalize().into_bytes().to_vec()
    }

    /// The public identifier of a private one: the same every time, so a
    /// repeat is recognised, and not to be turned back.
    pub fn public_id(&self, private_id: &str) -> String {
        hex(&self.mac(private_id.as_bytes())[..16])
    }

    /// The signature of one upload: over when it is sent and what it holds.
    pub fn sign(&self, sent_ms: u64, entry: &[u8], clip: &[u8]) -> String {
        hex(&self.mac(format!("{sent_ms}\n{}\n{}", hex(&Sha256::digest(entry)), hex(&Sha256::digest(clip))).as_bytes()))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A clip as the public feed lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicClip {
    pub ms: u64,
    pub bytes: u64,
}

/// An entry as it is published. Built from named fields only: a field added
/// to the private [`Entry`] is not sent unless it is added here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublicEntry {
    /// The public number: one more than the last published.
    pub seq: u64,
    /// The public identifier.
    pub id: String,
    pub topic: Topic,
    pub kind: Kind,
    pub time_ms: u64,
    /// The message as spoken.
    pub script: String,
    pub clip: PublicClip,
}

impl PublicEntry {
    /// The public form of an entry that [`selected`] chose, under the next
    /// public number. `None` for an entry with no clip.
    pub fn of(entry: &Entry, seq: u64, key: &Key) -> Option<Self> {
        let clip = entry.clip?;
        Some(Self {
            seq,
            id: key.public_id(&entry.id),
            topic: entry.topic,
            kind: entry.kind,
            time_ms: entry.time_ms,
            script: entry.script.clone(),
            clip: PublicClip { ms: clip.ms, bytes: clip.bytes },
        })
    }
}

/// Whether an entry is published: its topic is markets, by the entry and by
/// its kind, the kind is allowed, it was spoken, and it has its clip.
pub fn selected(entry: &Entry, kinds: &[Kind]) -> bool {
    entry.topic == Topic::Markets && entry.kind.topic() == Topic::Markets && kinds.contains(&entry.kind) && entry.speak && entry.clip.is_some()
}

/// What the publisher keeps across a restart.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Kept {
    /// The last private number examined.
    examined: u64,
    /// The last public number the host accepted.
    last_public: u64,
    /// The private numbers of the entries waiting, in order.
    waiting: Vec<u64>,
    /// When an entry was last published; 0 before the first.
    last_published_ms: u64,
    /// When each entry of the last day was given up.
    dropped_ms: Vec<u64>,
}

/// The publisher's state, as health reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    /// Why publishing is not ready; `None` when it is.
    pub not_ready: Option<String>,
    pub dry_run: bool,
    pub last_published_ms: Option<u64>,
    pub waiting: usize,
    /// When each entry of the last day was given up.
    pub dropped_ms: Vec<u64>,
}

/// Publishes from a store to a public host.
pub struct Publisher {
    config: PublicConfig,
    store: Arc<Store>,
    http: reqwest::Client,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    pauses: Vec<Duration>,
    wake: tokio::sync::Notify,
    kept: Mutex<Kept>,
    not_ready: Mutex<Option<String>>,
}

impl Publisher {
    pub fn new(config: PublicConfig, store: Arc<Store>, http: reqwest::Client, clock: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        let path = kept_path(store.dir(), config.dry_run);
        // The first time publishing is on it starts from now: what was
        // spoken before it was turned on is not sent.
        let kept = match files::read_json::<Kept>(&path) {
            Ok(Some(kept)) => kept,
            Ok(None) => Kept { examined: store.last(), ..Kept::default() },
            Err(e) => {
                eprintln!("publishing: {} could not be read ({e}); starting from now", path.display());
                Kept { examined: store.last(), ..Kept::default() }
            }
        };
        Self { config, store, http, clock, pauses: PAUSES.to_vec(), wake: tokio::sync::Notify::new(), kept: Mutex::new(kept), not_ready: Mutex::new(None) }
    }

    /// With other pauses between tries, for tests.
    pub fn with_pauses(mut self, pauses: Vec<Duration>) -> Self {
        self.pauses = pauses;
        self
    }

    /// An entry was recorded: look at the store again.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    pub fn status(&self) -> Status {
        let kept = self.kept.lock().expect("the publisher's lock");
        Status {
            not_ready: self.not_ready.lock().expect("the publisher's lock").clone(),
            dry_run: self.config.dry_run,
            last_published_ms: (kept.last_published_ms != 0).then_some(kept.last_published_ms),
            waiting: kept.waiting.len(),
            dropped_ms: kept.dropped_ms.clone(),
        }
    }

    fn keep(&self, kept: &Kept) {
        let path = kept_path(self.store.dir(), self.config.dry_run);
        if let Err(e) = files::write_json(&path, kept) {
            eprintln!("publishing: {} could not be written: {e}", path.display());
        }
    }

    fn set_not_ready(&self, why: Option<String>) {
        let mut now = self.not_ready.lock().expect("the publisher's lock");
        if *now != why {
            match &why {
                Some(why) => eprintln!("publishing is not ready: {why}"),
                None => eprintln!("publishing is ready"),
            }
            *now = why;
        }
    }

    /// Take what the store has recorded since the last look into the
    /// waiting list, and give up what has waited too long.
    fn examine(&self) {
        let now = (self.clock)();
        let mut kept = self.kept.lock().expect("the publisher's lock");
        let before = kept.clone();
        for entry in self.store.after(kept.examined, None, usize::MAX) {
            kept.examined = entry.seq;
            if selected(&entry, &self.config.kinds) {
                kept.waiting.push(entry.seq);
            }
        }
        let mut waiting = Vec::new();
        for seq in std::mem::take(&mut kept.waiting) {
            match self.store.get(seq) {
                Some(entry) if now.saturating_sub(entry.time_ms) <= STALE_MS && selected(&entry, &self.config.kinds) => waiting.push((entry.time_ms, seq)),
                _ => {
                    eprintln!("publishing: gave up an entry that waited over an hour");
                    kept.dropped_ms.push(now);
                }
            }
        }
        // In order of the messages' times: a summary that took a minute to
        // word is recorded after an alert that happened after it.
        waiting.sort_unstable();
        kept.waiting = waiting.into_iter().map(|(_, seq)| seq).collect();
        kept.dropped_ms.retain(|at| now.saturating_sub(*at) <= 24 * 60 * 60 * 1000);
        if *kept != before {
            self.keep(&kept);
        }
    }

    /// Publish the entry at the head of the waiting list. `Ok(true)` when
    /// one was published, `Ok(false)` when none waits.
    async fn publish_next(&self, key: &Key) -> Result<bool, String> {
        let (private_seq, public_seq) = {
            let kept = self.kept.lock().expect("the publisher's lock");
            match kept.waiting.first() {
                Some(seq) => (*seq, kept.last_public + 1),
                None => return Ok(false),
            }
        };
        let public = self.store.get(private_seq).and_then(|entry| PublicEntry::of(&entry, public_seq, key));
        let published = public.is_some();
        if let Some(public) = public {
            let body = serde_json::to_vec(&public).map_err(|e| e.to_string())?;
            if self.config.dry_run {
                eprintln!("publishing (dry run): {}", String::from_utf8_lossy(&body));
            } else {
                let clip = tokio::fs::read(self.store.clip_path(private_seq)).await.map_err(|e| format!("the clip could not be read: {}", e.kind()))?;
                self.upload(key, &body, clip).await?;
            }
        }
        // Published, or gone from the store and so nothing to publish.
        let mut kept = self.kept.lock().expect("the publisher's lock");
        if kept.waiting.first() == Some(&private_seq) {
            kept.waiting.remove(0);
            if published && public_seq == kept.last_public + 1 {
                kept.last_public = public_seq;
                kept.last_published_ms = (self.clock)();
            }
            self.keep(&kept);
        }
        Ok(true)
    }

    async fn upload(&self, key: &Key, entry: &[u8], clip: Vec<u8>) -> Result<(), String> {
        let sent_ms = (self.clock)();
        let signature = key.sign(sent_ms, entry, &clip);
        // Each part is named as a file: a host that reads the form takes a
        // part without a file name for text, which a clip is not.
        let part = |bytes: Vec<u8>, name: &'static str, mime: &str| reqwest::multipart::Part::bytes(bytes).file_name(name).mime_str(mime).map_err(|e| e.to_string());
        let form = reqwest::multipart::Form::new().part("entry", part(entry.to_vec(), "entry.json", "application/json")?).part("clip", part(clip, "clip.m4a", "audio/mp4")?);
        let url = format!("{}/c/{}/publish", self.config.url, self.config.channel);
        let answer = self
            .http
            .post(url)
            .header("x-squawk-time", sent_ms.to_string())
            .header("x-squawk-signature", signature)
            .multipart(form)
            .timeout(UPLOAD_LIMIT)
            .send()
            .await
            // The address may carry nothing private, but an error's text can
            // be long; say what kind of failure it was.
            .map_err(|e| if e.is_timeout() { "the public host did not answer in time".to_string() } else { "the public host could not be reached".to_string() })?;
        if answer.status().is_success() { Ok(()) } else { Err(format!("the public host answered {}", answer.status().as_u16())) }
    }

    /// Run until the service stops: publish what waits, in order, pausing
    /// longer after each failure.
    pub async fn run(self: Arc<Self>) {
        let mut key: Option<Key> = None;
        let mut failures = 0usize;
        loop {
            self.examine();
            if key.is_none() {
                match Key::read(&self.config.key_file) {
                    Ok(read) => key = Some(read),
                    Err(why) => self.set_not_ready(Some(why)),
                }
            }
            let pause = match &key {
                None => Some(*self.pauses.last().unwrap_or(&Duration::from_secs(60))),
                Some(key) => match self.publish_next(key).await {
                    Ok(true) => {
                        failures = 0;
                        self.set_not_ready(None);
                        continue;
                    }
                    Ok(false) => {
                        if failures == 0 {
                            self.set_not_ready(None);
                        }
                        None
                    }
                    Err(why) => {
                        self.set_not_ready(Some(why));
                        let pause = self.pauses.get(failures).or(self.pauses.last()).copied().unwrap_or(Duration::from_secs(60));
                        failures += 1;
                        Some(pause)
                    }
                },
            };
            match pause {
                // Nothing waits: until an entry is recorded, and now and
                // then anyway.
                None => {
                    let _ = tokio::time::timeout(Duration::from_secs(60), self.wake.notified()).await;
                }
                // After a failure the pause is kept whatever arrives.
                Some(pause) => tokio::time::sleep(pause).await,
            }
        }
    }
}

/// What would be published of the entries in a store's `entries.jsonl`,
/// one public entry a line, numbered from one. It reads the file and
/// touches nothing, so it can be run on a store that is in use. The
/// identifiers are made with a key of zeros: they show the form, and are
/// not the ones a deployment's key gives.
pub fn preview(entries: &Path, kinds: &[Kind]) -> std::io::Result<Vec<PublicEntry>> {
    let key = Key(vec![0; 32]);
    let mut chosen: Vec<Entry> = files::read_lines::<Entry>(entries)?.into_iter().filter(|e| selected(e, kinds)).collect();
    chosen.sort_by_key(|e| (e.time_ms, e.seq));
    Ok(chosen.iter().enumerate().filter_map(|(i, e)| PublicEntry::of(e, i as u64 + 1, &key)).collect())
}

fn kept_path(dir: &Path, dry_run: bool) -> PathBuf {
    dir.join(if dry_run { "public-dry-run.json" } else { "public.json" })
}
