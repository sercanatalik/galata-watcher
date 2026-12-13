//! **The book's risk limits, told by Telegram** (`alert-risk-limit-changes`;
//! spec `risk-limits`).
//!
//! Each quarter hour, day and night, galata-markets' `/v1/risk` is asked
//! with the watcher's token, and each limit's state is read from
//! `measurement.limits`. galata-risk keeps the recovery band: a limit is back
//! `within` only at 95% of it, so the watcher adds none.
//! - **A set limit that changes state** is alerted once: breached (the figure,
//!   the limit and the largest factor), unmeasured (the first reason), or
//!   within again. The table is design D3.
//! - **A limit not set** is never alerted, and removing one says nothing.
//! - **With nothing saved**, each state is kept without an alert, except a
//!   limit already breached, which is alerted once.
//! - **No usable answer** judges nothing and keeps the saved states: galata-
//!   markets or galata-risk being down is the services check's to say.
//! - **A stale answer** is still judged, and its alerts state its age.
//! - The states are kept in `limits.json` only after the alerts are recorded,
//!   so a crash between the two repeats an alert rather than losing it.

use std::collections::BTreeMap;
use std::io;

use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::alert::{Alert, Kind};
use crate::check::{self, CheckError};
use crate::files::{self, Paths};
use crate::message::{Message, bold, code, italic, text};
use crate::risk::STALE_MS;

/// The state of one limit as last seen, and the measurement that set it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    /// `not_set`, `within`, `breached` or `unmeasured`.
    pub state: String,
    /// The measurement's time, microseconds since the epoch.
    #[serde(default)]
    pub measured_at: i64,
}

/// What this mode keeps between runs, in `limits.json`: each limit by name.
pub type Saved = BTreeMap<String, Seen>;

/// One limit as `/v1/risk` states it.
#[derive(Debug, Clone, PartialEq)]
pub enum LimitState {
    NotSet,
    Within { figure: f64, limit: f64 },
    Breached { figure: f64, limit: f64 },
    Unmeasured { reason: Option<(String, String)> },
}

impl LimitState {
    fn word(&self) -> &'static str {
        match self {
            LimitState::NotSet => "not_set",
            LimitState::Within { .. } => "within",
            LimitState::Breached { .. } => "breached",
            LimitState::Unmeasured { .. } => "unmeasured",
        }
    }
}

/// What is read of one answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub measured_at: i64,
    pub limits: BTreeMap<String, LimitState>,
    /// The factor with the largest share of VaR, and that share in percent.
    pub largest: Option<(String, f64)>,
}

