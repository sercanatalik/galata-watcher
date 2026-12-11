//! galata-notify: send one message to the trader's Telegram chat.
//!
//! ```text
//! galata-notify --data /data --alert-id ID [--html] [--topic NAME]  < message
//! galata-notify --data /data --liveness broken|ok [--topic NAME]
//! ```
//!
//! With `--html` the message is Telegram's HTML subset and is sent with
//! `parse_mode: HTML`. If Telegram cannot parse it, the same words are sent
//! again as plain text, tags removed, so a formatting mistake never costs
//! an alert.
//!
//! With `--topic` the message is posted in that forum topic of the chat: the
//! thread id is `config.json`'s `telegram_topics.<NAME>`. A topic with no
//! thread id there, an id of 1 (General's), or no `--topic` at all, posts to
//! the chat without a thread, which in a group with topics is General. If
//! Telegram answers that the topic's thread is gone or closed, the message is
//! sent again at once to General. A routing slip never costs a message.
//!
//! The chat id comes from `config.json`. The bot token is read from a file
//! of its own (`/run/secrets/telegram_token` unless `--token-file` says
//! otherwise), because the lane starts every tool with an empty environment.
//! Every outcome is appended to `notify/deliveries.jsonl`, with the topic
//! asked for, the thread used (absent: General) and whether it fell back.
//!
//! `--liveness broken` sends "watcher broken" (with the last check's error
//! from `health.json`) only when the `notify/broken` flag is absent, then
//! sets it. `--liveness ok` sends "recovered" only when the flag is present,
//! then clears it; without the flag it returns at once, touching no network.
//!
//! With `--standing KEY --standing-seq N` the message is a standing one
//! (`edit-algo-position-message`): it replaces, by `editMessageText`, the
//! text of the message last delivered under `KEY`, when that one was sent to
//! the chat and thread the message is routed to now. Otherwise, and when the
//! edit is refused because the message is gone or cannot be edited, it is
//! posted, and the message Telegram returns is remembered under `KEY` in
//! `notify/standing.json`. An edit Telegram answers as unchanged counts as
//! delivered. A message whose `N` is older than the one remembered is not
//! sent: a later one already stands. One lock, `notify/standing.lock`, is held
//! from reading the memory to writing it, so two messages under one key
//! never both post.
//!
//! **Silent delivery**: when
//! `notify/delivery` in the data folder reads `silent`, the message is
//! composed and routed as always but nothing is asked of Telegram: no post,
//! no edit, no retry, and the token file is not read. It is recorded in
//! `notify/deliveries.jsonl` as held (`held: true`, `delivered: false`), and
//! the standing memory is left as it was. The file is written by the lane's
//! launcher at every start (`scripts/run-container.sh`), never by the API;
//! absent, or `send`, the message is sent as before. Anything else is a bad
//! configuration (exit 2).
//!
//! Exit codes: 0 sent, held, or nothing to send; 1 not delivered after retries;
//! 2 bad argument, configuration or token file.
//!
//! This binary depends on no venue client, so other Galata lanes can use
//! it.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;

const TELEGRAM: &str = "https://api.telegram.org";
const TOKEN_FILE: &str = "/run/secrets/telegram_token";
const RETRIES: u32 = 2;

#[derive(Debug, PartialEq)]
enum Mode {
    Alert(String),
    Broken,
    Ok,
}

struct Args {
    data: PathBuf,
    mode: Mode,
    html: bool,
    topic: Option<String>,
    token_file: PathBuf,
    api_base: String,
    backoff: Duration,
    /// The standing key and the message's place in the alert stream.
    standing: Option<(String, u64)>,
}

