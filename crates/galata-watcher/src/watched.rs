//! **The shared watchlist, as a check reads it** (`price-move-alerts`,
//! `dynamic-watchlist-on-bus`): galata-markets' `/v1/watchlist` at each check,
//! and the last list read when it cannot be — so a check that cannot reach the
//! list keeps checking what it last knew, and no pin is lost to an outage.

use crate::check::{self, CheckError};
use crate::files::{self, Paths};
use crate::source;

/// The markets to check now, in the watchlist's order: read from
/// galata-markets and kept, or the kept list where the read fails. Empty
/// where nothing was ever read.
pub async fn read(galata: &check::Markets, paths: &Paths) -> Result<Vec<String>, CheckError> {
    let read = match galata.client() {
        Ok(client) => source::watchlist(&client).await.map_err(|e| e.to_string()),
        Err(error) => Err(error.to_string()),
    };
    Ok(match read {
        Ok(markets) => {
            if let Err(error) = files::write_json(&paths.watchlist(), &markets) {
                eprintln!("the watchlist read could not be kept: {error}");
            }
            markets
        }
        Err(error) => {
            let kept: Vec<String> = files::read_json(&paths.watchlist())?.unwrap_or_default();
            eprintln!(
                "the watchlist could not be read from galata-markets ({error}); checking the last \
                 one read, {} markets",
                kept.len()
            );
            kept
        }
    })
}