/// Read `/v1/risk`'s answer: `None` when it states no limits, which judges
/// nothing.
pub fn read(answer: &Value) -> Option<Reading> {
    let m = &answer["measurement"];
    let stated = m["limits"].as_object()?;
    let measured_at = m["measured_at"].as_i64().unwrap_or(0);
    let mut limits = BTreeMap::new();
    for (name, s) in stated {
        let pair = || Some((s["figure"].as_f64()?, s["limit"].as_f64()?));
        let state = match s["state"].as_str() {
            Some("not_set") => LimitState::NotSet,
            Some("within") => match pair() {
                Some((figure, limit)) => LimitState::Within { figure, limit },
                None => continue,
            },
            Some("breached") => match pair() {
                Some((figure, limit)) => LimitState::Breached { figure, limit },
                None => continue,
            },
            Some("unmeasured") => LimitState::Unmeasured {
                reason: s["reasons"].as_array().and_then(|r| r.first()).map(|r| {
                    (
                        r["what"].as_str().unwrap_or("the book").to_string(),
                        r["why"].as_str().unwrap_or("no reason given").to_string(),
                    )
                }),
            },
            // A state this build does not know is not judged.
            _ => continue,
        };
        limits.insert(name.clone(), state);
    }
    let largest = m["factors"].as_array().and_then(|fs| {
        fs.iter()
            .filter_map(|f| Some((f["factor"].as_str()?.to_string(), f["share_pct"].as_f64()?)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    });
    Some(Reading {
        measured_at,
        limits,
        largest,
    })
}

/// What one run amounts to: the alerts to send, and the states to keep once
/// they are recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub alerts: Vec<Alert>,
    pub saved: Saved,
}

/// How a limit is named in a message.
pub fn title(name: &str) -> String {
    match name {
        "var_99" => "VaR limit".into(),
        "gross" => "Gross limit".into(),
        "factor_share" => "Concentration limit".into(),
        other => format!("{other} limit"),
    }
}

/// A figure as the limit states it: dollars, or a percentage for the
/// concentration limit.
fn figure(name: &str, v: f64) -> String {
    if name == "factor_share" {
        format!("{:.0}%", v.round())
    } else {
        crate::risk::dollars(v)
    }
}

/// The width of a line in the alert's quote.
const LINE: usize = 33;

/// `$1,200 of $1,000 (120%)`, as lines: the share goes on a line of its own
/// when it would make the first longer than [`LINE`].
fn against(name: &str, figure_v: f64, limit: f64, with_pct: bool) -> Vec<String> {
    let base = format!("{} of {}", figure(name, figure_v), figure(name, limit));
    if !(with_pct && limit > 0.0) {
        return vec![base];
    }
    let pct = Decimal::from_f64(figure_v / limit * 100.0).map_or(0.into(), |d| d.round());
    let joined = format!("{base} ({pct}%)");
    if joined.chars().count() <= LINE {
        vec![joined]
    } else {
        vec![base, format!("({pct}%)")]
    }
}

fn age_line(m: Message, measured_ms: u64, now_ms: u64) -> Message {
    let age = now_ms.saturating_sub(measured_ms);
    if age > STALE_MS {
        m.line(vec![italic(format!("measured {} min ago", age / 60_000))])
    } else {
        m
    }
}

/// The alert for a limit entering `to`; `None` when entering it says nothing.
fn alert_for(name: &str, to: &LimitState, reading: &Reading, now_ms: u64) -> Option<Alert> {
    let measured_ms = (reading.measured_at / 1000).max(0) as u64;
    let (kind, message) = match to {
        LimitState::Breached { figure: f, limit } => {
            let mut m = Message::new()
                .icon("🚨")
                .line(vec![bold(format!("{} breached", title(name)))]);
            for l in against(name, *f, *limit, true) {
                m = m.line(vec![code(l)]);
            }
            if let Some((factor, share)) = &reading.largest {
                m = m.line(vec![text(format!(
                    "largest: {factor} {:.0}%",
                    share.round()
                ))]);
            }
            (Kind::RiskLimitBreached, m)
        }
        LimitState::Within { figure: f, limit } => (
            Kind::RiskLimitRecovered,
            against(name, *f, *limit, false).into_iter().fold(
                Message::new()
                    .icon("✅")
                    .line(vec![bold(format!("{} within again", title(name)))]),
                |m, l| m.line(vec![code(l)]),
            ),
        ),
        LimitState::Unmeasured { reason } => {
            let mut m = Message::new()
                .icon("⚠️")
                .line(vec![bold(format!("{} unmeasured", title(name)))]);
            m = match reason {
                Some((what, why)) => m.line(vec![text(format!("{what}: {why}"))]),
                None => m.line(vec![text("no reason given")]),
            };
            (Kind::RiskLimitUnmeasured, m)
        }
        LimitState::NotSet => return None,
    };
    let message = age_line(message, measured_ms, now_ms);
    Some(
        Alert {
            id: format!("risk-limit-{name}-{}-{}", to.word(), reading.measured_at),
            kind,
            market: name.to_string(),
            side: None,
            size: None,
            price: None,
            event_ms: measured_ms,
            detected_ms: now_ms,
            late: false,
            text: String::new(),
            html: None,
            account: None,
            standing: None,
        }
        .with_message(&message),
    )
}

/// Whether moving from `before` (as saved; `None` or `not_set` when there
/// is none) to `now` is alerted (design D3).
fn alerted(before: Option<&str>, now: &LimitState) -> bool {
    let before = before.filter(|b| *b != "not_set");
    match (before, now) {
        (_, LimitState::NotSet) => false,
        (b, n) if b == Some(n.word()) => false,
        (None, LimitState::Breached { .. }) => true,
        (None, _) => false,
        (Some("within"), LimitState::Breached { .. }) => true,
        (Some("unmeasured"), LimitState::Breached { .. }) => true,
        (Some("breached"), LimitState::Within { .. }) => true,
        (Some("unmeasured"), LimitState::Within { .. }) => true,
        (Some("within" | "breached"), LimitState::Unmeasured { .. }) => true,
        // A saved state this build does not know: judged as nothing saved.
        (Some(_), LimitState::Breached { .. }) => true,
        (Some(_), _) => false,
    }
}

/// One run's answer judged against the saved states. **Pure.** `None` when
/// there is no usable answer: nothing is alerted and nothing is saved.
pub fn step(saved: &Saved, answer: Option<&Value>, now_ms: u64) -> Option<Outcome> {
    let reading = read(answer?)?;
    let mut alerts = Vec::new();
    let mut kept = Saved::new();
    for (name, now) in &reading.limits {
        let before = saved.get(name).map(|s| s.state.as_str());
        if alerted(before, now)
            && let Some(a) = alert_for(name, now, &reading, now_ms)
        {
            alerts.push(a);
        }
        kept.insert(
            name.clone(),
            Seen {
                state: now.word().to_string(),
                measured_at: reading.measured_at,
            },
        );
    }
    Some(Outcome {
        alerts,
        saved: kept,
    })
}

/// **When the limits were last read** (`watcher-config-api`, "Health
/// states when the risk limits were last read"): the last usable answer's
/// time, and the last error with its time. Kept in its own file, written on
/// every run; it changes nothing the check alerts or when.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReadHealth {
    pub last_read_ms: Option<u64>,
    pub last_error: Option<String>,
    pub last_error_ms: Option<u64>,
}

