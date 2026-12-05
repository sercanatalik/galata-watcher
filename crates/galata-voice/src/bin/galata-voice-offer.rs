//! galata-voice-offer: offer one of the watcher's messages to the voice
//! service.
//!
//! ```text
//! galata-voice-offer --data /data --alert              < the alert, as JSON
//! galata-voice-offer --data /data --liveness broken|ok
//! ```
//!
//! The lane runs it after `galata-notify`, for the same message. It never
//! stands between a message and Telegram: it is a step of its own, it gives
//! up after its time limit, and whatever happens to it the lane goes on.
//!
//! Where the voice service is, is the deployment's to say: `voice.json` in
//! the data directory, `{"url": "http://<host>:8795", "timeout_ms": 2000}`.
//! Without that file there is no voice service, and this does nothing. The
//! token is read from a file of its own (`/run/secrets/voice_token` unless
//! `--token-file` says otherwise), because the lane starts every tool with
//! an empty environment.
//!
//! `--liveness broken` offers "watcher broken" only when the `voice/broken`
//! flag is absent, then sets it; `--liveness ok` offers "recovered" only
//! when the flag is present, then clears it: as `galata-notify` does for
//! Telegram, so each is said once.
//!
//! Every offer's outcome is appended to `voice/offers.jsonl`: when, the
//! message's identifier, whether it was taken, and the error where it was
//! not. Nothing of the message itself.
//!
//! Exit codes: 0 offered, or nothing to offer; 1 not taken; 2 bad argument,
//! configuration or token file.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use galata_voice::{Offer, alerts};
use galata_watcher::alert::{Alert, Kind, Topic};
use galata_watcher::files;
use serde::Deserialize;
use serde_json::{Value, json};

const TOKEN_FILE: &str = "/run/secrets/voice_token";
const USAGE: &str = "usage: galata-voice-offer --data DIR (--alert < alert JSON | --liveness broken|ok) [--token-file PATH]";

/// Where the voice service is, as the deployment says.
#[derive(Deserialize)]
struct Voice {
    url: String,
    #[serde(default = "two_seconds")]
    timeout_ms: u64,
}

fn two_seconds() -> u64 {
    2000
}

#[derive(Deserialize, Default)]
struct Health {
    last_error: Option<String>,
}

enum Mode {
    Alert,
    Broken,
    Ok,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn parse_args() -> Result<(PathBuf, Mode, PathBuf), String> {
    let (mut data, mut mode, mut token_file) = (None, None, PathBuf::from(TOKEN_FILE));
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--data" => data = it.next().map(PathBuf::from),
            "--alert" => mode = Some(Mode::Alert),
            "--liveness" => {
                mode = Some(match it.next().as_deref() {
                    Some("broken") => Mode::Broken,
                    Some("ok") => Mode::Ok,
                    _ => return Err("--liveness is broken or ok".into()),
                })
            }
            "--token-file" => token_file = it.next().map(PathBuf::from).ok_or("--token-file needs a path")?,
            "--help" | "-h" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    Ok((data.ok_or(USAGE)?, mode.ok_or(USAGE)?, token_file))
}

/// The message to offer, or `None` where there is nothing to.
fn message(data: &Path, mode: &Mode, flag: &Path) -> Result<Option<Offer>, String> {
    let liveness = |id: String, kind: Kind, text: String| Offer { id, kind, topic: Topic::Ops, time_ms: now_ms(), text, alert: None };
    match mode {
        Mode::Ok if !flag.exists() => Ok(None),
        Mode::Broken if flag.exists() => Ok(None),
        Mode::Ok => Ok(Some(liveness(format!("liveness-ok-{}", now_ms()), Kind::HealthRecovered, "galata-watcher recovered: checks are succeeding again.".into()))),
        Mode::Broken => {
            let health: Health = files::read_json(&data.join("health.json")).ok().flatten().unwrap_or_default();
            let why = health.last_error.unwrap_or_else(|| "no error recorded".into());
            let text = format!("galata-watcher broken: 3 checks in a row failed. Last error: {why}");
            Ok(Some(liveness(format!("liveness-broken-{}", now_ms()), Kind::HealthFinding, text)))
        }
        Mode::Alert => {
            let mut printed = String::new();
            std::io::stdin().read_to_string(&mut printed).map_err(|e| format!("the alert is read from stdin: {e}"))?;
            let doc: Value = serde_json::from_str(&printed).map_err(|e| format!("the alert on stdin is not JSON: {e}"))?;
            let alert: Alert = serde_json::from_value(doc.clone()).map_err(|e| format!("the alert on stdin: {e}"))?;
            // The topic the alert was printed with; an older poll's alert
            // carries none, and its kind says it.
            let topic = doc["topic"].as_str().and_then(Topic::from_name).unwrap_or_else(|| alert.kind.topic());
            Ok(Some(Offer {
                id: alert.id.clone(),
                kind: alert.kind,
                topic,
                time_ms: alert.event_ms,
                text: alert.text.clone(),
                alert: alerts::is_alert(alert.kind).then_some(alert),
            }))
        }
    }
}

async fn offer(voice: &Voice, token: &str, message: &Offer) -> Result<(), String> {
    let client = reqwest::Client::builder().timeout(Duration::from_millis(voice.timeout_ms)).build().map_err(|_| "no HTTP client".to_string())?;
    let url = format!("{}/messages", voice.url.trim_end_matches('/'));
    let response = client.post(&url).bearer_auth(token).json(message).send().await.map_err(|e| {
        if e.is_timeout() {
            format!("no answer within {} ms", voice.timeout_ms)
        } else if e.is_connect() {
            "the voice service does not answer".to_string()
        } else {
            "the request failed".to_string()
        }
    })?;
    if response.status().is_success() { Ok(()) } else { Err(format!("the voice service answered {}", response.status().as_u16())) }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let (data, mode, token_file) = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    // Without `voice.json` there is no voice service to offer to.
    let voice: Voice = match files::read_json(&data.join("voice.json")) {
        Ok(Some(v)) => v,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let flag = data.join("voice").join("broken");
    let message = match message(&data, &mode, &flag) {
        Ok(Some(m)) => m,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let token = match std::fs::read_to_string(&token_file) {
        Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
        Ok(_) => {
            eprintln!("token file {} is empty", token_file.display());
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("token file {}: {}", token_file.display(), e.kind());
            return ExitCode::from(2);
        }
    };
    let outcome = offer(&voice, &token, &message).await;
    let line = match &outcome {
        Ok(()) => json!({"at_ms": now_ms(), "id": message.id, "ok": true}),
        Err(e) => json!({"at_ms": now_ms(), "id": message.id, "ok": false, "error": e}),
    };
    if let Err(e) = files::append_line(&data.join("voice").join("offers.jsonl"), &line) {
        eprintln!("voice/offers.jsonl: {e}");
    }
    match outcome {
        Ok(()) => {
            let flagged = match mode {
                Mode::Broken => std::fs::write(&flag, now_ms().to_string()),
                Mode::Ok => std::fs::remove_file(&flag),
                Mode::Alert => Ok(()),
            };
            if let Err(e) = flagged {
                eprintln!("voice/broken: {e}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("not taken: {e}");
            ExitCode::from(1)
        }
    }
}
