//! The watcher's files on its data volume, and the two ways it writes them:
//! whole files replaced atomically, and logs appended a line at a time.
//!
//! Each file has one writer (design decision 4), so no file needs a lock.

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Where each file lives under the data directory.
#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    /// Written by the API; read by the poll.
    pub fn config(&self) -> PathBuf {
        self.root.join("config.json")
    }
    /// Written by the poll only.
    pub fn state(&self) -> PathBuf {
        self.root.join("state.json")
    }
    /// Written by the poll's digest mode only: when the last digest went.
    pub fn digest(&self) -> PathBuf {
        self.root.join("digest.json")
    }
    /// Written by the poll's PnL mode only: the last summary's slot.
    pub fn pnl(&self) -> PathBuf {
        self.root.join("pnl.json")
    }
    /// Written by the poll's algo book mode only: the last update's slot
    /// (`add-algo-book-update`).
    pub fn algo_book(&self) -> PathBuf {
        self.root.join("algo-book.json")
    }
    /// The shared watchlist as last read from galata-markets: what a check
    /// uses when it cannot be read (`price-move-alerts`).
    pub fn watchlist(&self) -> PathBuf {
        self.root.join("watchlist.json")
    }
    /// Written by the poll's market-update mode only: the last update's slot.
    pub fn markets(&self) -> PathBuf {
        self.root.join("markets.json")
    }
    /// Written by the poll's moves mode only: each watched market's pin.
    pub fn moves(&self) -> PathBuf {
        self.root.join("moves.json")
    }
    /// Written by the poll's services mode only: the deployment's findings
    /// already said, and whether its health could be read.
    pub fn services(&self) -> PathBuf {
        self.root.join("services.json")
    }
    /// Written by the host collector only (`scripts/host-snapshot.sh`, on
    /// the Mac, outside the container): the latest snapshot of the host.
    pub fn host_snapshot(&self) -> PathBuf {
        self.root.join("host-snapshot.json")
    }
    /// Written by the boot report only (galata-datawatch's
    /// `scripts/boot-report.sh`, on the Mac, once per session): whether the
    /// deployment came back after the last boot (`unattended-restart`).
    pub fn boot_report(&self) -> PathBuf {
        self.root.join("boot-report.json")
    }
    /// Written by the poll's host mode only: the host findings already said,
    /// and the last status slot sent.
    pub fn host(&self) -> PathBuf {
        self.root.join("host.json")
    }
    /// Written by the poll's options mode only: the last options risk digest
    /// sent, and the figures it showed (`add-options-risk-digest`).
    pub fn options(&self) -> PathBuf {
        self.root.join("options.json")
    }
    /// Written by the poll's limits mode only: each risk limit's state last
    /// seen, and the measurement that set it (`alert-risk-limit-changes`).
    pub fn limits(&self) -> PathBuf {
        self.root.join("limits.json")
    }
    /// Written by the poll's limits mode only, on every run: when the
    /// limits were last read with a usable answer, and the last error with
    /// its time (`limits::ReadHealth`). Apart from `health.json`, which the
    /// main check writes whole.
    pub fn limits_read(&self) -> PathBuf {
        self.root.join("limits-read.json")
    }
    /// Written by galata-watcher-stream only: the last account event
    /// handled, and what it holds and remembers (`stream::StreamState`).
    pub fn stream(&self) -> PathBuf {
        self.root.join("stream.json")
    }
    /// Written by the poll only: the outcome of the latest check.
    pub fn health(&self) -> PathBuf {
        self.root.join("health.json")
    }
    /// Appended by the poll only: every alert detected.
    pub fn alerts(&self) -> PathBuf {
        self.root.join("alerts.jsonl")
    }
    /// Appended by galata-notify only: every delivery attempt's outcome.
    pub fn deliveries(&self) -> PathBuf {
        self.root.join("notify").join("deliveries.jsonl")
    }
    /// Present while the watcher is known to be broken. galata-notify only.
    pub fn broken_flag(&self) -> PathBuf {
        self.root.join("notify").join("broken")
    }
    /// Written by the lane's launcher only, at every start: `send` or
    /// `silent`. Read by galata-notify and the API; never written by the
    /// API.
    pub fn delivery(&self) -> PathBuf {
        self.root.join("notify").join("delivery")
    }
}

/// How the lane delivers its messages, as its launcher last wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivering {
    Send,
    Silent,
}

impl Delivering {
    pub fn as_str(self) -> &'static str {
        match self {
            Delivering::Send => "send",
            Delivering::Silent => "silent",
        }
    }
}

/// `notify/delivery`: absent reads as sending, as every lane did before
/// silent delivery; anything but `send` or `silent` is an error.
pub fn delivering(paths: &Paths) -> io::Result<Delivering> {
    match fs::read_to_string(paths.delivery()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Delivering::Send),
        Err(e) => Err(e),
        Ok(s) => match s.trim() {
            "send" => Ok(Delivering::Send),
            "silent" => Ok(Delivering::Silent),
            other => Err(io::Error::other(format!("notify/delivery reads `{other}`; it must be `send` or `silent`"))),
        },
    }
}

/// Replace `path` with `bytes` so a reader sees the old file or the new one,
/// never a part of either: write a temporary file beside it, then rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile_in(dir, path)?;
    tmp.1.write_all(bytes)?;
    tmp.1.sync_all()?;
    drop(tmp.1);
    fs::rename(&tmp.0, path)
}

fn tempfile_in(dir: &Path, path: &Path) -> io::Result<(PathBuf, fs::File)> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    for n in 0..100u32 {
        let candidate = dir.join(format!(".{name}.tmp-{}-{n}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no free temporary file name"))
}

/// Write a value as pretty JSON, atomically.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    write_atomic(path, &bytes)
}

/// Read a JSON file; `None` when it does not exist.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Append one value as one JSON line, flushed to disk before returning.
pub fn append_line<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut line = serde_json::to_vec(value).map_err(io::Error::other)?;
    line.push(b'\n');
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(&line)?;
    file.sync_all()
}

/// Every line of a JSON-lines file that parses as `T`, in file order. A
/// missing file is empty. A line that does not parse (a torn last line
/// after a crash) is skipped rather than failing the whole read.
pub fn read_lines<T: DeserializeOwned>(path: &Path) -> io::Result<Vec<T>> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for line in io::BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str(&line) {
            out.push(v);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_atomic_write_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_torn_last_line_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("l.jsonl");
        append_line(&path, &serde_json::json!({"a": 1})).unwrap();
        fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"a\": 2").unwrap();
        let rows: Vec<serde_json::Value> = read_lines(&path).unwrap();
        assert_eq!(rows.len(), 1);
    }
}
