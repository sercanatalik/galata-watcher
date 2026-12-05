//! The entries the voice service has taken in, and their clips, kept on
//! disk.
//!
//! One JSON line per entry in `entries.jsonl`, each clip in `clips/`, and
//! the highest identifier ever used in `sequence`, so that identifiers keep
//! rising after a restart even when the newest entries have been removed.
//!
//! An entry is numbered when it is complete: its script made and its clip
//! rendered or given up. So entries appear in the order of their numbers,
//! and a client that asks for what follows the last number it saw misses
//! none.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use galata_watcher::alert::{Kind, Topic};
use galata_watcher::files;
use serde::{Deserialize, Serialize};

use crate::render::Clip;
use crate::script::Wording;

/// One message taken in, as a client lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Only ever increases: a client asks for what follows the last it saw.
    pub seq: u64,
    /// The message's own identifier, as the watcher gave it.
    pub id: String,
    pub topic: Topic,
    pub kind: Kind,
    /// When the message's event happened, as the watcher gave it.
    pub time_ms: u64,
    /// When the voice service took it in.
    pub taken_ms: u64,
    /// The message as written.
    pub text: String,
    /// The message as spoken.
    pub script: String,
    /// How the script came by its words.
    pub wording: Wording,
    /// Whether it was marked to be spoken.
    pub speak: bool,
    /// Its clip, where one was rendered and is still kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<Clip>,
    /// Why it has no clip, where rendering one failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_error: Option<String>,
}

/// An entry before the store has numbered it.
#[derive(Debug, Clone)]
pub struct Draft {
    pub id: String,
    pub topic: Topic,
    pub kind: Kind,
    pub time_ms: u64,
    pub taken_ms: u64,
    pub text: String,
    pub script: String,
    pub wording: Wording,
    pub speak: bool,
    /// The rendered clip and the file it was rendered to, which the store
    /// takes into its own keeping.
    pub clip: Option<(Clip, PathBuf)>,
    pub clip_error: Option<String>,
}

/// Today's counts, for health.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub unrecognised: u64,
    pub failed_renders: u64,
    pub fallbacks: u64,
}

struct Inner {
    entries: Vec<Entry>,
    /// The highest identifier used so far.
    last: u64,
    /// Every message identifier taken in, recorded or still being worked on.
    seen: HashSet<String>,
    /// For naming a clip's file before its entry has a number.
    scratch: u64,
}

pub struct Store {
    dir: PathBuf,
    inner: Mutex<Inner>,
}

impl Store {
    /// Open the store in `dir`, reading what an earlier run left there.
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(dir.join("clips"))?;
        // A clip left half-made by a run that was stopped.
        for file in std::fs::read_dir(dir.join("clips"))?.flatten() {
            if file.file_name().to_string_lossy().starts_with("making-") {
                let _ = std::fs::remove_file(file.path());
            }
        }
        let entries: Vec<Entry> = files::read_lines(&entries_path(&dir))?;
        let recorded: u64 = files::read_json(&sequence_path(&dir))?.unwrap_or(0);
        let last = entries.iter().map(|e| e.seq).max().unwrap_or(0).max(recorded);
        let seen = entries.iter().map(|e| e.id.clone()).collect();
        Ok(Self { dir, inner: Mutex::new(Inner { entries, last, seen, scratch: 0 }) })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Claim a message identifier. False when it was taken in before, so the
    /// caller makes nothing more of it.
    pub fn claim(&self, id: &str) -> bool {
        self.inner.lock().expect("the store's lock").seen.insert(id.to_string())
    }

    /// A file to render a clip to, before its entry has a number.
    pub fn scratch_clip(&self) -> PathBuf {
        let mut inner = self.inner.lock().expect("the store's lock");
        inner.scratch += 1;
        self.dir.join("clips").join(format!("making-{}-{}.m4a", std::process::id(), inner.scratch))
    }

    /// Where an entry's clip is kept.
    pub fn clip_path(&self, seq: u64) -> PathBuf {
        self.dir.join("clips").join(format!("{seq}.m4a"))
    }

