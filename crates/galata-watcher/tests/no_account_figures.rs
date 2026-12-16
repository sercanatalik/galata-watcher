//! No alert text carries an account's address or value, whatever the fills
//! and positions. A small deterministic generator stands in for a
//! property-testing crate.
//!
//! The one alert that names a value is a Derive subaccount's near
//! liquidation, as `account-alerts` requires of it; it is the stream's own
//! test's (`stream.rs`).

use std::collections::HashMap;

use galata_watcher::client::{AccountRef, Row};
use galata_watcher::config;
use galata_watcher::source::Position;
use galata_watcher::stream::{COMBINE_MS, HOLD_MS, StreamState};
use rust_decimal::Decimal;
use serde_json::json;

const ME: &str = "0x00000000000000000000000000000000000000aa";

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn dec(&mut self, max: u64) -> Decimal {
        Decimal::new((self.below(max * 1000) + 1) as i64, 3)
    }
}

fn account_value() -> String {
    let text = std::fs::read_to_string(format!("{}/tests/fixtures/clearinghouseState.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    let value: Decimal = state["marginSummary"]["accountValue"].as_str().unwrap().parse().unwrap();
    galata_watcher::alert::amount(value)
}

fn row(fields: serde_json::Value) -> Row {
    let mut r = json!({"venue": "hyperliquid", "account": "acct", "dex": null, "at_micros": 0, "recv_micros": 0});
    for (k, v) in fields.as_object().unwrap() {
        r[k] = v.clone();
    }
    r.as_object().unwrap().clone()
}

#[test]
fn no_stream_alert_names_the_address_or_the_account_value() {
    let config = config::check(&json!({"telegram_chat": "1"})).unwrap().config;
    let value = account_value();
    let acct = AccountRef::new("hyperliquid", "acct");
    let types = ["Stop Market", "Take Profit Limit", "Trailing Stop Market", "Limit", "Odd"];
    let markets = ["BTC", "ETH", "NVDA"];
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut checked = 0;

    for round in 0..300u64 {
        let now = 1_795_000_000_000 + round * 60_000;
        let mut s = StreamState::default();
        let mut alerts = Vec::new();
        for i in 0..rng.below(8) + 1 {
            let order = (rng.below(5) + 1).to_string();
            let at = (now - rng.below(20 * 60_000)) * 1_000;
            if rng.below(4) != 0 {
                let update = row(json!({"ticker": markets[rng.below(3) as usize], "order_id": order, "side": "ask",
                    "order_type": types[rng.below(types.len() as u64) as usize], "is_trigger": rng.below(2) == 0,
                    "size": "1", "remaining": "0", "status": "filled", "at_micros": at}));
                alerts.extend(s.handle(&acct, "order_updates", &[update], &config, now));
            }
            let fill = row(json!({"ticker": markets[rng.below(3) as usize], "dex": if rng.below(3) == 0 { json!("xyz") } else { json!(null) },
                "order_id": order, "trade_id": format!("{round}-{i}"), "side": if rng.below(2) == 0 { "ask" } else { "bid" },
                "price": rng.dec(100_000).to_string(), "size": rng.dec(50).to_string(), "direction": "Close Long",
                "liquidated": rng.below(5) == 0, "at_micros": at}));
            alerts.extend(s.handle(&acct, "fills", &[fill], &config, now));
        }
        let positions: Vec<Row> = (0..3)
            .map(|_| {
                let mark = rng.dec(100_000);
                row(json!({"ticker": "ETH", "size": rng.dec(10).to_string(), "mark": mark.to_string(),
                    "liquidation_price": (mark * Decimal::new(90, 2)).to_string()}))
            })
            .collect();
        alerts.extend(s.handle(&acct, "positions", &positions, &config, now));
        alerts.extend(s.tick(&config, now + COMBINE_MS));
        alerts.extend(s.tick(&config, now + HOLD_MS));

        for a in alerts {
            for t in [a.text.as_str(), a.html.as_deref().unwrap_or("")] {
                assert!(!t.to_lowercase().contains(&ME[2..]), "{t}");
                assert!(!t.contains(&value), "{t} contains the account value {value}");
            }
            checked += 1;
        }
    }
    assert!(checked > 300, "the generator produced too few alerts ({checked})");
}

#[test]
fn a_liquidation_reads_account_market_side_size_and_price() {
    let m = galata_watcher::alert::position_liquidated_message("acct", "BTC", true, "1.6".parse().unwrap(), "62151".parse().unwrap(), false, 0);
    assert_eq!(m.plain(), "BTC long LIQUIDATED on acct: 1.6 at 62,151");
}

#[test]
fn no_pnl_summary_names_the_address_or_the_account_value() {
    let text = std::fs::read_to_string(format!("{}/tests/fixtures/clearinghouseState.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    let acct = AccountRef::new("hyperliquid", "acct");
    let positions: Vec<Position> = state["assetPositions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let p = &p["position"];
            let size: Decimal = p["szi"].as_str().unwrap().parse().unwrap();
            let worth: Decimal = p["positionValue"].as_str().unwrap().parse().unwrap();
            Position { account: acct.clone(), market: p["coin"].as_str().unwrap().into(), size, mark: Some(worth / size.abs()), liquidation: None, delta: None }
        })
        .collect();
    let value: Decimal = state["marginSummary"]["accountValue"].as_str().unwrap().parse().unwrap();
    // As a figure would read in any of the watcher's formats.
    let forms = [
        galata_watcher::alert::amount(value),
        galata_watcher::daypnl::usd(value)[1..].to_string(),
        galata_watcher::daypnl::usd_short(value)[1..].to_string(),
    ];
    // An idle account beside the held one, left out of the summary.
    let idle = AccountRef::new("derive-xyz", "sub_a");
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);

    for _ in 0..300 {
        let windows = vec![(
            acct.clone(),
            galata_watcher::pnl::Windows {
                day: maybe_signed(&mut rng, 100_000),
                month: maybe_signed(&mut rng, 100_000),
                all_time: maybe_signed(&mut rng, 100_000),
                value_change: false,
            },
        )];
        let mut windows = windows;
        if rng.below(2) == 0 {
            let none_or_zero = |rng: &mut Rng| if rng.below(2) == 0 { None } else { Some(Decimal::ZERO) };
            let w = galata_watcher::pnl::Windows {
                day: none_or_zero(&mut rng),
                month: maybe_signed(&mut rng, 1_000),
                all_time: maybe_signed(&mut rng, 1_000),
                value_change: true,
            };
            windows.insert(rng.below(2) as usize, (idle.clone(), w));
        }
        let mut held = Vec::new();
        let mut pnl = HashMap::new();
        for p in &positions {
            if rng.below(2) == 0 {
                held.push(p.clone());
                if let Some(d) = maybe_signed(&mut rng, 10_000) {
                    pnl.insert(galata_watcher::daypnl::key(p), d);
                }
            }
        }
        let m = galata_watcher::pnl::message("14:30", &windows, &held, &pnl, &[]);
        for t in [m.plain(), m.html()] {
            assert!(!t.to_lowercase().contains(&ME[2..]), "{t}");
            for f in &forms {
                assert!(!t.contains(f.as_str()), "{t} contains the account value {f}");
            }
        }
    }
}

#[test]
fn no_algo_book_update_names_the_address_or_the_account_value() {
    use galata_watcher::algoupdate::{Book, Holding, Part, Strategy, Trade};
    let value = account_value();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..300 {
        let strategies: Vec<Strategy> = (0..rng.below(4) + 1)
            .map(|i| {
                let account = if rng.below(2) == 0 { AccountRef::new("hyperliquid", "acct") } else { AccountRef::new("paper", "p1") };
                let holdings: Vec<Holding> = (0..rng.below(3))
                    .map(|j| Holding {
                        market: ["BTC", "ETH", "xyz:NVDA"][j as usize].into(),
                        value: maybe_signed(&mut rng, 100_000),
                        unrealised: maybe_signed(&mut rng, 10_000),
                    })
                    .collect();
                Strategy {
                    part: if account.venue == "paper" { Part::Paper } else { Part::Live },
                    account,
                    name: ["a1", "a2", "hyperliquid", "opening"][i as usize].into(),
                    windows: [0; 5].map(|_| maybe_signed(&mut rng, 100_000)),
                    from_us: (rng.below(3) == 0).then_some(1_795_000_000_000_000),
                    holds: !holdings.is_empty(),
                    holdings,
                }
            })
            .collect();
        let trades: Vec<Trade> = (0..rng.below(4))
            .map(|i| Trade {
                strategy: "a1".into(),
                trade: galata_watcher::pnl::Trade {
                    market: ["BTC", "ETH", "xyz:NVDA", "SOL"][i as usize].into(),
                    side: if rng.below(2) == 0 { galata_watcher::alert::Side::Buy } else { galata_watcher::alert::Side::Sell },
                    size: rng.dec(1_000),
                    price: rng.dec(100_000),
                    time_ms: 1_795_000_000_000 - rng.below(1_000_000_000),
                    mark: None,
                },
            })
            .collect();
        let unreadable = if rng.below(4) == 0 { vec![AccountRef::new("hyperliquid", "acct")] } else { Vec::new() };
        let book = Book { strategies, unreadable, trades, zone: "UTC".into() };
        let m = galata_watcher::algoupdate::message("14:00", &book, &Default::default(), 1_795_000_000_000);
        for t in [m.plain(), m.html()] {
            assert!(!t.to_lowercase().contains(&ME[2..]), "{t}");
            assert!(!t.contains(value.as_str()), "{t} contains the account value {value}");
        }
    }
}

/// A signed amount up to `max`, or now and then none.
fn maybe_signed(rng: &mut Rng, max: u64) -> Option<Decimal> {
    if rng.below(5) == 0 {
        return None;
    }
    let d = rng.dec(max);
    Some(if rng.below(2) == 0 { d } else { -d })
}

#[test]
fn no_move_alert_names_the_address_or_the_account_value() {
    let value = account_value();
    let mut rng = Rng(0x6a09_e667_f3bc_c908);
    for _ in 0..300 {
        let moves: Vec<galata_watcher::moves::Move> = (0..rng.below(5) + 1)
            .map(|i| galata_watcher::moves::Move {
                market: ["BTC", "ETH", "xyz:NVDA", "SOL", "HYPE"][i as usize].into(),
                from: rng.dec(100_000),
                to: rng.dec(100_000),
                day: Some(rng.dec(100_000)),
            })
            .collect();
        let a = galata_watcher::moves::alert(&moves, 1_795_000_000_000);
        for t in [a.text.as_str(), a.html.as_deref().unwrap()] {
            assert!(!t.to_lowercase().contains(&ME[2..]), "{t}");
            assert!(!t.contains(&value), "{t} contains the account value {value}");
        }
    }
}