const USAGE: &str = "usage: galata-notify --data DIR (--alert-id ID [--html] [--standing KEY --standing-seq N] < message | --liveness broken|ok) [--topic NAME] [--token-file PATH]";

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut data = None;
    let mut alert_id = None;
    let mut liveness = None;
    let mut html = false;
    let mut topic = None;
    let mut token_file = PathBuf::from(TOKEN_FILE);
    let mut api_base = TELEGRAM.to_string();
    let mut backoff = Duration::from_secs(1);
    let mut standing = None;
    let mut standing_seq = None;
    let mut it = args;
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().ok_or(format!("{name} needs a value"));
        match a.as_str() {
            "--data" => data = Some(PathBuf::from(value("--data")?)),
            "--alert-id" => alert_id = Some(value("--alert-id")?),
            "--liveness" => liveness = Some(value("--liveness")?),
            "--html" => html = true,
            "--topic" => topic = Some(value("--topic")?),
            "--standing" => standing = Some(value("--standing")?),
            "--standing-seq" => {
                standing_seq = Some(value("--standing-seq")?.parse::<u64>().map_err(|_| "--standing-seq takes a whole number")?)
            }
            "--token-file" => token_file = PathBuf::from(value("--token-file")?),
            "--api-base" => api_base = value("--api-base")?,
            "--backoff-ms" => {
                backoff = Duration::from_millis(value("--backoff-ms")?.parse().map_err(|_| "--backoff-ms takes milliseconds")?)
            }
            "--help" | "-h" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    let mode = match (alert_id, liveness.as_deref()) {
        (Some(id), None) => Mode::Alert(id),
        (None, Some("broken")) => Mode::Broken,
        (None, Some("ok")) => Mode::Ok,
        (None, Some(other)) => return Err(format!("--liveness takes `broken` or `ok`, not `{other}`")),
        (Some(_), Some(_)) => return Err("give --alert-id or --liveness, not both".into()),
        (None, None) => return Err("--alert-id or --liveness is required".into()),
    };
    if html && !matches!(mode, Mode::Alert(_)) {
        return Err("--html goes with --alert-id".into());
    }
    let standing = match (standing, standing_seq) {
        (None, None) => None,
        (Some(k), Some(n)) if matches!(mode, Mode::Alert(_)) && !k.trim().is_empty() => Some((k, n)),
        (Some(_), Some(_)) => return Err("--standing goes with --alert-id, and names a key".into()),
        _ => return Err("--standing and --standing-seq go together".into()),
    };
    Ok(Args {
        data: data.ok_or("--data is required")?,
        mode,
        html,
        topic,
        token_file,
        api_base,
        backoff,
        standing,
    })
}

/// What galata-watcher's digest reads back; the same shape it defines.
#[derive(Serialize)]
struct Delivery<'a> {
    alert_id: &'a str,
    delivered: bool,
    at_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// The topic asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    topic: Option<&'a str>,
    /// The thread it was last sent to; absent for General.
    #[serde(skip_serializing_if = "Option::is_none")]
    thread: Option<u64>,
    /// Telegram refused the topic's thread and it was sent to General.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    fell_back: bool,
    /// A standing message's earlier one was edited, not a new one posted.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    edited: bool,
    /// Why nothing was sent, for a message that counts as delivered without
    /// a send: `older`, a later standing message already stands.
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped: Option<&'a str>,
    /// Composed while the lane is silent: nothing was sent, and the message
    /// counts neither as delivered nor as not delivered.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    held: bool,
}

/// How the lane delivers, as its launcher wrote it in `notify/delivery`.
#[derive(Debug, PartialEq)]
enum Delivering {
    Send,
    Silent,
}

fn delivering(data: &Path) -> Result<Delivering, String> {
    match fs::read_to_string(data.join("notify").join("delivery")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Delivering::Send),
        Err(e) => Err(format!("notify/delivery: {e}")),
        Ok(s) => match s.trim() {
            "send" => Ok(Delivering::Send),
            "silent" => Ok(Delivering::Silent),
            other => Err(format!("notify/delivery reads `{other}`; it must be `send` or `silent`")),
        },
    }
}

/// The message last delivered under one standing key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Standing {
    chat: String,
    /// Absent: General.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread: Option<u64>,
    message_id: i64,
    seq: u64,
}

type Standings = std::collections::BTreeMap<String, Standing>;

