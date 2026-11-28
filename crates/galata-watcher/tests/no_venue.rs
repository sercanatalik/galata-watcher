//! **The watcher asks no venue** (`move-watcher-onto-markets`, task 5.1):
//! everything it reads comes from galata-markets. This reads the watcher's
//! own sources, every crate's code and examples, the lane's flows, the
//! manifests and the image, for a venue's address or the name of a venue's
//! query, and for the venue client the watcher used to pin.

use std::path::{Path, PathBuf};

/// What reaching a venue would take: its hosts, and the names of the
/// questions the watcher used to put to Hyperliquid's info endpoint.
const VENUE: &[&str] = &[
    "api.hyperliquid",
    "hyperliquid-testnet",
    "api.hyperliquid-testnet",
    "/info",
    "metaAndAssetCtxs",
    "clearinghouseState",
    "userFills",
    "userFunding",
    "candleSnapshot",
    "historicalOrders",
    "perpDexs",
    "openOrders",
    "\"portfolio\"",
    "api.lyra",
    "api.derive",
    "derive.xyz/",
    "galata-desk-core",
    "galata_desk_core",
    "info_url",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs" || x == "py" || x == "toml") {
            out.push(p);
        }
    }
}

#[test]
fn no_source_names_a_venue_endpoint() {
    let root = root();
    let mut files = Vec::new();
    for crate_dir in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
        for part in ["src", "examples"] {
            walk(&crate_dir.path().join(part), &mut files);
        }
        files.push(crate_dir.path().join("Cargo.toml"));
    }
    walk(&root.join("lane/flows"), &mut files);
    for f in ["Cargo.toml", "Dockerfile", "compose.yaml", "lane/lane.toml", "lane/pyproject.toml"] {
        files.push(root.join(f));
    }
    assert!(files.len() > 30, "too few files read: {}", files.len());
    let mut found = Vec::new();
    for f in &files {
        let Ok(text) = std::fs::read_to_string(f) else { continue };
        for (n, line) in text.lines().enumerate() {
            for v in VENUE {
                if line.contains(v) {
                    found.push(format!("{}:{}: {v}", f.strip_prefix(&root).unwrap().display(), n + 1));
                }
            }
        }
    }
    assert!(found.is_empty(), "the watcher names a venue:\n{}", found.join("\n"));
}

#[test]
fn the_lock_holds_no_venue_client() {
    let lock = std::fs::read_to_string(root().join("Cargo.lock")).unwrap();
    assert!(!lock.contains("name = \"galata-desk-core\""), "galata-desk-core is still locked");
}
