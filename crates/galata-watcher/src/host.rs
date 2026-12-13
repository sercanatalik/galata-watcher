//! The Mac the deployment runs on, told by Telegram (`add-host-status-report`;
//! spec `host-status`).
//!
//! The lane runs in a micro-VM and sees only the VM, so it never measures the
//! host. `scripts/host-snapshot.sh`, run natively by launchd every five
//! minutes, writes `host-snapshot.json` to the data volume; this module reads
//! it. Every five minutes:
//! - **A threshold crossed** (the Data volume over [`DISK_PCT_MAX`]%, memory
//!   pressure warn or critical) is alerted once, and its clearing once.
//!   Both survive a restart, in `host.json`, written after the alerts are
//!   printed, as `services.json` is.
//! - **A snapshot older than [`STALE_MS`], or gone,** is alerted once, and a
//!   fresh one once. While it is stale nothing else is alerted or recovered:
//!   the figures are old.
//! - **Every three hours of the local day** (00:00, 03:00, ...), in the
//!   digest's zone, a status message states the host at a glance, within
//!   [`pnl::GRACE_MS`] of the slot. A slot missed is not sent late. There are
//!   no quiet hours.
//! - **A host never measured is silent.** Until a first snapshot is seen,
//!   nothing is said: a deployment without the collector (the NAS) has no
//!   host to report.
//! - **A boot is said once** (`unattended-restart`). galata-datawatch's
//!   `scripts/boot-report.sh` writes `boot-report.json` once per session,
//!   after waiting for every kept-alive job: back in so many seconds, or which
//!   jobs are not and why. It is sent once per boot, the boot named by its
//!   boot time in `host.json`; a report first seen more than [`BOOT_FRESH_MS`]
//!   after it was written is kept and not sent, so a new watcher does not
//!   announce an old boot.
//!
//! Only host figures are read and said; nothing about accounts.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::alert::{Alert, Kind, utc};
use crate::check::{self, CheckError};
use crate::files::{self, Paths};
use crate::message::{Align, Message, bold, text};
use crate::pnl::GRACE_MS;

/// The snapshot's format this build reads.
pub const SCHEMA: u32 = 1;
/// A snapshot older than this is stale: three of the collector's runs missed.
pub const STALE_MS: u64 = 15 * 60 * 1000;
/// The Data volume's share in use above which it is alerted.
pub const DISK_PCT_MAX: f64 = 90.0;
/// The boot report's format this build reads.
pub const BOOT_SCHEMA: u32 = 1;
/// A boot report first seen later than this after it was written is kept,
/// not sent.
pub const BOOT_FRESH_MS: u64 = 60 * 60 * 1000;
/// The longest a missing job's reason is said, on a phone.
pub const REASON_MAX: usize = 160;
/// A status message every this many hours of the local day.
pub const EVERY_HOURS: i8 = 3;
/// The widest a status table's line may be on a phone.
pub const TABLE_WIDTH: usize = 33;

const STALE: &str = "stale";
const DISK: &str = "disk_high";
const WARN: &str = "pressure_warn";
const CRITICAL: &str = "pressure_critical";

/// The collector's snapshot. Every figure is optional: a source that failed
/// is `null`, and is shown as unknown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema: u32,
    pub taken_ms: u64,
    pub host: Option<String>,
    pub uptime_s: Option<u64>,
    pub mem_total_b: Option<u64>,
    pub mem_used_b: Option<u64>,
    /// `normal`, `warn` or `critical`.
    pub pressure: Option<String>,
    pub swap_total_b: Option<u64>,
    pub swap_used_b: Option<u64>,
    /// The 1, 5 and 15 minute load averages.
    #[serde(default)]
    pub load: Vec<Option<f64>>,
    pub cores: Option<u32>,
    pub cpu_busy_pct: Option<f64>,
    pub data_used_b: Option<u64>,
    pub container_size_b: Option<u64>,
    pub container_free_b: Option<u64>,
}

impl Snapshot {
    /// The Data volume's share in use, as `df` states it: its use against its
    /// use and the container's free space, so it reaches 100% when the
    /// container is full, whatever the other volumes hold.
    pub fn data_pct(&self) -> Option<f64> {
        let (used, free) = (self.data_used_b?, self.container_free_b?);
        let whole = used.checked_add(free)?;
        (whole > 0).then(|| used as f64 * 100.0 / whole as f64)
    }

    fn host_name(&self) -> &str {
        self.host.as_deref().filter(|h| !h.is_empty()).unwrap_or("host")
    }
}

/// What this mode remembers between runs, in `host.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HostState {
    /// Whether a snapshot has ever been read. Until it has, nothing is said.
    #[serde(default)]
    pub seen: bool,
    /// The local slot the last status was for: `2026-11-30T09:00`.
    #[serde(default)]
    pub last_slot: Option<String>,
    #[serde(default)]
    pub last_ms: Option<u64>,
    /// Each finding alerted and not yet recovered, by identity.
    #[serde(default)]
    pub alerted: BTreeMap<String, Alerted>,
    /// The boot last reported, by its boot time.
    #[serde(default)]
    pub last_boot_ms: Option<u64>,
}