impl ReadHealth {
    /// After a run at `now_ms`: a usable answer moves the last read; an
    /// error is kept with its time, and the last read stays.
    pub fn after(mut self, now_ms: u64, read: Result<(), String>) -> ReadHealth {
        match read {
            Ok(()) => self.last_read_ms = Some(now_ms),
            Err(e) => {
                self.last_error = Some(e);
                self.last_error_ms = Some(now_ms);
            }
        }
        self
    }
}

/// Keep what this run's read came to beside the last one's.
fn record_read(paths: &Paths, now_ms: u64, read: Result<(), String>) -> io::Result<()> {
    let kept: ReadHealth = files::read_json(&paths.limits_read())?.unwrap_or_default();
    files::write_json(&paths.limits_read(), &kept.after(now_ms, read))
}

/// One quarter hour: ask `/v1/risk` and judge it. `Ok(None)` when no answer
/// could be had, which says nothing. Either way, what the read came to is
/// kept for `/health`.
pub async fn run(
    galata: &check::Markets,
    paths: &Paths,
    now_ms: u64,
) -> Result<Option<Outcome>, CheckError> {
    let client = galata.client()?;
    let saved: Saved = files::read_json(&paths.limits())?.unwrap_or_default();
    let answer = match client.get_json::<Value>("/v1/risk", &[]).await {
        Ok(a) => a,
        Err(e) => {
            eprintln!("risk limits: no answer: {e}");
            record_read(paths, now_ms, Err(format!("no answer: {e}")))?;
            return Ok(None);
        }
    };
    let outcome = step(&saved, Some(&answer), now_ms);
    let read = match &outcome {
        Some(_) => Ok(()),
        None => Err("the answer stated no limits".to_string()),
    };
    record_read(paths, now_ms, read)?;
    Ok(outcome)
}

