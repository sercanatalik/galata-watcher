//! The deployment's health, told by Telegram (`add-service-health-monitoring`,
//! design D8; spec `service-health-alerts`).
//!
//! Each minute galata-markets' `/v1/health` is asked at the configuration's
//! `markets_url`. It needs no token: galata-markets is on the tailnet only.
//! - **A finding whose identity is new** is alerted once.
//! - **An alerted finding that is gone** is recovered once.
//! - **Both survive a restart**, in `services.json`. That file is written
//!   after the alerts are printed, so a crash between the two sends one again
//!   rather than losing it.
//! - **Three asks in a row with no judgement** are said once, and the next
//!   answer once. While health cannot be read, nothing is alerted or
//!   recovered.
//! - **More than [`BURST`] new findings at once** are one message.
//! - **A finding of kind [`NOTE_KIND`] is a statement, not a fault**: a
//!   position on an algo account adopted as the hand's. It is said once, as
//!   itself and never in a burst, and nothing is said when it goes.
//! - **A finding of kind [`RESYNC_KIND`] is a statement too, and an algo's
//!   matter** (`alert-on-algo-resync`): an algo's position in an instrument
//!   only it trades was set to the venue's. It is said once per identity in
//!   the algos topic, never in ops, and nothing is said when it goes. With
//!   no algos topic it is recorded as unrouted and not printed.

use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::alert::{Alert, Kind, Topic, utc};
use crate::check::{self, CheckError};
use crate::files::{self, Paths};
use crate::message::{Message, bold, code, text};

/// More new findings than this in one judgement are sent as one message.
pub const BURST: usize = 5;
/// Asks in a row with no judgement before it is said.
pub const UNREADABLE_AFTER: u32 = 3;
/// The kind of a finding that states something and reports no fault
/// (`adopt-hand-positions-on-algo-accounts`): health lowers no state for it.
pub const NOTE_KIND: &str = "adopted";
/// The kind of a statement that an algo's position was resynced to the
/// venue's (`alert-on-algo-resync`): no fault either, and said in the algos
/// topic. Its identity ends in the resync's time, so a later resync of the
/// same instrument is a new statement.
pub const RESYNC_KIND: &str = "resynced";
/// How long one ask may take.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(20);

/// The judgement, as galata-markets serves it: what is read of it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Judgement {
    pub at_micros: i64,
    pub services: Vec<ServiceHealth>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ServiceHealth {
    pub service: String,
    #[serde(default)]
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Finding {
    pub id: String,
    /// What kind of fact; absent from a judgement older than the field.
    #[serde(default)]
    pub kind: String,
    pub observed: String,
    pub expected: String,
}

/// What this mode remembers between asks, in `services.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ServicesState {
    /// Each finding alerted and not yet recovered, by identity.
    #[serde(default)]
    pub alerted: BTreeMap<String, Alerted>,
    /// Asks in a row that got no judgement.
    #[serde(default)]
    pub failures: u32,
    /// Whether "health cannot be read" is out and not yet answered.
    #[serde(default)]
    pub unreadable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alerted {
    pub service: String,
    pub observed: String,
    pub at_ms: u64,
    /// Whether it was a statement and no fault: no recovery is said for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub note: bool,
}

/// What one ask amounts to: the alerts to send, and the state to keep once
/// they are out.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub alerts: Vec<Alert>,
    /// Algo messages made while no algos topic is configured: recorded in
    /// the alert history as unrouted and never printed, so that none reaches
    /// General. Filled by [`run`]; [`step`] leaves it empty.
    pub unrouted: Vec<Alert>,
    pub state: ServicesState,
}

fn health_alert(id: String, kind: Kind, service: &str, now_ms: u64, message: &Message) -> Alert {
    Alert {
        id,
        kind,
        market: service.to_string(),
        side: None,
        size: None,
        price: None,
        event_ms: now_ms,
        detected_ms: now_ms,
        late: false,
        text: String::new(),
        html: None,
        account: None,
        standing: None,
    }
    .with_message(message)
}

