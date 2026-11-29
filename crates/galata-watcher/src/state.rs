//! What the minute check remembers between checks, in `state.json`: which
//! levels have fired, the last near-liquidation alert of each Hyperliquid
//! position, and when it last succeeded. Only the poll writes it;
//! the API reads it to show which levels have fired. What the stream
//! remembers is its own, in `stream.json`.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::Level;
use crate::files;
use crate::nearliq::NearSent;

/// A `state.json` saved by a watcher that read fills from the venue also
/// holds its fill cursor and near-liquidation record; they are read past.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// Levels that have fired, by level id, at the generation they fired at.
    #[serde(default)]
    pub fired: BTreeMap<String, Fired>,
    /// The last near-liquidation alert of each Hyperliquid position, by
    /// `venue/alias/market` (`hyperliquid-marks-from-market-prices`, D3).
    /// Not `near`: the venue-reading watcher saved one of another shape.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub near_positions: BTreeMap<String, NearSent>,
    /// When the last check succeeded.
    pub last_ok_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fired {
    pub generation: u64,
    pub at_ms: u64,
}

impl State {
    pub fn load(path: &Path) -> io::Result<Self> {
        Ok(files::read_json(path)?.unwrap_or_default())
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        files::write_json(path, self)
    }

    /// When `level` fired, if it has fired at its current generation. A
    /// firing at an older generation was undone by a re-arm.
    pub fn fired_at(&self, level: &Level) -> Option<u64> {
        self.fired
            .get(&level.id)
            .filter(|f| f.generation == level.generation)
            .map(|f| f.at_ms)
    }

    pub fn is_armed(&self, level: &Level) -> bool {
        self.fired_at(level).is_none()
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Direction;

    fn level(generation: u64) -> Level {
        Level {
            id: "l".into(),
            market: "BTC".into(),
            price: rust_decimal::Decimal::from(58_000),
            direction: Direction::Below,
            note: None,
            generation,
        }
    }

    #[test]
    fn a_round_trip_keeps_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = State {
            last_ok_ms: Some(2_000),
            ..State::default()
        };
        s.fired.insert("l".into(), Fired { generation: 2, at_ms: 9 });
        s.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap(), s);
    }

    #[test]
    fn a_crash_mid_write_leaves_the_previous_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let s = State {
            last_ok_ms: Some(1),
            ..State::default()
        };
        s.save(&path).unwrap();
        // What a crash between writing and renaming leaves behind.
        std::fs::write(dir.path().join(".state.json.tmp-1-0"), b"{\"last_ok_ms\": 99, \"fi").unwrap();
        assert_eq!(State::load(&path).unwrap(), s);
    }

    #[test]
    fn no_file_is_a_fresh_state() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(State::load(&dir.path().join("state.json")).unwrap(), State::default());
    }

    #[test]
    fn a_re_arm_undoes_an_older_firing() {
        let mut s = State::default();
        s.fired.insert("l".into(), Fired { generation: 0, at_ms: 9 });
        assert!(!s.is_armed(&level(0)));
        assert!(s.is_armed(&level(1)));
    }

    #[test]
    fn a_state_saved_by_the_venue_reading_watcher_still_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, br#"{"cursor_ms": 5, "seen": {"7": 900}, "near": {}, "fired": {"l": {"generation": 2, "at_ms": 9}}, "last_ok_ms": 2}"#).unwrap();
        let s = State::load(&path).unwrap();
        assert_eq!((s.last_ok_ms, s.fired["l"].generation), (Some(2), 2));
        assert!(s.near_positions.is_empty(), "the legacy `near` is not read as it");
    }

    #[test]
    fn near_positions_are_saved_and_read_back_and_absent_when_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = State::default();
        s.save(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("near_positions"), "absent when none");
        s.near_positions.insert(
            "hyperliquid/main/ETH".into(),
            NearSent {
                at_ms: 7,
                distance_pct: "13.3333".parse().unwrap(),
            },
        );
        s.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap(), s);
    }
}