/// The boot report (galata-datawatch, `scripts/boot-report.sh`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BootReport {
    pub schema: u32,
    /// When the Mac booted: the boot's identity.
    pub boot_ms: u64,
    /// When the report began waiting, about the session's start.
    pub started_ms: u64,
    pub written_ms: u64,
    /// Seconds until every kept-alive job ran; `None` when some never did.
    pub took_s: Option<u64>,
    /// How many jobs it waited for.
    pub jobs: u32,
    #[serde(default)]
    pub missing: Vec<MissingJob>,
    #[serde(default)]
    pub host: Vec<HostSetting>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MissingJob {
    pub label: String,
    pub reason: String,
}

/// A setting an unattended restart needs of the Mac, and whether it holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostSetting {
    pub name: String,
    pub ok: bool,
    pub verdict: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alerted {
    pub observed: String,
    pub at_ms: u64,
}

/// One finding: its identity, what was observed, and what was expected.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub id: &'static str,
    pub observed: String,
    pub expected: String,
}

/// What one run amounts to: the alerts to send, and the state to keep once
/// they are out.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub alerts: Vec<Alert>,
    pub state: HostState,
}

/// A status slot, local.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    /// `2026-11-30T09:00`: the alert's id and `host.json`'s record.
    pub id: String,
    /// `09:00`: what the text shows.
    pub time: String,
}

/// The slot due at `now_ms` in `zone`: a whole hour divisible by
/// [`EVERY_HOURS`] that began less than [`GRACE_MS`] ago, and is not
/// `last_slot`.
pub fn slot_due(zone: &str, last_slot: Option<&str>, now_ms: u64) -> Option<Slot> {
    let tz = TimeZone::get(zone).ok()?;
    let local = Timestamp::from_millisecond(now_ms as i64).ok()?.to_zoned_datetime(tz);
    if local.hour() % EVERY_HOURS != 0 {
        return None;
    }
    let into = local.minute() as u64 * 60_000 + local.second() as u64 * 1000 + local.millisecond() as u64;
    if into >= GRACE_MS {
        return None;
    }
    let time = format!("{:02}:00", local.hour());
    let id = format!("{}T{time}", local.date());
    (last_slot != Some(id.as_str())).then_some(Slot { id, time })
}

/// What `snapshot` shows at `now_ms`. A stale or absent snapshot is that one
/// finding alone: its figures are not judged.
pub fn judge(snapshot: Option<&Snapshot>, now_ms: u64) -> Vec<Finding> {
    let Some(s) = snapshot.filter(|s| now_ms.saturating_sub(s.taken_ms) <= STALE_MS) else {
        return vec![Finding {
            id: STALE,
            observed: match snapshot {
                Some(s) => format!("no snapshot since {}", utc(s.taken_ms)),
                None => "the snapshot is gone".into(),
            },
            expected: "a snapshot every 5 minutes".into(),
        }];
    };
    let mut found = Vec::new();
    if let Some(pct) = s.data_pct().filter(|p| *p > DISK_PCT_MAX) {
        found.push(Finding {
            id: DISK,
            observed: format!("Data volume {} used", percent(pct)),
            expected: format!("at most {DISK_PCT_MAX:.0}%"),
        });
    }
    // Critical holds warn too, so going from warn to critical is one alert,
    // and from critical back to warn one recovery.
    match s.pressure.as_deref() {
        Some("critical") => {
            for id in [WARN, CRITICAL] {
                found.push(Finding {
                    id,
                    observed: "memory pressure critical".into(),
                    expected: "normal".into(),
                });
            }
        }
        Some("warn") => found.push(Finding {
            id: WARN,
            observed: "memory pressure warn".into(),
            expected: "normal".into(),
        }),
        _ => {}
    }
    found
}

