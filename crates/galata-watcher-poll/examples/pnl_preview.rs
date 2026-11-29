//! Print the PnL summary as it would be sent now, ignoring the slot,
//! quiet hours and `pnl.json`. Reads the configuration in `--data` and
//! galata-markets, with the token in `--markets-token-file`
//! (`var/secrets/lane/markets_token` by default), and nothing else; writes
//! nothing.
//!
//! ```sh
//! cargo run -p galata-watcher-poll --example pnl_preview -- --data var/data          # HTML
//! cargo run -p galata-watcher-poll --example pnl_preview -- --data var/data --plain  # plain text
//! ```
//!
//! To see it in Telegram:
//! `... | galata-notify --data <dir with config.json> --alert-id pnl-test --html --token-file <token>`.

use std::time::{SystemTime, UNIX_EPOCH};

use galata_watcher::check;
use galata_watcher::daypnl::{DAY_MS, day_pnl};
use galata_watcher::files::Paths;
use galata_watcher::pnl::{self, LAST_TRADES};
use galata_watcher::{source, stream};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let data = args.iter().position(|a| a == "--data").and_then(|i| args.get(i + 1)).ok_or("--data DIR is required")?;
    let plain = args.iter().any(|a| a == "--plain");
    let token = args
        .iter()
        .position(|a| a == "--markets-token-file")
        .and_then(|i| args.get(i + 1))
        .map_or("var/secrets/lane/markets_token", String::as_str);

    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let paths = Paths::new(data);
    let config = check::load_config(&paths)?;
    let client = check::Markets::new(&paths, token).client()?;

    let (accounts, display) = stream::watched_named(&config, &client).await?;
    let mut windows = Vec::new();
    let mut fills = Vec::new();
    for a in &accounts {
        windows.push((a.clone(), pnl::windows(&client, a, now).await?));
        fills.extend(source::fills(&client, a, now - 30 * DAY_MS, now + 1).await?);
    }
    let positions = source::with_marks(&client, source::positions(&client, &accounts).await?, now).await?;
    let day = day_pnl(&client, &positions, now).await?;
    let trades = pnl::trade_marks(&client, pnl::last_trades(&fills, LAST_TRADES), &fills, &positions, now).await?;
    let trades: Vec<_> = trades.into_iter().map(|t| (pnl::age(t.time_ms, now), t)).collect();
    let time = pnl::trade_time(now, now, &config.digest.zone);
    let underlying = pnl::underlying_marks(&client, &positions, now).await?;
    let m = pnl::message_named(&format!("{time} (test)"), &windows, &positions, &day, &trades, &underlying, &display);
    // The book's risk ends the summary as it is sent.
    let m = galata_watcher::risk::with_risk(m, &galata_watcher::risk::fetch(&client, now).await);
    println!("{}", if plain { m.plain() } else { m.html() });
    Ok(())
}
