//! The daily digest against a local stand-in for galata-markets: a
//! Hyperliquid position, whose row carries no mark, is valued and measured
//! against its market's mark from the prices
//! (`hyperliquid-marks-from-market-prices`, task 2.2).

mod support;

use std::sync::{Arc, Mutex};

use galata_watcher::check::Markets;
use galata_watcher::digest;
use galata_watcher::files::Paths;
use serde_json::json;
use support::{Held, Shared, seen};

/// 07:05 UTC on 2026-11-20: the 07:00 digest is due.
const NOW: u64 = 1_795_158_300_000;

#[tokio::test]
async fn a_hyperliquid_positions_distance_to_liquidation_is_measured_from_its_markets_mark() {
    let held: Shared = Arc::new(Mutex::new(Held::default()));
    {
        let mut h = held.lock().unwrap();
        h.account("hyperliquid", "main");
        // As galata-markets serves them: no mark on the rows.
        h.set_now(
            "hyperliquid",
            "main",
            "positions",
            vec![
                support::row("hyperliquid", "main", NOW, json!({"ticker": "ETH", "size": "1", "mark": null, "liquidation_price": "2600"})),
                support::row("hyperliquid", "main", NOW, json!({"ticker": "HYPE", "size": "10", "mark": null, "liquidation_price": null})),
            ],
        );
        h.prices.insert("ETH".into(), json!({"price": seen("3000.5", NOW - 1_000), "mark": seen("3000", NOW - 1_000)}));
        h.prices.insert("HYPE".into(), json!({"price": seen("62.7", NOW - 1_000), "mark": seen("62.69", NOW - 1_000)}));
    }
    let url = support::serve(held.clone()).await;
    let (dir, token) = support::data(&url, json!({"digest": {"time": "07:00", "zone": "UTC"}}));
    let paths = Paths::new(dir.path());
    let m = Markets::new(&paths, token);

    let a = digest::run(&m, &paths, NOW).await.unwrap().expect("the 07:00 digest is due").alert;
    // 3,000 to 2,600 is 13.3% of the mark: a whole percent from 10% up.
    let eth = a.text.lines().find(|l| l.starts_with("ETH ")).unwrap_or_else(|| panic!("{}", a.text));
    assert!(eth.ends_with(" 13%"), "{eth:?} in\n{}", a.text);
    // Its dollar risk: 1 × the 3,000 mark.
    assert!(eth.starts_with("ETH long +$3,000 "), "{eth:?}");
    let hype = a.text.lines().find(|l| l.starts_with("HYPE ")).unwrap_or_else(|| panic!("{}", a.text));
    assert!(hype.ends_with(" –"), "no liquidation price: {hype:?}");
}
