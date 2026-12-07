//! Print the market update as it would be sent now, ignoring the slot,
//! the switch and `markets.json`. Reads the configuration in
//! `--data`, and the shared watchlist and prices from galata-markets, with
//! the token in `--markets-token-file` (`var/secrets/lane/markets_token` by
//! default), and nothing else; writes nothing.
//!
//! ```sh
//! cargo run -p galata-watcher-poll --example markets_preview -- --data var/data          # HTML
//! cargo run -p galata-watcher-poll --example markets_preview -- --data var/data --plain  # plain text
//! ```
//!
//! To see it in Telegram:
//! `... | galata-notify --data <dir with config.json> --alert-id markets-test --html --token-file <token>`.

use std::time::{SystemTime, UNIX_EPOCH};

use galata_watcher::check;
use galata_watcher::files::Paths;
use galata_watcher::markets;
use galata_watcher::pnl;
use galata_watcher::source;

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
    let watchlist = source::watchlist(&client).await?;
    if watchlist.is_empty() {
        return Err("galata-markets' shared watchlist holds no Hyperliquid perpetual: nothing would be sent".into());
    }
    let quotes = markets::quotes(&client, &watchlist, true, now).await?;
    let time = pnl::trade_time(now, now, &config.digest.zone);
    let m = markets::message(&format!("{time} (test)"), &watchlist, &quotes, &config.market_classes);
    println!("{}", if plain { m.plain() } else { m.html() });
    Ok(())
}
