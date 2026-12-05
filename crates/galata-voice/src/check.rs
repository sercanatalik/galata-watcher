//! Run the rules over stored messages, to find a layout they do not read.
//!
//! ```text
//! galata-voice check FILE-OR-DIRECTORY... [--since-ms N]
//! ```
//!
//! Each file holds one alert per line, as the watcher's history does. Every
//! message is scripted from the phrase banks, as the service would script
//! it, and one the rules cannot read is reported. Nothing is rendered, and
//! no message's text or figure is printed: only its identifier, its kind
//! and the reason.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use galata_watcher::alert::Alert;

use crate::alerts::{self, Unrecognised};
use crate::words::{Rng, Words};
use crate::{digest, markets, pnl};

/// What a run found.
#[derive(Debug, Default, PartialEq)]
pub struct Report {
    /// How many messages of each kind were read, and how many of them the
    /// rules could not.
    pub kinds: BTreeMap<String, (u64, u64)>,
    /// Each message the rules could not read: its identifier and the
    /// reason, without its text.
    pub unread: Vec<(String, String)>,
}

impl Report {
    pub fn read(&self) -> u64 {
        self.kinds.values().map(|k| k.0).sum()
    }

    pub fn passed(&self) -> bool {
        self.unread.is_empty()
    }
}

/// Script one stored message as the service would, without the model.
pub fn script(alert: &Alert, words: &Words, rng: &mut Rng) -> Result<String, Unrecognised> {
    use galata_watcher::alert::Kind;
    match alert.kind {
        kind if alerts::is_alert(kind) => alerts::alert(alert, words, rng),
        kind if alerts::is_health(kind) => alerts::health(kind, &alert.text, words, rng),
        Kind::MarketUpdate => markets::plan(&alert.text, 3, words, rng).map(|p| p.by_phrases()),
        Kind::PnlSummary => pnl::plan(&alert.text, words, rng).map(|p| p.by_phrases()),
        Kind::Digest => digest::plan(&alert.text, words, rng).map(|p| p.by_phrases()),
        other => Err(Unrecognised(format!("no rules for a {}", alerts::key(other)))),
    }
}

/// The `.jsonl` files a path names: itself, or those in it.
fn files(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    if !path.is_dir() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(path)?.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "jsonl")).collect();
    found.sort();
    Ok(found)
}

/// Run the rules over every message in `paths` that happened at or after
/// `since_ms`.
pub fn run(paths: &[PathBuf], since_ms: u64, words: &Words) -> std::io::Result<Report> {
    let mut report = Report::default();
    let mut rng = Rng::new(1);
    for path in paths {
        for file in files(path)? {
            let text = std::fs::read_to_string(&file)?;
            for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
                let alert: Alert = match serde_json::from_str(line) {
                    Ok(a) => a,
                    Err(e) => {
                        report.unread.push((format!("{}:{}", file.display(), n + 1), format!("not a stored message: {e}")));
                        continue;
                    }
                };
                if alert.event_ms < since_ms {
                    continue;
                }
                let counted = report.kinds.entry(alerts::key(alert.kind)).or_default();
                counted.0 += 1;
                if let Err(why) = script(&alert, words, &mut rng) {
                    counted.1 += 1;
                    report.unread.push((alert.id.clone(), reason(&why.0)));
                }
            }
        }
    }
    Ok(report)
}

/// A reason without the message's own words: a line the rules quote is cut
/// to its shape, every digit masked.
fn reason(why: &str) -> String {
    why.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect()
}

/// The command line's `check`: prints the report, and says whether it
/// passed.
pub fn main(args: &[String]) -> Result<bool, String> {
    let mut paths = Vec::new();
    let mut since_ms = 0;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--since-ms" {
            since_ms = it.next().and_then(|v| v.parse().ok()).ok_or("--since-ms needs milliseconds since 1970")?;
        } else {
            paths.push(PathBuf::from(a));
        }
    }
    if paths.is_empty() {
        return Err("usage: galata-voice check FILE-OR-DIRECTORY... [--since-ms N]".into());
    }
    let report = run(&paths, since_ms, &Words::built_in()).map_err(|e| e.to_string())?;
    for (kind, (read, unread)) in &report.kinds {
        println!("{kind}: {read} read, {unread} not");
    }
    // Each distinct reason once, with how many messages it stopped.
    let mut reasons: BTreeMap<&str, (u64, &str)> = BTreeMap::new();
    for (id, why) in &report.unread {
        let seen = reasons.entry(why.as_str()).or_insert((0, id.as_str()));
        seen.0 += 1;
    }
    for (why, (count, first)) in reasons {
        println!("{count} x {why} (first: {first})");
    }
    println!("{} messages read, {} the rules could not read", report.read(), report.unread.len());
    Ok(report.passed())
}