/// One ask's result, judged against what was said before. **Pure**: the
/// caller prints the alerts, then keeps the state.
pub fn step(before: &ServicesState, asked: Result<Judgement, String>, now_ms: u64) -> Outcome {
    let mut state = before.clone();
    let mut alerts = Vec::new();
    let judgement = match asked {
        Ok(judgement) => judgement,
        Err(error) => {
            state.failures = state.failures.saturating_add(1);
            if state.failures >= UNREADABLE_AFTER && !state.unreadable {
                state.unreadable = true;
                let message = Message::new()
                    .icon("⚠️")
                    .line(vec![bold("The deployment's health cannot be read")])
                    .line(vec![text(format!("{UNREADABLE_AFTER} asks in a row went unanswered; the last: ")), code(error)]);
                alerts.push(health_alert(
                    format!("health-unreadable-{now_ms}"),
                    Kind::HealthUnreadable,
                    "galata-markets",
                    now_ms,
                    &message,
                ));
            }
            return Outcome { alerts, unrouted: Vec::new(), state };
        }
    };
    state.failures = 0;
    if state.unreadable {
        state.unreadable = false;
        let message = Message::new()
            .icon("✅")
            .line(vec![bold("The deployment's health can be read again")]);
        alerts.push(health_alert(
            format!("health-readable-{now_ms}"),
            Kind::HealthReadable,
            "galata-markets",
            now_ms,
            &message,
        ));
    }

    let now: BTreeMap<&str, (&str, &Finding)> = judgement
        .services
        .iter()
        .flat_map(|s| s.findings.iter().map(move |f| (f.id.as_str(), (s.service.as_str(), f))))
        .collect();

    // New: in the judgement, not yet said.
    let new: Vec<(&str, &Finding)> = now
        .iter()
        .filter(|(id, _)| !state.alerted.contains_key(**id))
        .map(|(_, (service, f))| (*service, *f))
        .collect();
    // A statement is said as itself, whatever else is new.
    let (resyncs, new_health): (Vec<_>, Vec<_>) = new.iter().copied().partition(|(_, f)| f.kind == RESYNC_KIND);
    let (notes, faults): (Vec<_>, Vec<_>) = new_health.into_iter().partition(|(_, f)| f.kind == NOTE_KIND);
    // A resync is the algo's matter: its own kind, in the algos topic.
    for (service, f) in &resyncs {
        let message = Message::new()
            .icon("ℹ️")
            .line(vec![bold("Algo position resynced")])
            .line(vec![text(f.observed.clone())]);
        alerts.push(health_alert(
            format!("algo-resync-{}", f.id),
            Kind::AlgoResync,
            service,
            now_ms,
            &message,
        ));
    }
    for (service, f) in &notes {
        let message = Message::new()
            .icon("ℹ️")
            .line(vec![bold(service.to_string())])
            .line(vec![text(f.observed.clone())]);
        alerts.push(health_alert(
            format!("health-{}-{now_ms}", f.id),
            Kind::HealthFinding,
            service,
            now_ms,
            &message,
        ));
    }
    if faults.len() > BURST {
        let message = faults.iter().fold(
            Message::new()
                .icon("🔴")
                .line(vec![bold(format!("{} services findings at once", faults.len()))]),
            |m, (service, f)| m.line(vec![bold(service.to_string()), text(format!(": {} (expected {})", f.observed, f.expected))]),
        );
        alerts.push(health_alert(
            format!("health-burst-{now_ms}"),
            Kind::HealthFinding,
            "",
            now_ms,
            &message,
        ));
    } else {
        for (service, f) in &faults {
            let message = Message::new()
                .icon("🔴")
                .line(vec![bold(service.to_string())])
                .line(vec![text(f.observed.clone())])
                .line(vec![text(format!("expected {}", f.expected))]);
            alerts.push(health_alert(
                format!("health-{}-{now_ms}", f.id),
                Kind::HealthFinding,
                service,
                now_ms,
                &message,
            ));
        }
    }
    for (service, f) in new {
        state.alerted.insert(
            f.id.clone(),
            Alerted {
                service: service.to_string(),
                observed: f.observed.clone(),
                at_ms: now_ms,
                note: f.kind == NOTE_KIND || f.kind == RESYNC_KIND,
            },
        );
    }

    // Recovered: said, and no longer in the judgement.
    let gone: Vec<String> = state
        .alerted
        .keys()
        .filter(|id| !now.contains_key(id.as_str()))
        .cloned()
        .collect();
    for id in gone {
        let Some(said) = state.alerted.remove(&id) else {
            continue;
        };
        if said.note {
            // The hand closed its position, or a resync's statement ran
            // out: nothing was wrong, nothing recovers.
            continue;
        }
        let message = Message::new()
            .icon("✅")
            .line(vec![bold(format!("{} recovered", said.service))])
            .line(vec![text(format!("No longer: {}", said.observed))])
            .line(vec![text(format!("Said at {}", utc(said.at_ms)))]);
        alerts.push(health_alert(
            format!("health-recovered-{id}-{}", said.at_ms),
            Kind::HealthRecovered,
            &said.service,
            now_ms,
            &message,
        ));
    }
    Outcome { alerts, unrouted: Vec::new(), state }
}