    /// Number an entry and write it to disk, taking its clip into keeping.
    pub fn append(&self, draft: Draft) -> io::Result<Entry> {
        let mut inner = self.inner.lock().expect("the store's lock");
        let seq = inner.last + 1;
        // The sequence first: a crash between the writes skips a number,
        // and never gives one out twice.
        files::write_json(&sequence_path(&self.dir), &seq)?;
        inner.last = seq;
        let (clip, mut clip_error) = (draft.clip, draft.clip_error);
        let clip = match clip {
            Some((clip, made)) => match std::fs::rename(&made, self.clip_path(seq)) {
                Ok(()) => Some(clip),
                Err(e) => {
                    clip_error = Some(format!("the clip could not be kept: {}", e.kind()));
                    None
                }
            },
            None => None,
        };
        let entry = Entry {
            seq,
            id: draft.id,
            topic: draft.topic,
            kind: draft.kind,
            time_ms: draft.time_ms,
            taken_ms: draft.taken_ms,
            text: draft.text,
            script: draft.script,
            wording: draft.wording,
            speak: draft.speak,
            clip,
            clip_error,
        };
        files::append_line(&entries_path(&self.dir), &entry)?;
        inner.entries.push(entry.clone());
        Ok(entry)
    }

    /// Every entry after `after`, in order of identifier, of the topics
    /// named or of all, at most `limit`.
    pub fn after(&self, after: u64, topics: Option<&[Topic]>, limit: usize) -> Vec<Entry> {
        let inner = self.inner.lock().expect("the store's lock");
        inner.entries.iter().filter(|e| e.seq > after && topics.is_none_or(|t| t.contains(&e.topic))).take(limit).cloned().collect()
    }

    /// Every entry, in order.
    pub fn all(&self) -> Vec<Entry> {
        self.after(0, None, usize::MAX)
    }

    pub fn get(&self, seq: u64) -> Option<Entry> {
        self.inner.lock().expect("the store's lock").entries.iter().find(|e| e.seq == seq).cloned()
    }

    /// The highest identifier used.
    pub fn last(&self) -> u64 {
        self.inner.lock().expect("the store's lock").last
    }

    /// The counts of entries taken in since `since_ms`.
    pub fn counts(&self, since_ms: u64) -> Counts {
        let inner = self.inner.lock().expect("the store's lock");
        let mut counts = Counts::default();
        for e in inner.entries.iter().filter(|e| e.taken_ms >= since_ms) {
            match e.wording {
                Wording::Unreadable { .. } => counts.unrecognised += 1,
                Wording::Fallback { .. } => counts.fallbacks += 1,
                _ => {}
            }
            if e.clip_error.is_some() {
                counts.failed_renders += 1;
            }
        }
        counts
    }

    /// Remove what is no longer kept: every entry taken in before
    /// `keep_from_ms`, with its clip; then, while the clips together are
    /// over `cap_bytes`, the oldest clips, their entries staying listed
    /// without one.
    pub fn tidy(&self, keep_from_ms: u64, cap_bytes: u64) -> io::Result<()> {
        let mut inner = self.inner.lock().expect("the store's lock");
        let mut changed = false;
        let (kept, gone): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut inner.entries).into_iter().partition(|e| e.taken_ms >= keep_from_ms);
        inner.entries = kept;
        for e in &gone {
            let _ = std::fs::remove_file(self.clip_path(e.seq));
            inner.seen.remove(&e.id);
            changed = true;
        }
        let mut held: u64 = inner.entries.iter().filter_map(|e| e.clip.map(|c| c.bytes)).sum();
        for i in 0..inner.entries.len() {
            if held <= cap_bytes {
                break;
            }
            if let Some(clip) = inner.entries[i].clip.take() {
                let _ = std::fs::remove_file(self.clip_path(inner.entries[i].seq));
                held -= clip.bytes;
                changed = true;
            }
        }
        if changed {
            let mut lines = Vec::new();
            for e in &inner.entries {
                serde_json::to_writer(&mut lines, e).map_err(io::Error::other)?;
                lines.push(b'\n');
            }
            files::write_atomic(&entries_path(&self.dir), &lines)?;
        }
        Ok(())
    }
}

fn entries_path(dir: &Path) -> PathBuf {
    dir.join("entries.jsonl")
}

fn sequence_path(dir: &Path) -> PathBuf {
    dir.join("sequence")
}