/// Record the alerts, then keep the states.
pub fn commit(paths: &Paths, outcome: &Outcome) -> io::Result<()> {
    for a in &outcome.alerts {
        files::append_line(&paths.alerts(), a)?;
    }
    files::write_json(&paths.limits(), &outcome.saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn a_good_read_moves_the_last_read_and_a_failed_one_keeps_it() {
        let never = ReadHealth::default();
        assert_eq!(never.last_read_ms, None, "not read before the first read");
        let read = never.after(1_000, Ok(()));
        assert_eq!(read.last_read_ms, Some(1_000));
        assert_eq!(read.last_error, None);
        let failed = read.after(2_000, Err("no answer".into()));
        assert_eq!(failed.last_read_ms, Some(1_000), "the last good read is kept");
        assert_eq!(failed.last_error.as_deref(), Some("no answer"));
        assert_eq!(failed.last_error_ms, Some(2_000));
        let again = failed.after(3_000, Ok(()));
        assert_eq!(again.last_read_ms, Some(3_000));
        assert_eq!(again.last_error_ms, Some(2_000), "the last error stays stated");
    }

    #[test]
    fn each_run_keeps_its_read_in_its_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        record_read(&paths, 1_000, Ok(())).unwrap();
        record_read(&paths, 2_000, Err("no answer".into())).unwrap();
        let kept: ReadHealth = files::read_json(&paths.limits_read()).unwrap().unwrap();
        assert_eq!(kept.last_read_ms, Some(1_000));
        assert_eq!(kept.last_error_ms, Some(2_000));
        assert!(!paths.health().exists(), "health.json is the main check's alone");
    }

    // Placeholder figures only: never the real limit or book.
    const NOW: u64 = 1_797_000_000_000;
    const AT: i64 = 1_797_000_000_000_000 - 60_000_000;

    fn within(figure: f64, limit: f64) -> Value {
        json!({"state": "within", "figure": figure, "limit": limit})
    }
    fn breached(figure: f64, limit: f64) -> Value {
        json!({"state": "breached", "figure": figure, "limit": limit})
    }
    fn unmeasured(what: &str, why: &str) -> Value {
        json!({"state": "unmeasured", "limit": 100.0, "reasons": [{"what": what, "why": why}]})
    }
    fn not_set() -> Value {
        json!({"state": "not_set"})
    }

    /// An answer stating these limits, measured at `at`.
    fn answer(at: i64, var: Value, gross: Value) -> Value {
        json!({"measurement": {
            "measured_at": at,
            "var_99_usd": 1.0,
            "factors": [{"factor": "AAA", "share_pct": 21.4}, {"factor": "BBB", "share_pct": 61.6}],
            "limits": {"var_99": var, "gross": gross, "factor_share": not_set()}
        }})
    }

    fn saved(pairs: &[(&str, &str)]) -> Saved {
        pairs
            .iter()
            .map(|(n, s)| {
                (
                    n.to_string(),
                    Seen {
                        state: s.to_string(),
                        measured_at: 1,
                    },
                )
            })
            .collect()
    }

    fn texts(o: &Outcome) -> Vec<String> {
        o.alerts.iter().map(|a| a.text.clone()).collect()
    }

    #[test]
    fn a_breach_then_its_recovery_are_one_alert_each() {
        let before = saved(&[("var_99", "within"), ("gross", "not_set")]);
        let out = step(
            &before,
            Some(&answer(AT, breached(1200.0, 1000.0), not_set())),
            NOW,
        )
        .unwrap();
        assert_eq!(out.alerts.len(), 1);
        let a = &out.alerts[0];
        assert_eq!(
            (a.kind, a.kind.topic().name()),
            (Kind::RiskLimitBreached, "risk")
        );
        assert_eq!(
            a.text,
            "VaR limit breached\n$1,200 of $1,000 (120%)\nlargest: BBB 62%"
        );
        assert_eq!(a.id, format!("risk-limit-var_99-breached-{AT}"));
        assert_eq!(out.saved["var_99"].state, "breached");

        let out = step(
            &out.saved,
            Some(&answer(AT + 1, within(900.0, 1000.0), not_set())),
            NOW,
        )
        .unwrap();
        assert_eq!(texts(&out), vec!["VaR limit within again\n$900 of $1,000"]);
        assert_eq!(out.alerts[0].kind, Kind::RiskLimitRecovered);
    }

    #[test]
    fn no_repeat_while_it_stays_breached() {
        let before = saved(&[("var_99", "breached")]);
        for f in [1100.0, 1300.0, 1050.0] {
            let out = step(
                &before,
                Some(&answer(AT, breached(f, 1000.0), not_set())),
                NOW,
            )
            .unwrap();
            assert!(out.alerts.is_empty(), "{f}");
        }
    }

    #[test]
    fn a_breach_at_any_hour_is_alerted() {
        // Night in any zone: the mode has no quiet hours.
        let night = 1_797_044_400_000; // 03:00 UTC
        let out = step(
            &saved(&[("var_99", "within")]),
            Some(&answer(
                night as i64 * 1000,
                breached(1200.0, 1000.0),
                not_set(),
            )),
            night,
        )
        .unwrap();
        assert_eq!(out.alerts.len(), 1);
    }

    #[test]
    fn unmeasured_names_the_first_reason() {
        let out = step(
            &saved(&[("var_99", "within")]),
            Some(&answer(
                AT,
                unmeasured("XYZ", "no daily history"),
                not_set(),
            )),
            NOW,
        )
        .unwrap();
        assert_eq!(
            texts(&out),
            vec!["VaR limit unmeasured\nXYZ: no daily history"]
        );
        assert_eq!(out.alerts[0].kind, Kind::RiskLimitUnmeasured);
        // Measured again: within again.
        let out = step(
            &out.saved,
            Some(&answer(AT, within(500.0, 1000.0), not_set())),
            NOW,
        )
        .unwrap();
        assert_eq!(out.alerts[0].kind, Kind::RiskLimitRecovered);
    }

    #[test]
    fn a_limit_not_set_never_alerts_and_its_removal_says_nothing() {
        let out = step(
            &saved(&[("var_99", "breached")]),
            Some(&answer(AT, not_set(), not_set())),
            NOW,
        )
        .unwrap();
        assert!(out.alerts.is_empty());
        assert_eq!(out.saved["var_99"].state, "not_set");
        // Set again, within: as nothing saved.
        let out = step(
            &out.saved,
            Some(&answer(AT, within(10.0, 1000.0), not_set())),
            NOW,
        )
        .unwrap();
        assert!(out.alerts.is_empty());
    }

    #[test]
    fn the_first_run_alerts_only_a_standing_breach() {
        let out = step(
            &Saved::new(),
            Some(&answer(AT, within(500.0, 1000.0), breached(3000.0, 2000.0))),
            NOW,
        )
        .unwrap();
        assert_eq!(
            texts(&out),
            vec!["Gross limit breached\n$3,000 of $2,000 (150%)\nlargest: BBB 62%"]
        );
        assert_eq!(out.saved["var_99"].state, "within");
        assert_eq!(out.saved["gross"].state, "breached");
        // Nothing saved and unmeasured: kept silently.
        let out = step(
            &Saved::new(),
            Some(&answer(AT, unmeasured("XYZ", "none"), not_set())),
            NOW,
        )
        .unwrap();
        assert!(out.alerts.is_empty());
    }

    #[test]
    fn no_answer_judges_nothing_and_keeps_the_saved_states() {
        let before = saved(&[("var_99", "breached")]);
        assert!(step(&before, None, NOW).is_none());
        assert!(
            step(
                &before,
                Some(&json!({"measurement": {"var_99_usd": 1.0}})),
                NOW
            )
            .is_none(),
            "no limits stated"
        );
        assert!(step(&before, Some(&json!("busy")), NOW).is_none());
    }

    #[test]
    fn a_stale_answer_is_judged_and_states_its_age() {
        let old = AT - 40 * 60 * 1_000_000;
        let out = step(
            &saved(&[("var_99", "within")]),
            Some(&answer(old, breached(1200.0, 1000.0), not_set())),
            NOW,
        )
        .unwrap();
        assert!(
            out.alerts[0].text.ends_with("\nmeasured 41 min ago"),
            "{}",
            out.alerts[0].text
        );
    }

    #[test]
    fn concentration_reads_in_percent_and_every_line_fits_the_quote() {
        let a = json!({"measurement": {"measured_at": AT, "factors": [], "limits": {
            "factor_share": {"state": "breached", "figure": 61.6, "limit": 50.0}}}});
        let out = step(&saved(&[("factor_share", "within")]), Some(&a), NOW).unwrap();
        assert_eq!(
            texts(&out),
            vec!["Concentration limit breached\n62% of 50% (123%)"]
        );
        let big = step(
            &saved(&[("gross", "within")]),
            Some(&answer(
                AT,
                not_set(),
                breached(123_456_789.0, 99_999_999.0),
            )),
            NOW,
        )
        .unwrap();
        for line in big.alerts[0].text.lines() {
            assert!(line.chars().count() <= 33, "{line}");
        }
    }

    #[test]
    fn a_message_states_no_account_or_balance() {
        let out = step(
            &saved(&[("var_99", "within")]),
            Some(&answer(AT, breached(1200.0, 1000.0), not_set())),
            NOW,
        )
        .unwrap();
        for word in ["balance", "equity", "0x", "/"] {
            assert!(!out.alerts[0].text.contains(word), "{word}");
        }
        assert!(
            out.alerts[0]
                .html
                .as_deref()
                .is_some_and(|h| h.contains("<b>VaR limit breached</b>"))
        );
    }

    /// galata-markets on 127.0.0.1 answering every ask with one body.
    async fn markets(body: Arc<Mutex<(u16, String)>>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let (status, body) = body.lock().unwrap().clone();
                let r = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(r.as_bytes()).await;
            }
        });
        url
    }

    fn volume(url: &str) -> (tempfile::TempDir, Paths, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let config =
            json!({"telegram_chat": "12345", "near_liquidation_pct": "15", "markets_url": url});
        std::fs::write(dir.path().join("config.json"), config.to_string()).unwrap();
        let token = dir.path().join("token");
        std::fs::write(&token, "t").unwrap();
        let paths = Paths::new(dir.path());
        (dir, paths, token)
    }

    async fn quarter(galata: &check::Markets, paths: &Paths, now: u64) -> Option<Vec<Alert>> {
        let out = run(galata, paths, now).await.unwrap()?;
        commit(paths, &out).unwrap();
        Some(out.alerts)
    }

    #[tokio::test]
    async fn a_breached_answer_is_alerted_once_recorded_and_kept() {
        let body = Arc::new(Mutex::new((
            200,
            answer(AT, breached(1200.0, 1000.0), not_set()).to_string(),
        )));
        let url = markets(body.clone()).await;
        let (_dir, paths, token) = volume(&url);
        let galata = check::Markets::new(&paths, &token);

        let first = quarter(&galata, &paths, NOW).await.unwrap();
        assert_eq!(
            first.len(),
            1,
            "a breach with nothing saved is alerted once"
        );
        let kept: Saved = files::read_json(&paths.limits()).unwrap().unwrap();
        assert_eq!(kept["var_99"].state, "breached");
        let history = std::fs::read_to_string(paths.alerts()).unwrap();
        assert_eq!(history.lines().count(), 1);

        assert!(
            quarter(&galata, &paths, NOW + 900_000)
                .await
                .unwrap()
                .is_empty(),
            "said once"
        );

        // No answer: nothing judged, the breach still remembered.
        *body.lock().unwrap() = (503, "busy".into());
        assert!(quarter(&galata, &paths, NOW + 1_800_000).await.is_none());
        let kept: Saved = files::read_json(&paths.limits()).unwrap().unwrap();
        assert_eq!(kept["var_99"].state, "breached");
    }
}