fn read_standings(dir: &Path) -> Standings {
    fs::read(dir.join("standing.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Written whole and renamed into place, so a crash leaves the old file.
fn write_standings(dir: &Path, s: &Standings) -> std::io::Result<()> {
    let tmp = dir.join("standing.json.tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(serde_json::to_string_pretty(s)?.as_bytes())?;
    f.sync_all()?;
    fs::rename(tmp, dir.join("standing.json"))
}

#[derive(Deserialize)]
struct Config {
    telegram_chat: serde_json::Value,
    /// Read leniently: the watcher's configuration check refuses a bad one,
    /// and a value that is not a thread id here sends to General.
    #[serde(default)]
    telegram_topics: serde_json::Value,
}

#[derive(Deserialize, Default)]
struct Health {
    last_error: Option<String>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The chat, and the thread of `topic` in it: `None` for General.
fn destination(data: &Path, topic: Option<&str>) -> Result<(String, Option<u64>), String> {
    let text = fs::read_to_string(data.join("config.json")).map_err(|e| format!("config.json: {e}"))?;
    let config: Config = serde_json::from_str(&text).map_err(|e| format!("config.json: {e}"))?;
    let chat = match config.telegram_chat {
        serde_json::Value::String(s) if !s.trim().is_empty() => s.trim().to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => return Err("config.json: `telegram_chat` is missing".into()),
    };
    let thread = topic
        .and_then(|t| config.telegram_topics.get(t))
        .and_then(serde_json::Value::as_u64)
        // Telegram refuses thread 1, General's, by id.
        .filter(|&id| id > 1);
    Ok((chat, thread))
}

fn token(path: &Path) -> Result<String, String> {
    let t = fs::read_to_string(path).map_err(|e| format!("token file {}: {}", path.display(), e.kind()))?;
    let t = t.trim().to_string();
    if t.is_empty() {
        return Err(format!("token file {} is empty", path.display()));
    }
    Ok(t)
}

/// An error in words that never include the request URL, which holds the
/// bot token.
fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "Telegram timed out".into()
    } else if e.is_connect() {
        "Telegram could not be reached".into()
    } else {
        "the request to Telegram failed".into()
    }
}

/// Telegram's word for a message whose markup it could not read.
const UNPARSABLE: &str = "can't parse entities";

/// Telegram's words for a forum topic that can no longer be posted in.
const THREAD_GONE: [&str; 3] = ["message thread not found", "TOPIC_CLOSED", "TOPIC_DELETED"];

fn thread_gone(e: &str) -> bool {
    THREAD_GONE.iter().any(|w| e.contains(w))
}

/// HTML as plain text: tags dropped, the three escapes undone.
fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

async fn send_once(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat: &str,
    thread: Option<u64>,
    text: &str,
    html: bool,
) -> Result<Option<i64>, String> {
    let url = format!("{base}/bot{token}/sendMessage");
    let mut body = json!({ "chat_id": chat, "text": text, "disable_web_page_preview": true });
    if html {
        body["parse_mode"] = json!("HTML");
    }
    if let Some(id) = thread {
        body["message_thread_id"] = json!(id);
    }
    let response = client
        .post(url)
        .json(&body)
        .send()
        .await
        .map_err(|e| describe(&e))?;
    answer(response, token).await.map(|body| body["result"]["message_id"].as_i64())
}

/// Telegram's answer: its body when it says ok, else the reason in words.
async fn answer(response: reqwest::Response, token: &str) -> Result<serde_json::Value, String> {
    let status = response.status().as_u16();
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    if status == 200 && body["ok"] == true {
        Ok(body)
    } else {
        let why = body["description"].as_str().unwrap_or("no description");
        // Telegram's description never echoes the token, but be certain.
        Err(format!("Telegram answered {status}: {}", why.replace(token, "<token>")))
    }
}

/// Replace the text of a message already sent.
async fn edit_once(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat: &str,
    message_id: i64,
    text: &str,
    html: bool,
) -> Result<(), String> {
    let url = format!("{base}/bot{token}/editMessageText");
    let mut body = json!({ "chat_id": chat, "message_id": message_id, "text": text, "disable_web_page_preview": true });
    if html {
        body["parse_mode"] = json!("HTML");
    }
    let response = client.post(url).json(&body).send().await.map_err(|e| describe(&e))?;
    answer(response, token).await.map(|_| ())
}

/// Telegram's words for an edit that would change nothing.
const NOT_MODIFIED: &str = "message is not modified";

/// What an edit came to.
enum Edit {
    /// Edited, or unchanged.
    Done,
    /// Refused for good (gone, cannot be edited): post instead.
    Refused,
    /// Not delivered after the retries.
    Failed(String),
}

/// Edit with the same retries and plain-text fallback as a post. Any 400
/// other than unreadable formatting means this message cannot be edited.
async fn edit(args: &Args, token: &str, chat: &str, message_id: i64, text: &str) -> Edit {
    let mut html = args.html;
    let mut text = text.to_string();
    let Ok(client) = reqwest::Client::builder().timeout(Duration::from_secs(10)).build() else {
        return Edit::Failed("the HTTP client could not be built".to_string());
    };
    let mut last = String::new();
    for attempt in 0..=RETRIES {
        if attempt > 0 {
            tokio::time::sleep(args.backoff * 2u32.pow(attempt - 1)).await;
        }
        loop {
            match edit_once(&client, &args.api_base, token, chat, message_id, &text, html).await {
                Ok(()) => return Edit::Done,
                Err(e) if e.contains(NOT_MODIFIED) => return Edit::Done,
                Err(e) if html && e.contains(UNPARSABLE) => {
                    html = false;
                    text = strip_html(&text);
                }
                Err(e) if e.starts_with("Telegram answered 400") => return Edit::Refused,
                Err(e) => {
                    last = e;
                    break;
                }
            }
        }
    }
    Edit::Failed(last)
}

/// Where a message ended up: the thread it was last sent to (`None`:
/// General) and whether its topic was refused on the way.
struct Route {
    thread: Option<u64>,
    fell_back: bool,
    edited: bool,
    skipped: Option<&'static str>,
    /// The message Telegram created, for a post it answered with one.
    message_id: Option<i64>,
}

/// Send with retries, backing off between attempts. Within an attempt, a
/// thread Telegram says is gone is dropped for General, and HTML it cannot
/// parse is sent as plain text, each at once and each at most once.
async fn send(args: &Args, token: &str, chat: &str, thread: Option<u64>, text: &str) -> (Result<(), String>, Route) {
    let mut route = Route { thread, fell_back: false, edited: false, skipped: None, message_id: None };
    let mut html = args.html;
    let mut text = text.to_string();
    let client = match reqwest::Client::builder().timeout(Duration::from_secs(10)).build() {
        Ok(c) => c,
        Err(_) => return (Err("the HTTP client could not be built".to_string()), route),
    };
    let mut last = String::new();
    for attempt in 0..=RETRIES {
        if attempt > 0 {
            tokio::time::sleep(args.backoff * 2u32.pow(attempt - 1)).await;
        }
        loop {
            match send_once(&client, &args.api_base, token, chat, route.thread, &text, html).await {
                Ok(id) => {
                    route.message_id = id;
                    return (Ok(()), route);
                }
                Err(e) if route.thread.is_some() && thread_gone(&e) => {
                    route.thread = None;
                    route.fell_back = true;
                }
                Err(e) if html && e.contains(UNPARSABLE) => {
                    html = false;
                    text = strip_html(&text);
                }
                Err(e) => {
                    last = e;
                    break;
                }
            }
        }
    }
    (Err(last), route)
}

/// A standing message: edit the one remembered under `key` where it was
/// sent to this chat and thread, else post and remember the new one. Under
/// the lock, from reading the memory to writing it.
async fn send_standing(
    args: &Args,
    token: &str,
    chat: &str,
    thread: Option<u64>,
    text: &str,
    key: &str,
    seq: u64,
) -> (Result<(), String>, Route) {
    let mut route = Route { thread, fell_back: false, edited: false, skipped: None, message_id: None };
    let dir = args.data.join("notify");
    let lock = fs::create_dir_all(&dir).and_then(|()| {
        let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("standing.lock"))?;
        f.lock()?;
        Ok(f)
    });
    let _lock = match lock {
        Ok(f) => f,
        Err(e) => return (Err(format!("notify/standing.lock: {e}")), route),
    };
    let mut standings = read_standings(&dir);
    if let Some(s) = standings.get(key) {
        if s.seq > seq {
            route.skipped = Some("older");
            return (Ok(()), route);
        }
        if s.chat == chat && s.thread == thread {
            match edit(args, token, chat, s.message_id, text).await {
                Edit::Done => {
                    route.edited = true;
                    let s = standings.get_mut(key).expect("present");
                    s.seq = seq;
                    if let Err(e) = write_standings(&dir, &standings) {
                        eprintln!("notify/standing.json: {e}");
                    }
                    return (Ok(()), route);
                }
                Edit::Failed(e) => return (Err(e), route),
                Edit::Refused => {}
            }
        }
    }
    let (outcome, route) = send(args, token, chat, thread, text).await;
    if outcome.is_ok() {
        match route.message_id {
            Some(message_id) => {
                standings.insert(key.to_string(), Standing { chat: chat.to_string(), thread: route.thread, message_id, seq });
            }
            // Posted, but with no id to edit: the next one posts again.
            None => {
                standings.remove(key);
            }
        }
        if let Err(e) = write_standings(&dir, &standings) {
            eprintln!("notify/standing.json: {e}");
        }
    }
    (outcome, route)
}

fn record(data: &Path, alert_id: &str, topic: Option<&str>, route: &Route, outcome: &Result<(), String>) -> std::io::Result<()> {
    record_line(data, alert_id, topic, route, outcome, false)
}

fn record_line(data: &Path, alert_id: &str, topic: Option<&str>, route: &Route, outcome: &Result<(), String>, held: bool) -> std::io::Result<()> {
    let dir = data.join("notify");
    fs::create_dir_all(&dir)?;
    let line = serde_json::to_string(&Delivery {
        alert_id,
        delivered: outcome.is_ok() && !held,
        at_ms: now_ms(),
        error: outcome.as_ref().err().cloned(),
        topic,
        thread: route.thread,
        fell_back: route.fell_back,
        edited: route.edited,
        skipped: route.skipped,
        held,
    })?;
    // One write of the whole line, newline included: two galata-notify
    // processes appending at once (a burst of messages, held or sent) then
    // land as two whole lines. Written as the record and then its newline,
    // they interleaved, and the reader lost both records.
    let mut whole = line.into_bytes();
    whole.push(b'\n');
    let mut f = fs::OpenOptions::new().create(true).append(true).open(dir.join("deliveries.jsonl"))?;
    f.write_all(&whole)?;
    f.sync_all()
}

async fn run(args: Args) -> ExitCode {
    let flag = args.data.join("notify").join("broken");
    let (alert_id, text) = match &args.mode {
        Mode::Ok if !flag.exists() => return ExitCode::SUCCESS,
        Mode::Broken if flag.exists() => return ExitCode::SUCCESS,
        Mode::Ok => (format!("liveness-ok-{}", now_ms()), "galata-watcher recovered: checks are succeeding again.".to_string()),
        Mode::Broken => {
            let health: Health = fs::read(args.data.join("health.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            let why = health.last_error.unwrap_or_else(|| "no error recorded".into());
            (
                format!("liveness-broken-{}", now_ms()),
                format!("galata-watcher broken: 3 checks in a row failed. Last error: {why}"),
            )
        }
        Mode::Alert(id) => {
            let mut text = String::new();
            if std::io::stdin().read_to_string(&mut text).is_err() || text.trim().is_empty() {
                eprintln!("the message is read from stdin, and none was given");
                return ExitCode::from(2);
            }
            (id.clone(), text.trim_end().to_string())
        }
    };

    let silent = match delivering(&args.data) {
        Ok(d) => d == Delivering::Silent,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    if silent {
        // Routed as it would be; with no chat configured the thread is
        // General's, as a send would find it.
        let thread = destination(&args.data, args.topic.as_deref()).map(|d| d.1).unwrap_or(None);
        let route = Route { thread, fell_back: false, edited: false, skipped: None, message_id: None };
        if let Err(e) = record_line(&args.data, &alert_id, args.topic.as_deref(), &route, &Ok(()), true) {
            eprintln!("deliveries.jsonl: {e}");
        }
        return settle_flag(&args.mode, &flag);
    }

    let ((chat, thread), token) = match (destination(&args.data, args.topic.as_deref()), token(&args.token_file)) {
        (Ok(c), Ok(t)) => (c, t),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };

    let (outcome, route) = match &args.standing {
        Some((key, seq)) => send_standing(&args, &token, &chat, thread, &text, key, *seq).await,
        None => send(&args, &token, &chat, thread, &text).await,
    };
    if let Err(e) = record(&args.data, &alert_id, args.topic.as_deref(), &route, &outcome) {
        eprintln!("deliveries.jsonl: {e}");
    }
    match outcome {
        Ok(()) => settle_flag(&args.mode, &flag),
        Err(e) => {
            eprintln!("not delivered: {e}");
            ExitCode::from(1)
        }
    }
}

/// After a message is delivered or held: a "broken" sets the flag and a
/// "recovered" clears it, so a silent lane follows the same states.
fn settle_flag(mode: &Mode, flag: &Path) -> ExitCode {
    let flag_result = match mode {
        Mode::Broken => fs::create_dir_all(flag.parent().expect("notify/")).and_then(|()| fs::write(flag, now_ms().to_string())),
        Mode::Ok => fs::remove_file(flag),
        Mode::Alert(_) => Ok(()),
    };
    if let Err(e) = flag_result {
        eprintln!("notify/broken: {e}");
    }
    ExitCode::SUCCESS
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match parse_args(std::env::args().skip(1)) {
        Ok(args) => run(args).await,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Result<Args, String> {
        parse_args(s.split_whitespace().map(String::from))
    }

    #[test]
    fn modes_are_read_from_arguments() {
        assert_eq!(args("--data d --alert-id sl-1").unwrap().mode, Mode::Alert("sl-1".into()));
        assert_eq!(args("--data d --liveness broken").unwrap().mode, Mode::Broken);
        assert!(args("--data d").is_err());
        assert!(args("--data d --liveness maybe").is_err());
        assert!(args("--data d --alert-id a --liveness ok").is_err());
        assert!(args("--data d --alert-id a --html").unwrap().html);
        assert!(!args("--data d --alert-id a").unwrap().html);
        assert!(args("--data d --liveness ok --html").is_err());
    }

    #[test]
    fn a_standing_key_goes_with_its_seq_and_an_alert() {
        assert_eq!(args("--data d --alert-id a").unwrap().standing, None);
        assert_eq!(
            args("--data d --alert-id a --standing algo/a1 --standing-seq 7").unwrap().standing,
            Some(("algo/a1".to_string(), 7))
        );
        assert!(args("--data d --alert-id a --standing algo/a1").is_err(), "no seq");
        assert!(args("--data d --alert-id a --standing-seq 7").is_err(), "no key");
        assert!(args("--data d --alert-id a --standing algo/a1 --standing-seq x").is_err());
        assert!(args("--data d --liveness ok --standing algo/a1 --standing-seq 7").is_err());
    }

    #[test]
    fn a_topic_is_optional_and_goes_with_either_mode() {
        assert_eq!(args("--data d --alert-id a").unwrap().topic, None);
        assert_eq!(args("--data d --alert-id a --topic risk").unwrap().topic.as_deref(), Some("risk"));
        assert_eq!(args("--data d --liveness broken --topic ops").unwrap().topic.as_deref(), Some("ops"));
        assert!(args("--data d --alert-id a --topic").is_err());
    }

    #[test]
    fn a_topic_resolves_to_its_thread_or_to_general() {
        let dir = tempfile::tempdir().unwrap();
        let write = |v: serde_json::Value| fs::write(dir.path().join("config.json"), v.to_string()).unwrap();
        write(json!({"telegram_chat": "-1001", "telegram_topics": {"risk": 42, "ops": 1, "book": "x"}}));
        let thread = |t: Option<&str>| destination(dir.path(), t).unwrap().1;
        assert_eq!(thread(Some("risk")), Some(42));
        assert_eq!(thread(Some("ops")), None, "1 is General");
        assert_eq!(thread(Some("book")), None, "not a thread id: General");
        assert_eq!(thread(Some("markets")), None, "not configured: General");
        assert_eq!(thread(Some("anything")), None, "unknown: General");
        assert_eq!(thread(None), None);
        write(json!({"telegram_chat": "777"}));
        assert_eq!(destination(dir.path(), Some("risk")).unwrap(), ("777".to_string(), None), "no topics: as before");
    }

    #[test]
    fn a_gone_or_closed_thread_is_recognised() {
        assert!(thread_gone("Telegram answered 400: Bad Request: message thread not found"));
        assert!(thread_gone("Telegram answered 400: Bad Request: TOPIC_CLOSED"));
        assert!(!thread_gone("Telegram answered 429: Too Many Requests: retry later"));
    }

    #[test]
    fn stripped_html_reads_as_the_plain_message() {
        assert_eq!(
            strip_html("🔔 <b>BTC crossed below</b> <code>58,000</code>: <i>&lt;weekly&gt; &amp; support</i>"),
            "🔔 BTC crossed below 58,000: <weekly> & support"
        );
        assert_eq!(strip_html("<pre>24h  +$1\n30D  -$2</pre>"), "24h  +$1\n30D  -$2");
    }
}