/// Ask galata-markets for the deployment's health.
pub async fn ask(markets_url: &str) -> Result<Judgement, String> {
    let url = format!("{}/v1/health", markets_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(ASK_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let response = client.get(&url).send().await.map_err(|e| e.without_url().to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("galata-markets answered {status}"));
    }
    response
        .json::<Judgement>()
        .await
        .map_err(|e| format!("the judgement could not be read: {}", e.without_url()))
}

/// One minute's ask: `None` where no `markets_url` is configured, so the flow
/// is quiet until it is.
pub async fn run(paths: &Paths, now_ms: u64) -> Result<Option<Outcome>, CheckError> {
    let config = check::load_config(paths)?;
    let Some(url) = config.markets_url.as_deref().filter(|u| !u.is_empty()) else {
        return Ok(None);
    };
    let before: ServicesState = files::read_json(&paths.services())
        ?
        .unwrap_or_default();
    let mut outcome = step(&before, ask(url).await, now_ms);
    // No algos topic, no algo message (`add-algo-trade-alerts`, design D5):
    // it is still counted as said, so the topic set later replays nothing.
    if !config.telegram_topics.contains_key(&Topic::Algos) {
        let (unrouted, alerts) = outcome.alerts.into_iter().partition(|a| a.kind.topic() == Topic::Algos);
        outcome.alerts = alerts;
        outcome.unrouted = unrouted;
    }
    Ok(Some(outcome))
}

/// Keep what was said, once it is out, and record what had no topic.
pub fn commit(paths: &Paths, outcome: &Outcome) -> io::Result<()> {
    for a in &outcome.unrouted {
        let mut line = serde_json::to_value(a).map_err(io::Error::other)?;
        line["unrouted"] = serde_json::json!(true);
        files::append_line(&paths.alerts(), &line)?;
    }
    files::write_json(&paths.services(), &outcome.state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const NOW: u64 = 1_795_790_000_000;

    /// galata-markets on 127.0.0.1: one answer for every ask, which a test
    /// changes between asks; and the asks counted.
    struct Markets {
        url: String,
        answer: Arc<Mutex<(u16, String)>>,
        asked: Arc<Mutex<u32>>,
    }

    impl Markets {
        async fn serving(body: &str) -> Markets {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let answer = Arc::new(Mutex::new((200, body.to_string())));
            let asked = Arc::new(Mutex::new(0));
            let (a, n) = (answer.clone(), asked.clone());
            tokio::spawn(async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else { return };
                    let mut buf = [0u8; 4096];
                    let _ = socket.read(&mut buf).await;
                    *n.lock().unwrap() += 1;
                    let (status, body) = a.lock().unwrap().clone();
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                }
            });
            Markets { url, answer, asked }
        }

        fn answer(&self, status: u16, body: &str) {
            *self.answer.lock().unwrap() = (status, body.to_string());
        }
    }

    /// A data volume whose configuration names galata-markets at `url`.
    fn volume(url: Option<&str>) -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let mut config = serde_json::json!({
            "telegram_chat": "12345",
            "near_liquidation_pct": "15"
        });
        if let Some(url) = url {
            config["markets_url"] = url.into();
        }
        std::fs::write(dir.path().join("config.json"), config.to_string()).unwrap();
        let paths = Paths::new(dir.path());
        (dir, paths)
    }

    /// A judgement holding these findings, each `(service, id, observed)`.
    fn judgement(findings: &[(&str, &str, &str)]) -> String {
        let mut services: BTreeMap<&str, Vec<serde_json::Value>> = BTreeMap::new();
        for (service, id, observed) in findings {
            services.entry(service).or_default().push(serde_json::json!({
                "id": id, "kind": "k", "observed": observed, "expected": "well"
            }));
        }
        serde_json::json!({
            "at_micros": 1, "state": if findings.is_empty() { "well" } else { "warning" },
            "services": services.into_iter().map(|(s, f)| serde_json::json!({
                "service": s, "state": "warning", "reported_at_micros": 1, "findings": f
            })).collect::<Vec<_>>()
        })
        .to_string()
    }

    const HELD: (&str, &str, &str) = (
        "ledger:derive-xyz",
        "ledger:derive-xyz/held",
        "ledger:derive-xyz is held for a rate refusal until 2026-11-27 14:33:23 UTC",
    );

    /// One minute: run, print (here: return), keep.
    async fn minute(paths: &Paths, now: u64) -> Vec<Alert> {
        let outcome = run(paths, now).await.unwrap().expect("configured");
        commit(paths, &outcome).unwrap();
        outcome.alerts
    }

    #[tokio::test]
    async fn a_minute_asks_the_health_endpoint_once_and_unconfigured_asks_nothing() {
        let markets = Markets::serving(&judgement(&[])).await;
        let (_dir, paths) = volume(Some(&markets.url));
        assert!(minute(&paths, NOW).await.is_empty());
        assert_eq!(*markets.asked.lock().unwrap(), 1);

        let (_dir, quiet) = volume(None);
        assert!(run(&quiet, NOW).await.unwrap().is_none(), "no markets_url: quiet");
    }

    #[tokio::test]
    async fn a_held_venue_is_alerted_once_and_its_recovery_once() {
        let markets = Markets::serving(&judgement(&[HELD])).await;
        let (_dir, paths) = volume(Some(&markets.url));

        let first = minute(&paths, NOW).await;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].kind, Kind::HealthFinding);
        assert_eq!(first[0].market, "ledger:derive-xyz");
        assert!(first[0].text.contains("held for a rate refusal until 2026-11-27 14:33:23 UTC"), "{}", first[0].text);
        assert!(first[0].html.as_deref().is_some_and(|h| h.contains("<b>")), "sent in HTML, as other alerts");

        // A minute later, still held: nothing.
        assert!(minute(&paths, NOW + 60_000).await.is_empty());

        // Cleared: one recovery, naming the service and the fact.
        markets.answer(200, &judgement(&[]));
        let recovered = minute(&paths, NOW + 120_000).await;
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].kind, Kind::HealthRecovered);
        assert!(recovered[0].text.contains("ledger:derive-xyz recovered"), "{}", recovered[0].text);
        assert!(recovered[0].text.contains("held for a rate refusal"), "{}", recovered[0].text);
        assert!(minute(&paths, NOW + 180_000).await.is_empty(), "said once");
    }

    /// A judgement of one service that is well and states one adoption.
    fn adopted() -> String {
        serde_json::json!({
            "at_micros": 1, "state": "well",
            "services": [{
                "service": "exec:example", "state": "well", "reported_at_micros": 1,
                "findings": [{
                    "id": "exec:example/adopted/acct_s1/SOL", "kind": "adopted",
                    "observed": "on acct_s1, a SOL position no algo holds was adopted as the hand's at 2026-12-05 21:00:00 UTC: no order was sent",
                    "expected": "nothing to do: the algos trade the coin beside it",
                }],
            }]
        })
        .to_string()
    }

    #[tokio::test]
    async fn an_adoption_is_said_once_across_a_restart_and_nothing_when_it_goes() {
        let markets = Markets::serving(&adopted()).await;
        let (dir, paths) = volume(Some(&markets.url));

        let first = minute(&paths, NOW).await;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].kind, Kind::HealthFinding, "routed as health messages are");
        assert_eq!(first[0].market, "exec:example");
        // The plain and the HTML texts say the same words.
        let html = first[0].html.clone().unwrap();
        for words in ["exec:example", "acct_s1", "SOL", "adopted as the hand's", "no order was sent"] {
            assert!(first[0].text.contains(words), "{words}: {}", first[0].text);
            assert!(html.contains(words) || html.contains(&words.replace('\'', "&#39;")), "{words}: {html}");
        }
        assert!(!first[0].text.contains("🔴") && !first[0].text.contains("expected"), "{}", first[0].text);

        // It stands, and the watcher restarts: nothing more.
        assert!(minute(&paths, NOW + 60_000).await.is_empty());
        let again = Paths::new(dir.path());
        assert!(minute(&again, NOW + 120_000).await.is_empty());

        // The hand closes its position: nothing recovers, and it is forgotten.
        markets.answer(200, &judgement(&[]));
        assert!(minute(&again, NOW + 180_000).await.is_empty());
        let kept: ServicesState = files::read_json(&again.services()).unwrap().unwrap();
        assert!(kept.alerted.is_empty());
    }

    /// A judgement of one service that is well and states these resyncs of
    /// `a1`'s GOLD, each by its time in ms, beside these other findings.
    fn resynced(times: &[u64], faults: &[(&str, &str)]) -> String {
        let mut findings: Vec<serde_json::Value> = times
            .iter()
            .map(|t| {
                serde_json::json!({
                    "id": format!("exec:example/resynced/acct_s1/GOLD/{t}"), "kind": "resynced",
                    "observed": "on acct_s1, a1's GOLD position was set to the venue's after a hand fill at 2026-12-05 21:00:00 UTC: no order was sent",
                    "expected": "nothing to do: a1 trades on from the venue's position",
                })
            })
            .collect();
        findings.extend(faults.iter().map(|(id, observed)| serde_json::json!({"id": id, "kind": "fault", "observed": observed, "expected": "well"})));
        serde_json::json!({
            "at_micros": 1, "state": "well",
            "services": [{"service": "exec:example", "state": "well", "reported_at_micros": 1, "findings": findings}]
        })
        .to_string()
    }

    /// A volume whose configuration names the algos topic.
    fn volume_with_algos(url: &str) -> (tempfile::TempDir, Paths) {
        let (dir, paths) = volume(Some(url));
        set_algos_topic(&paths);
        (dir, paths)
    }

    fn set_algos_topic(paths: &Paths) {
        let at = paths.config();
        let mut config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&at).unwrap()).unwrap();
        config["telegram_topics"] = serde_json::json!({"algos": 77});
        std::fs::write(&at, config.to_string()).unwrap();
    }

    #[tokio::test]
    async fn a_resync_is_one_algo_message_said_once_across_a_restart() {
        let markets = Markets::serving(&resynced(&[1_000], &[])).await;
        let (dir, paths) = volume_with_algos(&markets.url);

        let first = minute(&paths, NOW).await;
        assert_eq!(first.len(), 1);
        assert_eq!((first[0].kind, first[0].kind.topic()), (Kind::AlgoResync, Topic::Algos));
        let html = first[0].html.clone().unwrap();
        for words in ["acct_s1", "a1's GOLD", "after a hand fill", "2026-12-05 21:00:00 UTC", "no order was sent"] {
            assert!(first[0].text.contains(words), "{words}: {}", first[0].text);
            assert!(html.contains(words) || html.contains(&words.replace('\'', "&#39;")), "{words}: {html}");
        }
        assert!(!first[0].text.contains("🔴") && !first[0].text.contains("expected"), "{}", first[0].text);
        assert!(first[0].size.is_none() && first[0].price.is_none(), "no size, no price");

        // It stands for an hour, and the watcher restarts: nothing more.
        assert!(minute(&paths, NOW + 60_000).await.is_empty());
        let again = Paths::new(dir.path());
        assert!(minute(&again, NOW + 3_600_000).await.is_empty());

        // The statement goes: nothing recovers, and it is forgotten.
        markets.answer(200, &judgement(&[]));
        assert!(minute(&again, NOW + 3_660_000).await.is_empty());
        let kept: ServicesState = files::read_json(&again.services()).unwrap().unwrap();
        assert!(kept.alerted.is_empty());
    }

    #[tokio::test]
    async fn a_newer_resync_of_the_same_instrument_is_one_more_message() {
        let markets = Markets::serving(&resynced(&[1_000], &[])).await;
        let (_dir, paths) = volume_with_algos(&markets.url);
        assert_eq!(minute(&paths, NOW).await.len(), 1);

        // Health states the newest only: the old identity goes, silently.
        markets.answer(200, &resynced(&[2_000], &[]));
        let second = minute(&paths, NOW + 60_000).await;
        assert_eq!(second.len(), 1, "{second:?}");
        assert_eq!(second[0].kind, Kind::AlgoResync);
        assert_ne!(second[0].id, "algo-resync-exec:example/resynced/acct_s1/GOLD/1000");
        assert!(minute(&paths, NOW + 120_000).await.is_empty());
    }

    #[tokio::test]
    async fn a_resync_beside_a_fault_is_no_ops_message_and_never_in_a_burst() {
        let markets = Markets::serving(&resynced(&[1_000], &[("exec:example/x", "the account stream is down")])).await;
        let (_dir, paths) = volume_with_algos(&markets.url);
        let out = minute(&paths, NOW).await;
        assert_eq!(out.len(), 2, "{out:?}");
        let ops: Vec<&Alert> = out.iter().filter(|a| a.kind.topic() == Topic::Ops).collect();
        assert_eq!(ops.len(), 1);
        assert!(ops[0].text.contains("the account stream is down") && !ops[0].text.contains("GOLD"), "{}", ops[0].text);

        // Five faults and a resync: no burst, and the resync as itself.
        let finding = |id: &str, kind: &str| Finding { id: id.into(), kind: kind.into(), observed: format!("{id} observed"), expected: "well".into() };
        let mut findings: Vec<Finding> = (0..BURST).map(|n| finding(&format!("s/fault/{n}"), "k")).collect();
        findings.push(finding("s/resynced/acct_s1/GOLD/1", RESYNC_KIND));
        let asked = Judgement { at_micros: 1, services: vec![ServiceHealth { service: "s".into(), findings }] };
        let out = step(&ServicesState::default(), Ok(asked), NOW);
        assert_eq!(out.alerts.len(), BURST + 1);
        assert!(out.alerts.iter().all(|a| !a.text.contains("at once")));
        assert_eq!(out.alerts.iter().filter(|a| a.kind == Kind::AlgoResync).count(), 1);
    }

    #[tokio::test]
    async fn without_an_algos_topic_a_resync_is_unrouted_and_never_sent_later() {
        let markets = Markets::serving(&resynced(&[1_000], &[])).await;
        let (_dir, paths) = volume(Some(&markets.url));

        let outcome = run(&paths, NOW).await.unwrap().expect("configured");
        assert!(outcome.alerts.is_empty(), "nothing is printed: {:?}", outcome.alerts);
        assert_eq!(outcome.unrouted.len(), 1);
        commit(&paths, &outcome).unwrap();
        let history = std::fs::read_to_string(paths.alerts()).unwrap();
        let lines: Vec<serde_json::Value> = history.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 1, "{history}");
        assert_eq!((&lines[0]["unrouted"], &lines[0]["kind"]), (&serde_json::json!(true), &serde_json::json!("algo_resync")));

        // The topic is set afterwards: the old resync is not sent.
        set_algos_topic(&paths);
        assert!(minute(&paths, NOW + 60_000).await.is_empty());
    }

    #[tokio::test]
    async fn a_resync_still_stated_when_health_answers_again_is_sent_once() {
        let markets = Markets::serving("").await;
        markets.answer(503, "");
        let (_dir, paths) = volume_with_algos(&markets.url);
        for n in 0..2 {
            assert!(minute(&paths, NOW + n * 60_000).await.is_empty(), "unreadable: nothing about a resync");
        }
        markets.answer(200, &resynced(&[1_000], &[]));
        let out = minute(&paths, NOW + 120_000).await;
        assert_eq!(out.iter().filter(|a| a.kind == Kind::AlgoResync).count(), 1, "{out:?}");
        assert!(minute(&paths, NOW + 180_000).await.is_empty());
    }

    #[test]
    fn adoptions_are_said_apart_from_a_burst_of_faults() {
        let finding = |id: &str, kind: &str| Finding {
            id: id.into(),
            kind: kind.into(),
            observed: format!("{id} observed"),
            expected: "well".into(),
        };
        let mut findings: Vec<Finding> = (0..BURST).map(|n| finding(&format!("s/fault/{n}"), "k")).collect();
        findings.push(finding("s/adopted/acct_s1/SOL", NOTE_KIND));
        let asked = Judgement {
            at_micros: 1,
            services: vec![ServiceHealth { service: "s".into(), findings }],
        };
        let out = step(&ServicesState::default(), Ok(asked), NOW);
        // Five faults and a statement: six messages, no burst.
        assert_eq!(out.alerts.len(), BURST + 1);
        assert!(out.alerts.iter().all(|a| !a.text.contains("at once")));
    }

    #[tokio::test]
    async fn a_restart_does_not_say_a_finding_again() {
        let markets = Markets::serving(&judgement(&[HELD])).await;
        let (_dir, paths) = volume(Some(&markets.url));
        assert_eq!(minute(&paths, NOW).await.len(), 1);
        // A new process: only the data volume carries over.
        let again = Paths::new(_dir.path());
        assert!(minute(&again, NOW + 60_000).await.is_empty());
    }

    #[tokio::test]
    async fn a_failure_between_seeing_and_keeping_says_it_again() {
        let markets = Markets::serving(&judgement(&[HELD])).await;
        let (_dir, paths) = volume(Some(&markets.url));
        // Seen, and the process stopped before keeping it.
        let lost = run(&paths, NOW).await.unwrap().unwrap();
        assert_eq!(lost.alerts.len(), 1);
        assert_eq!(minute(&paths, NOW + 60_000).await.len(), 1, "alerted again, not lost");
    }

    #[tokio::test]
    async fn an_unanswering_endpoint_is_said_once_and_its_return_once() {
        let markets = Markets::serving(&judgement(&[HELD])).await;
        let (_dir, paths) = volume(Some(&markets.url));
        assert_eq!(minute(&paths, NOW).await.len(), 1);

        markets.answer(503, "busy");
        assert!(minute(&paths, NOW + 60_000).await.is_empty());
        assert!(minute(&paths, NOW + 120_000).await.is_empty());
        let third = minute(&paths, NOW + 180_000).await;
        assert_eq!(third.len(), 1);
        assert_eq!(third[0].kind, Kind::HealthUnreadable);
        assert!(third[0].text.contains("503"), "the last error: {}", third[0].text);
        assert!(minute(&paths, NOW + 240_000).await.is_empty(), "said once");

        // It answers, and the held finding has cleared meanwhile: health is
        // readable again, and the finding recovers, compared as before.
        markets.answer(200, &judgement(&[]));
        let back = minute(&paths, NOW + 300_000).await;
        let kinds: Vec<Kind> = back.iter().map(|a| a.kind).collect();
        assert_eq!(kinds, vec![Kind::HealthReadable, Kind::HealthRecovered]);
    }

    #[tokio::test]
    async fn a_burst_of_findings_is_one_message_listing_each() {
        let findings: Vec<(String, String, String)> = (1..=8)
            .map(|n| (format!("capture:v{n}"), format!("capture:v{n}/not-reporting"), format!("capture:v{n} last reported long ago")))
            .collect();
        let borrowed: Vec<(&str, &str, &str)> =
            findings.iter().map(|(s, i, o)| (s.as_str(), i.as_str(), o.as_str())).collect();
        let markets = Markets::serving(&judgement(&borrowed)).await;
        let (_dir, paths) = volume(Some(&markets.url));
        let sent = minute(&paths, NOW).await;
        assert_eq!(sent.len(), 1, "one message, not eight");
        for n in 1..=8 {
            assert!(sent[0].text.contains(&format!("capture:v{n}")), "{}", sent[0].text);
        }
        // Each is remembered: none is said again.
        assert!(minute(&paths, NOW + 60_000).await.is_empty());
    }

    #[test]
    fn the_health_kinds_are_events_the_alert_rule_sends() {
        assert_eq!(Kind::HealthFinding.event_name(), "account.health_finding");
        assert_eq!(Kind::HealthRecovered.event_name(), "account.health_recovered");
        assert_eq!(Kind::HealthUnreadable.event_name(), "account.health_unreadable");
        assert_eq!(Kind::HealthReadable.event_name(), "account.health_readable");
    }
}