fn host_alert(id: String, kind: Kind, now_ms: u64, message: &Message) -> Alert {
    Alert {
        id,
        kind,
        market: "host".into(),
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

/// One run, judged against what was said before. **Pure**: the caller prints
/// the alerts, then keeps the state. `None` while no snapshot has ever been
/// seen.
pub fn step(before: &HostState, snapshot: Option<&Snapshot>, zone: &str, now_ms: u64) -> Option<Outcome> {
    if !before.seen && snapshot.is_none() {
        return None;
    }
    let mut state = before.clone();
    state.seen = true;
    let mut alerts = Vec::new();
    let name = snapshot.map_or("host", Snapshot::host_name);

    let found = judge(snapshot, now_ms);
    let stale = found.iter().any(|f| f.id == STALE);
    let ids: BTreeSet<&str> = found.iter().map(|f| f.id).collect();

    // New: found, not yet said. A critical said at once stands for its warn.
    let new: Vec<&Finding> = found.iter().filter(|f| !state.alerted.contains_key(f.id)).collect();
    let critical_new = new.iter().any(|f| f.id == CRITICAL);
    for f in &new {
        if !(f.id == WARN && critical_new) {
            let message = Message::new()
                .icon("⚠️")
                .line(vec![bold(format!("{name}: {}", f.observed))])
                .line(vec![text(format!("expected {}", f.expected))]);
            alerts.push(host_alert(format!("host-{}-{now_ms}", f.id), Kind::HostFinding, now_ms, &message));
        }
        state.alerted.insert(
            f.id.to_string(),
            Alerted {
                observed: f.observed.clone(),
                at_ms: now_ms,
            },
        );
    }

    // Recovered: said, and no longer found. While stale only the stale
    // finding can be, since the figures are old.
    let gone: Vec<String> = state
        .alerted
        .keys()
        .filter(|id| !ids.contains(id.as_str()) && (!stale || id.as_str() == STALE))
        .cloned()
        .collect();
    let warn_gone = gone.iter().any(|id| id == WARN);
    for id in gone {
        let Some(said) = state.alerted.remove(&id) else {
            continue;
        };
        // Back to normal from critical is one recovery, said by the warn.
        if id == CRITICAL && warn_gone {
            continue;
        }
        let headline = match id.as_str() {
            STALE => format!("{name} is measured again"),
            WARN => format!("{name}: memory pressure normal"),
            CRITICAL => format!("{name}: memory pressure down to warn"),
            _ => format!("{name}: no longer {}", said.observed),
        };
        let message = Message::new()
            .icon("✅")
            .line(vec![bold(headline)])
            .line(vec![text(format!("Said at {}", utc(said.at_ms)))]);
        alerts.push(host_alert(format!("host-recovered-{id}-{}", said.at_ms), Kind::HostRecovered, now_ms, &message));
    }

    if let (Some(slot), Some(s)) = (slot_due(zone, state.last_slot.as_deref(), now_ms), snapshot) {
        alerts.push(host_alert(format!("host-status-{}", slot.id), Kind::HostStatus, now_ms, &status(s, &slot, now_ms)));
        state.last_slot = Some(slot.id);
        state.last_ms = Some(now_ms);
    }
    Some(Outcome { alerts, state })
}

/// The status message: the host at a glance, a table no wider than
/// [`TABLE_WIDTH`].
pub fn status(s: &Snapshot, slot: &Slot, now_ms: u64) -> Message {
    let unknown = || "?".to_string();
    let ram = match (s.mem_used_b, s.mem_total_b) {
        (Some(u), Some(t)) if t > 0 => format!("{}/{} {}", bytes(u), bytes(t), percent(u as f64 * 100.0 / t as f64)),
        _ => unknown(),
    };
    let pressure = s.pressure.clone().unwrap_or_else(unknown);
    let swap = match (s.swap_used_b, s.swap_total_b) {
        (Some(u), Some(t)) => format!("{}/{}", bytes(u), bytes(t)),
        _ => unknown(),
    };
    let load: Vec<String> = (0..3)
        .map(|i| s.load.get(i).copied().flatten().map_or_else(unknown, |l| format!("{l:.1}")))
        .collect();
    let cores = s.cores.map_or_else(unknown, |c| c.to_string());
    let cpu = s.cpu_busy_pct.map_or_else(unknown, |c| format!("{} busy", percent(c)));
    let data = match (s.data_used_b, s.data_used_b.zip(s.container_free_b).map(|(u, f)| u + f), s.data_pct()) {
        (Some(u), Some(whole), Some(pct)) => format!("{}/{} {}", bytes(u), bytes(whole), percent(pct)),
        _ => unknown(),
    };
    let up = s.uptime_s.map_or_else(unknown, uptime);
    let rows = vec![
        vec!["RAM".into(), ram],
        vec!["Press".into(), pressure],
        vec!["Swap".into(), swap],
        vec!["Load".into(), format!("{} {} {} /{cores}c", load[0], load[1], load[2])],
        vec!["CPU".into(), cpu],
        vec!["Data".into(), data],
        vec!["Up".into(), up],
        vec!["Snap".into(), age(now_ms.saturating_sub(s.taken_ms))],
    ];
    Message::new()
        .icon("🖥")
        .line(vec![bold(format!("{} · {}", s.host_name(), slot.time))])
        .table_spaced(rows, &[Align::Left, Align::Left], 1)
}

/// Bytes in binary units, as `df -h` and Activity Monitor state them:
/// `64G`, `1.8T`, `0.9G`.
pub fn bytes(b: u64) -> String {
    let g = b as f64 / (1u64 << 30) as f64;
    if g >= 1000.0 {
        let t = g / 1024.0;
        if t < 10.0 { format!("{t:.1}T") } else { format!("{t:.0}T") }
    } else if g < 10.0 {
        format!("{g:.1}G")
    } else {
        format!("{g:.0}G")
    }
}

fn percent(p: f64) -> String {
    format!("{p:.0}%")
}

fn uptime(s: u64) -> String {
    let (d, h, m) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

fn age(ms: u64) -> String {
    let m = ms / 60_000;
    match m {
        0 => "just now".into(),
        1..60 => format!("{m}m ago"),
        _ => format!("{}h {}m ago", m / 60, m % 60),
    }
}

/// The latest snapshot, or `None` when there is none or it cannot be read:
/// a snapshot of another schema, or a half-written one, is no snapshot.
pub fn read_snapshot(paths: &Paths) -> io::Result<Option<Snapshot>> {
    match fs::read(paths.host_snapshot()) {
        Ok(bytes) => Ok(serde_json::from_slice::<Snapshot>(&bytes).ok().filter(|s| s.schema == SCHEMA)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// One run: the snapshot judged and, on a slot, reported.
pub fn run(paths: &Paths, now_ms: u64) -> Result<Option<Outcome>, CheckError> {
    let config = check::load_config(paths)?;
    let before: HostState = files::read_json(&paths.host())?.unwrap_or_default();
    let snapshot = read_snapshot(paths)?;
    let boot = read_boot_report(paths)?;
    let outcome = step(&before, snapshot.as_ref(), &config.digest.zone, now_ms);
    let name = snapshot.as_ref().map_or("host", Snapshot::host_name);
    Ok(with_boot(outcome, &before, boot.as_ref(), name, now_ms))
}

/// `outcome` with the boot report's say added: its alert, and the boot kept.
/// A boot said needs no snapshot: the report is its own evidence.
pub fn with_boot(outcome: Option<Outcome>, before: &HostState, boot: Option<&BootReport>, name: &str, now_ms: u64) -> Option<Outcome> {
    let base = outcome.as_ref().map_or(before, |o| &o.state);
    let Some((state, alert)) = boot_step(base, boot, name, now_ms) else {
        return outcome;
    };
    let mut outcome = outcome.unwrap_or(Outcome { alerts: Vec::new(), state: before.clone() });
    outcome.state = state;
    outcome.alerts.extend(alert);
    Some(outcome)
}

/// The boot report judged against what was said before. **Pure.** `None`
/// when there is nothing to change: no report, or its boot already said.
/// Otherwise the state with the boot kept, and the alert, unless the report
/// was first seen too long after it was written.
pub fn boot_step(before: &HostState, boot: Option<&BootReport>, name: &str, now_ms: u64) -> Option<(HostState, Option<Alert>)> {
    let boot = boot?;
    if before.last_boot_ms == Some(boot.boot_ms) {
        return None;
    }
    let mut state = before.clone();
    state.last_boot_ms = Some(boot.boot_ms);
    if now_ms.saturating_sub(boot.written_ms) > BOOT_FRESH_MS {
        return Some((state, None));
    }
    let alert = host_alert(format!("host-rebooted-{}", boot.boot_ms), Kind::HostRebooted, now_ms, &boot_message(boot, name));
    Some((state, Some(alert)))
}

/// The boot's message: back in so many seconds, or what is not running and
/// why; and each setting a next reboot needs that does not hold.
pub fn boot_message(boot: &BootReport, name: &str) -> Message {
    let booted = utc(boot.boot_ms);
    let mut m = match boot.took_s {
        Some(took) if boot.missing.is_empty() => Message::new()
            .icon("🔁")
            .line(vec![bold(format!("{name} rebooted: back in {}", seconds(took)))])
            .line(vec![text(format!("{} jobs running · booted {booted}", boot.jobs))]),
        _ => {
            let waited = boot.written_ms.saturating_sub(boot.started_ms) / 1000;
            let mut m = Message::new()
                .icon("⚠️")
                .line(vec![bold(format!(
                    "{name} rebooted: {} of {} jobs not running after {}",
                    boot.missing.len(),
                    boot.jobs,
                    seconds(waited)
                ))])
                .line(vec![text(format!("booted {booted}"))]);
            for job in &boot.missing {
                let label = job.label.strip_prefix("com.galata.").unwrap_or(&job.label);
                m = m.line(vec![bold(label.to_string()), text(format!(": {}", clip(&job.reason, REASON_MAX)))]);
            }
            m
        }
    };
    for setting in boot.host.iter().filter(|s| !s.ok) {
        m = m.line(vec![text(format!("⚠️ {}: {}", setting.name, clip(&setting.verdict, REASON_MAX)))]);
    }
    m
}

fn seconds(s: u64) -> String {
    if s < 60 { format!("{s}s") } else { format!("{}m {}s", s / 60, s % 60) }
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max - 1).collect::<String>())
    }
}

/// The boot report, or `None` when there is none or it cannot be read: one
/// of another schema, or half written, is none.
pub fn read_boot_report(paths: &Paths) -> io::Result<Option<BootReport>> {
    match fs::read(paths.boot_report()) {
        Ok(bytes) => Ok(serde_json::from_slice::<BootReport>(&bytes).ok().filter(|b| b.schema == BOOT_SCHEMA)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Keep what was said, once it is out.
pub fn commit(paths: &Paths, outcome: &Outcome) -> io::Result<()> {
    files::write_json(&paths.host(), &outcome.state)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn ms(rfc3339: &str) -> u64 {
        rfc3339.parse::<Timestamp>().unwrap().as_millisecond() as u64
    }

    /// A snapshot taken at `taken_ms` with the Data volume `pct`% used of a
    /// 2,000 GiB container, and memory pressure `pressure`.
    fn snap(taken_ms: u64, pct: u64, pressure: &str) -> Snapshot {
        Snapshot {
            schema: SCHEMA,
            taken_ms,
            host: Some("studio".into()),
            uptime_s: Some(12 * 86_400 + 3 * 3600),
            mem_total_b: Some(64 * GIB),
            mem_used_b: Some(41 * GIB),
            pressure: Some(pressure.into()),
            swap_total_b: Some(2 * GIB),
            swap_used_b: Some(GIB / 2),
            load: vec![Some(10.87), Some(5.46), Some(5.5)],
            cores: Some(18),
            cpu_busy_pct: Some(38.2),
            data_used_b: Some(20 * GIB * pct),
            container_size_b: Some(2000 * GIB),
            container_free_b: Some(20 * GIB * (100 - pct)),
        }
    }

    /// Runs `step` over snapshots taken five minutes apart, carrying the
    /// state, off any slot; returns each run's alerts' kinds and ids.
    fn run_over(snaps: &[Option<Snapshot>], start: u64) -> Vec<Vec<(Kind, String)>> {
        let mut state = HostState::default();
        let mut said = Vec::new();
        for (i, s) in snaps.iter().enumerate() {
            let now = start + i as u64 * 300_000;
            let s = s.clone().map(|s| Snapshot { taken_ms: if s.taken_ms == 0 { now } else { s.taken_ms }, ..s });
            match step(&state, s.as_ref(), "UTC", now) {
                Some(o) => {
                    said.push(o.alerts.iter().map(|a| (a.kind, a.id.clone())).collect());
                    state = o.state;
                }
                None => said.push(Vec::new()),
            }
        }
        said
    }

    fn kinds(run: &[(Kind, String)]) -> Vec<Kind> {
        run.iter().map(|(k, _)| *k).collect()
    }

    // Off any slot: 10:20 UTC.
    fn off_slot() -> u64 {
        ms("2026-11-30T10:20:00Z")
    }

    #[test]
    fn the_disk_over_ninety_is_said_once_and_its_recovery_once() {
        let runs = run_over(
            &[Some(snap(0, 89, "normal")), Some(snap(0, 91, "normal")), Some(snap(0, 91, "normal")), Some(snap(0, 85, "normal"))],
            off_slot(),
        );
        assert!(runs[0].is_empty());
        assert_eq!(kinds(&runs[1]), [Kind::HostFinding]);
        assert!(runs[1][0].1.starts_with("host-disk_high-"));
        assert!(runs[2].is_empty(), "not again while it holds");
        assert_eq!(kinds(&runs[3]), [Kind::HostRecovered]);
    }

    #[test]
    fn exactly_ninety_is_within_the_threshold() {
        assert!(judge(Some(&snap(1, 90, "normal")), 1).is_empty());
    }

    #[test]
    fn pressure_warn_then_critical_is_two_findings_and_back_to_normal_one_recovery() {
        let runs = run_over(
            &[Some(snap(0, 10, "warn")), Some(snap(0, 10, "critical")), Some(snap(0, 10, "critical")), Some(snap(0, 10, "normal"))],
            off_slot(),
        );
        assert_eq!(kinds(&runs[0]), [Kind::HostFinding]);
        assert!(runs[0][0].1.starts_with("host-pressure_warn-"));
        assert_eq!(kinds(&runs[1]), [Kind::HostFinding]);
        assert!(runs[1][0].1.starts_with("host-pressure_critical-"));
        assert!(runs[2].is_empty());
        assert_eq!(kinds(&runs[3]), [Kind::HostRecovered], "one recovery, not two");
    }

    #[test]
    fn straight_to_critical_is_one_alert_and_down_to_warn_one_recovery() {
        let runs = run_over(&[Some(snap(0, 10, "critical")), Some(snap(0, 10, "warn"))], off_slot());
        assert_eq!(kinds(&runs[0]), [Kind::HostFinding]);
        assert!(runs[0][0].1.starts_with("host-pressure_critical-"));
        assert_eq!(kinds(&runs[1]), [Kind::HostRecovered]);
        assert!(runs[1][0].1.starts_with("host-recovered-pressure_critical-"));
    }

    #[test]
    fn a_stale_snapshot_is_said_once_and_hides_the_figures_until_fresh() {
        let t0 = off_slot();
        let old = snap(t0, 95, "normal");
        // Disk alerted at t0; then the collector stops; then it returns at 50%.
        let runs = run_over(
            &[Some(old.clone()), Some(old.clone()), Some(old.clone()), Some(old.clone()), Some(old.clone()), Some(snap(0, 50, "normal"))],
            t0,
        );
        assert_eq!(kinds(&runs[0]), [Kind::HostFinding]);
        assert!(runs[1].is_empty() && runs[2].is_empty() && runs[3].is_empty(), "15 minutes is not yet stale");
        assert_eq!(kinds(&runs[4]), [Kind::HostFinding], "20 minutes is: {:?}", runs[4]);
        assert!(runs[4][0].1.starts_with("host-stale-"), "and the disk is not recovered from old figures");
        let mut back = kinds(&runs[5]);
        back.sort_by_key(|k| format!("{k:?}"));
        assert_eq!(back, [Kind::HostRecovered, Kind::HostRecovered], "measured again, and the disk recovered");
    }

    #[test]
    fn a_host_never_measured_says_nothing() {
        assert_eq!(step(&HostState::default(), None, "UTC", ms("2026-11-30T09:01:00Z")), None);
    }

    #[test]
    fn a_snapshot_that_goes_after_being_seen_is_stale() {
        let runs = run_over(&[Some(snap(0, 10, "normal")), None, None], off_slot());
        assert!(runs[0].is_empty());
        assert_eq!(kinds(&runs[1]), [Kind::HostFinding]);
        assert!(runs[2].is_empty());
    }

    #[test]
    fn a_slot_is_due_every_three_hours_within_its_grace() {
        assert_eq!(slot_due("UTC", None, ms("2026-11-30T09:03:00Z")).map(|s| s.id), Some("2026-11-30T09:00".into()));
        assert_eq!(slot_due("UTC", Some("2026-11-30T09:00"), ms("2026-11-30T09:06:00Z")), None, "sent already");
        assert_eq!(slot_due("UTC", None, ms("2026-11-30T09:20:00Z")), None, "missed is not sent late");
        assert_eq!(slot_due("UTC", None, ms("2026-11-30T10:01:00Z")), None, "not a third hour");
        assert!(slot_due("UTC", None, ms("2026-11-30T03:00:00Z")).is_some(), "no quiet hours");
        assert!(slot_due("UTC", None, ms("2026-11-30T00:09:59Z")).is_some());
        // 06:00 UTC is 09:00 in Istanbul: due there, and named by local time.
        let ist = slot_due("Europe/Istanbul", None, ms("2026-11-30T06:02:00Z")).unwrap();
        assert_eq!((ist.id.as_str(), ist.time.as_str()), ("2026-11-30T09:00", "09:00"));
        assert_eq!(slot_due("Europe/Istanbul", None, ms("2026-11-30T07:02:00Z")), None, "09:00 UTC's hour is 10:00 there");
    }

    #[test]
    fn the_status_goes_on_its_slot_once_with_a_stale_snapshot_too() {
        let nine = ms("2026-11-30T09:01:00Z");
        let fresh = snap(nine - 120_000, 37, "normal");
        let first = step(&HostState::default(), Some(&fresh), "UTC", nine).unwrap();
        assert_eq!(kinds(&first.alerts.iter().map(|a| (a.kind, a.id.clone())).collect::<Vec<_>>()), [Kind::HostStatus]);
        assert_eq!(first.alerts[0].id, "host-status-2026-11-30T09:00");
        let again = step(&first.state, Some(&fresh), "UTC", nine + 120_000).unwrap();
        assert!(again.alerts.is_empty(), "once per slot");

        let noon = ms("2026-11-30T12:02:00Z");
        let old = snap(noon - 40 * 60_000, 37, "normal");
        let at_noon = step(&again.state, Some(&old), "UTC", noon).unwrap();
        let status = at_noon.alerts.iter().find(|a| a.kind == Kind::HostStatus).expect("sent with old figures");
        assert!(status.text.contains("40m ago"), "{}", status.text);
    }

    #[test]
    fn the_status_is_a_table_that_fits_a_phone() {
        let at = ms("2026-11-30T09:01:00Z");
        let full = status(&snap(at - 120_000, 37, "normal"), &Slot { id: "x".into(), time: "09:00".into() }, at);
        let sparse = Snapshot {
            host: None,
            mem_used_b: None,
            pressure: None,
            load: vec![Some(1.0), None],
            cpu_busy_pct: None,
            data_used_b: None,
            ..snap(at - 120_000, 37, "normal")
        };
        let sparse = status(&sparse, &Slot { id: "x".into(), time: "09:00".into() }, at);
        assert_eq!(
            full.plain(),
            "studio · 09:00\n\
             RAM 41G/64G 64%\n\
             Press normal\n\
             Swap 0.5G/2.0G\n\
             Load 10.9 5.5 5.5 /18c\n\
             CPU 38% busy\n\
             Data 740G/2.0T 37%\n\
             Up 12d 3h\n\
             Snap 2m ago"
        );
        assert!(sparse.plain().contains("RAM ?\nPress ?"), "{}", sparse.plain());
        assert!(sparse.plain().contains("Load 1.0 ? ? /18c"), "{}", sparse.plain());
        assert!(sparse.plain().starts_with("host · 09:00"), "{}", sparse.plain());
        for m in [&full, &sparse] {
            let html = m.html();
            assert!(html.starts_with("🖥 <b>"), "{html}");
            for row in html.lines().filter(|l| l.contains("<code>")) {
                let inner = row.split("<code>").nth(1).unwrap().split("</code>").next().unwrap();
                assert!(inner.chars().count() <= TABLE_WIDTH, "{inner:?} is wider than {TABLE_WIDTH}");
            }
        }
    }

    #[test]
    fn sizes_read_as_df_states_them() {
        assert_eq!(bytes(64 * GIB), "64G");
        assert_eq!(bytes(GIB * 9 / 10), "0.9G");
        assert_eq!(bytes(1858 * GIB), "1.8T");
        assert_eq!(bytes(674 * GIB), "674G");
    }

    #[test]
    fn the_data_share_is_against_use_and_the_container_free() {
        let s = Snapshot { data_used_b: Some(728_326_602_752), container_free_b: Some(1_238_401_716_224), ..snap(1, 1, "normal") };
        assert_eq!(percent(s.data_pct().unwrap()), "37%");
    }

    #[test]
    fn a_snapshot_of_another_schema_or_half_written_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        assert_eq!(read_snapshot(&paths).unwrap(), None);
        std::fs::write(paths.host_snapshot(), "{\"schema\":2,\"taken_ms\":1}").unwrap();
        assert_eq!(read_snapshot(&paths).unwrap(), None);
        std::fs::write(paths.host_snapshot(), "{\"schema\":1,").unwrap();
        assert_eq!(read_snapshot(&paths).unwrap(), None);
        let s = snap(5, 37, "normal");
        std::fs::write(paths.host_snapshot(), serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(read_snapshot(&paths).unwrap(), Some(s));
    }

    #[test]
    fn the_collectors_own_output_reads() {
        // As scripts/host-snapshot.sh prints it, with one source failed.
        let line = r#"{"schema":1,"taken_ms":1795999185000,"host":"studio","uptime_s":1037121,"mem_total_b":68719476736,"mem_used_b":39253065728,"pressure":null,"swap_total_b":2147483648,"swap_used_b":959447040,"load":[12.26,7.37,6.32],"cores":18,"cpu_busy_pct":23.2,"data_used_b":null,"container_size_b":null,"container_free_b":null}"#;
        let s: Snapshot = serde_json::from_str(line).unwrap();
        assert_eq!(s.pressure, None);
        assert_eq!(s.data_pct(), None);
        assert_eq!(s.load, [Some(12.26), Some(7.37), Some(6.32)]);
    }

    #[test]
    fn the_host_kinds_are_events_the_alert_rule_sends() {
        assert_eq!(Kind::HostStatus.event_name(), "account.host_status");
        assert_eq!(Kind::HostFinding.event_name(), "account.host_finding");
        assert_eq!(Kind::HostRecovered.event_name(), "account.host_recovered");
        assert_eq!(Kind::HostRebooted.event_name(), "account.host_rebooted");
    }

    fn boot(boot_ms: u64, written_ms: u64, took_s: Option<u64>, missing: &[(&str, &str)]) -> BootReport {
        BootReport {
            schema: BOOT_SCHEMA,
            boot_ms,
            started_ms: written_ms - 300_000,
            written_ms,
            took_s,
            jobs: 19,
            missing: missing.iter().map(|(l, r)| MissingJob { label: l.to_string(), reason: r.to_string() }).collect(),
            host: vec![
                HostSetting { name: "automatic login".into(), ok: true, verdict: "as sercan".into() },
                HostSetting { name: "screen lock".into(), ok: true, verdict: "immediate".into() },
            ],
        }
    }

    #[test]
    fn a_boot_that_came_back_is_said_once() {
        let t = off_slot();
        let b = boot(t - 600_000, t - 60_000, Some(47), &[]);
        let (state, alert) = boot_step(&HostState::default(), Some(&b), "studio", t).unwrap();
        let alert = alert.expect("said");
        assert_eq!(alert.kind, Kind::HostRebooted);
        assert_eq!(alert.kind.topic(), crate::alert::Topic::Ops);
        assert_eq!(alert.id, format!("host-rebooted-{}", t - 600_000));
        assert!(alert.text.starts_with("studio rebooted: back in 47s\n19 jobs running · booted "), "{}", alert.text);
        assert_eq!(state.last_boot_ms, Some(t - 600_000));
        assert_eq!(boot_step(&state, Some(&b), "studio", t + 300_000), None, "never again for that boot");
    }

    #[test]
    fn a_boot_that_did_not_come_back_names_each_job_and_why() {
        let t = off_slot();
        let long = "the vault did not answer at http://127.0.0.1:8750, so markets's secrets cannot be read — start the vault; markets's token is not the problem (the vault would not open: could not reach it)";
        let mut b = boot(t - 600_000, t - 60_000, None, &[("com.galata.markets", long), ("com.galata.mcp", "not running (launchd last exit 78)")]);
        b.host[0] = HostSetting { name: "automatic login".into(), ok: false, verdict: "off".into() };
        let alert = boot_step(&HostState::default(), Some(&b), "studio", t).unwrap().1.unwrap();
        let lines: Vec<&str> = alert.text.lines().collect();
        assert_eq!(lines[0], "studio rebooted: 2 of 19 jobs not running after 5m 0s");
        assert!(lines[2].starts_with("markets: the vault did not answer"), "{}", lines[2]);
        assert!(lines[2].chars().count() <= "markets: ".len() + REASON_MAX, "clipped: {}", lines[2]);
        assert!(lines[2].ends_with('…'));
        assert_eq!(lines[3], "mcp: not running (launchd last exit 78)");
        assert_eq!(lines[4], "⚠️ automatic login: off");
        assert!(!alert.text.contains("screen lock"), "a setting that holds is not said");
    }

    #[test]
    fn a_boot_report_first_seen_late_is_kept_and_not_said() {
        let t = off_slot();
        let b = boot(t - 5 * 3_600_000, t - 2 * 3_600_000, Some(30), &[]);
        let (state, alert) = boot_step(&HostState::default(), Some(&b), "studio", t).unwrap();
        assert_eq!(alert, None);
        assert_eq!(state.last_boot_ms, Some(b.boot_ms), "kept, so the next boot is the one said");
    }

    #[test]
    fn a_new_boot_after_one_said_is_said() {
        let t = off_slot();
        let first = boot(t - 86_400_000, t - 86_000_000, Some(40), &[]);
        let (state, _) = boot_step(&HostState::default(), Some(&first), "studio", t - 86_000_000).unwrap();
        let second = boot(t - 600_000, t - 60_000, Some(52), &[]);
        assert!(boot_step(&state, Some(&second), "studio", t).unwrap().1.is_some());
    }

    #[test]
    fn a_boot_is_said_beside_the_host_findings_and_without_a_snapshot() {
        let t = off_slot();
        let b = boot(t - 600_000, t - 60_000, Some(47), &[]);
        // Never measured, no snapshot: the boot is still said.
        let o = with_boot(None, &HostState::default(), Some(&b), "host", t).unwrap();
        assert_eq!(o.alerts.iter().map(|a| a.kind).collect::<Vec<_>>(), [Kind::HostRebooted]);
        assert!(!o.state.seen, "a boot report is not a snapshot");
        // Beside a disk finding: both said, both kept.
        let disk = step(&HostState::default(), Some(&snap(t, 95, "normal")), "UTC", t);
        let o = with_boot(disk, &HostState::default(), Some(&b), "studio", t).unwrap();
        let mut said = o.alerts.iter().map(|a| a.kind).collect::<Vec<_>>();
        said.sort_by_key(|k| format!("{k:?}"));
        assert_eq!(said, [Kind::HostFinding, Kind::HostRebooted]);
        assert!(o.state.alerted.contains_key(DISK) && o.state.last_boot_ms == Some(b.boot_ms));
        // No report: the outcome is as it was.
        assert_eq!(with_boot(None, &HostState::default(), None, "host", t), None);
    }

    #[test]
    fn a_boot_report_of_another_schema_or_half_written_is_none_and_the_collectors_reads() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        assert_eq!(read_boot_report(&paths).unwrap(), None);
        std::fs::write(paths.boot_report(), "{\"schema\":2,\"boot_ms\":1}").unwrap();
        assert_eq!(read_boot_report(&paths).unwrap(), None);
        std::fs::write(paths.boot_report(), "{\"schema\":1,").unwrap();
        assert_eq!(read_boot_report(&paths).unwrap(), None);
        // As scripts/boot-report.sh writes it.
        let line = r#"{"schema": 1, "boot_ms": 1797167728000, "started_ms": 1797178481536, "written_ms": 1797178481741, "took_s": null, "jobs": 19, "missing": [{"label": "com.galata.capture.hyperliquid", "reason": "refused: the vault did not answer"}], "host": [{"name": "automatic login", "ok": false, "verdict": "off"}]}"#;
        std::fs::write(paths.boot_report(), line).unwrap();
        let b = read_boot_report(&paths).unwrap().expect("reads");
        assert_eq!((b.took_s, b.missing.len(), b.host[0].ok), (None, 1, false));
    }
}
