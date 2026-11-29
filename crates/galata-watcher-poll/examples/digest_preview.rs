//! Print the daily digest as it would be sent now, ignoring the digest time
//! and `digest.json`. Reads the configuration, state and alert history in
//! `--data`, and the venue; writes nothing.
//!
//! ```sh
//! cargo run -p galata-watcher-poll --example digest_preview -- --data var/data          # HTML
//! cargo run -p galata-watcher-poll --example digest_preview -- --data var/data --plain  # plain text
//! ```
//!
//! To see it in Telegram:
//! `... | galata-notify --data <dir with config.json> --alert-id digest-test --html --token-file <token>`.

use std::time::{SystemTime, UNIX_EPOCH};

use galata_watcher::check;
use galata_watcher::daypnl::{DAY_MS, day_pnl};
use galata_watcher::digest::{self, Sent};
use galata_watcher::files::{self, Paths};
use galata_watcher::state::State;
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

    let state = State::load(&paths.state())?;
    let (accounts, display) = stream::watched_named(&config, &client).await?;
    let positions = source::with_marks(&client, source::positions(&client, &accounts).await?, now).await?;
    let orders = source::open_orders(&client, &accounts).await?;
    let pnl = day_pnl(&client, &positions, now).await?;
    let armed = config.levels.iter().filter(|l| state.is_armed(l)).count();
    let sent: Sent = files::read_json(&paths.digest())?.unwrap_or_default();
    let (alerts, undelivered) = digest::counts(&paths, sent.last_ms.unwrap_or(now.saturating_sub(DAY_MS)))?;
    // Today's local date, as the digest names it once its time has passed.
    let today = digest::due(&config, &Sent::default(), now).unwrap_or_else(|| "today".into());
    let date = format!("{today} (test)");
    let underlying = galata_watcher::pnl::underlying_marks(&client, &positions, now).await?;
    let m = digest::message_named(&date, &positions, &pnl, &orders, armed, alerts, undelivered, &underlying, &display);
    println!("{}", if plain { m.plain() } else { m.html() });
    Ok(())
}
