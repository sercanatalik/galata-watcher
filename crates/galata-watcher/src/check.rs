//! The minute check: the call levels, judged from galata-markets' prices
//! since the previous check (`move-watcher-onto-markets`, design D4), and
//! each watched Hyperliquid position's distance to liquidation, judged
//! against its market's mark (`hyperliquid-marks-from-market-prices`, D2).
//!
//! Take-profits, stop-losses, liquidations and a Derive subaccount's near
//! liquidation come from the account stream instead (`stream`, design D1),
//! within seconds.
//!
//! [`run`] asks galata-markets and decides, but saves nothing. The caller
//! prints the alerts and only then calls [`commit`], so a crash in between
//! sends an alert twice rather than losing it. A check that fails saves
//! nothing but its failure in `health.json`.

use std::io;

use serde::{Deserialize, Serialize};

use crate::alert::Alert;
use crate::client::{AccountRef, Client, ClientError};
use crate::config::{self, Config};
use crate::files::{self, Paths};
use crate::levels;
use crate::nearliq;
use crate::source;
use crate::state::State;
use crate::stream;

#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    /// The configuration is missing or invalid: exit 2.
    #[error("configuration: {}", .0.join("; "))]
    Config(Vec<String>),
    /// galata-markets did not answer: exit 1.
    #[error("galata-markets: {0}")]
    Markets(#[from] ClientError),
    /// The data volume could not be read or written: exit 1.
    #[error("data: {0}")]
    Io(#[from] io::Error),
}

/// What the latest check found out about itself, for `/health`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Health {
    pub last_ok_ms: Option<u64>,
    pub last_error: Option<String>,
    pub last_error_ms: Option<u64>,
    pub config_version: Option<u64>,
}

/// A check's result, not yet saved.
#[derive(Debug)]
pub struct Outcome {
    pub alerts: Vec<Alert>,
    pub state: State,
    pub config: Config,
}

/// Read and check `config.json`.
pub fn load_config(paths: &Paths) -> Result<Config, CheckError> {
    let doc: serde_json::Value = files::read_json(&paths.config())?
        .ok_or_else(|| CheckError::Config(vec![format!("{} does not exist", paths.config().display())]))?;
    config::check(&doc).map(|c| c.config).map_err(CheckError::Config)
}

/// galata-markets, reached only when a mode has something to ask: a mode
/// with nothing due needs neither its address nor its token.
#[derive(Debug, Clone)]
pub struct Markets {
    paths: Paths,
    token_file: std::path::PathBuf,
}

impl Markets {
    pub fn new(paths: &Paths, token_file: impl Into<std::path::PathBuf>) -> Self {
        Self {
            paths: paths.clone(),
            token_file: token_file.into(),
        }
    }

    /// galata-markets at the configuration's `markets_url`, with the token
    /// file's token. Missing either is a configuration problem: exit 2.
    pub fn client(&self) -> Result<Client, CheckError> {
        let config = load_config(&self.paths)?;
        let url = config
            .markets_url
            .as_deref()
            .ok_or_else(|| CheckError::Config(vec!["`markets_url`: required: galata-markets' address, which the watcher reads everything from".into()]))?;
        Client::from_token_file(url, &self.token_file).map_err(|e| CheckError::Config(vec![format!("galata-markets token: {e}")]))
    }
}

/// Check the levels and the Hyperliquid positions once, as of `now_ms`.
/// Asks nothing while no level is armed and no Hyperliquid account can be
/// watched.
pub async fn run(galata: &Markets, paths: &Paths, now_ms: u64) -> Result<Outcome, CheckError> {
    let config = load_config(paths)?;
    let mut state = State::load(&paths.state())?;

    // Call levels, over the minutes since the previous check: each armed
    // market's high and low since then.
    let window = levels::window_start(state.last_ok_ms, now_ms);
    let markets = levels::markets_to_read(&config.levels, &state);
    // Near liquidation of Hyperliquid positions: their accounts named, or
    // every account galata-markets serves. Without `markets_url` nothing is
    // watched, and a first configuration may not have one yet.
    let near = config.markets_url.is_some()
        && config.accounts.as_ref().is_none_or(|named| named.iter().any(|a| a.venue == source::MARKETS_VENUE));
    let client = if markets.is_empty() && !near { None } else { Some(galata.client()?) };

    let mut alerts = match &client {
        Some(c) if !markets.is_empty() => {
            let ranges = source::prices(c, &markets, Some(window)).await?;
            levels::check(&config.levels, &ranges, &mut state, window, now_ms)
        }
        _ => Vec::new(),
    };
    if let Some(c) = client.as_ref().filter(|_| near) {
        alerts.extend(near_positions(c, &config, &mut state, now_ms).await?);
    }
    state.last_ok_ms = Some(now_ms);
    Ok(Outcome { alerts, state, config })
}

/// **Near liquidation of each watched Hyperliquid position**
/// (`hyperliquid-marks-from-market-prices`, D2): its mark from the market's
/// prices, since the account answer carries none, judged every minute, since
/// the stream sees a position only when it changes. A position without a
/// liquidation price, or whose mark is stale or not served, is not judged.
async fn near_positions(client: &Client, config: &Config, state: &mut State, now_ms: u64) -> Result<Vec<Alert>, CheckError> {
    let (watched, display) = stream::watched_named(config, client).await?;
    let accounts: Vec<AccountRef> = watched
        .into_iter()
        .filter(|a| a.venue == source::MARKETS_VENUE)
        .collect();
    if accounts.is_empty() {
        return Ok(Vec::new());
    }
    let positions = source::with_marks(client, source::positions(client, &accounts).await?, now_ms).await?;
    Ok(positions
        .iter()
        .filter_map(|p| {
            let (mark, liquidation) = (p.mark?, p.liquidation?);
            nearliq::position_alert(&mut state.near_positions, &p.account, display.of(&p.account), &p.market, p.size, mark, liquidation, config.near_liquidation_pct, now_ms)
        })
        .collect())
}

/// Save a check's outcome: alerts first, then state, then health.
pub fn commit(paths: &Paths, outcome: &Outcome) -> io::Result<()> {
    for a in &outcome.alerts {
        files::append_line(&paths.alerts(), a)?;
    }
    outcome.state.save(&paths.state())?;
    files::write_json(
        &paths.health(),
        &Health {
            last_ok_ms: outcome.state.last_ok_ms,
            last_error: None,
            last_error_ms: None,
            config_version: Some(outcome.config.version),
        },
    )
}

/// Record a failed check in `health.json`, keeping the last success.
pub fn record_failure(paths: &Paths, error: &CheckError, now_ms: u64) -> io::Result<()> {
    let mut health: Health = files::read_json(&paths.health())?.unwrap_or_default();
    health.last_error = Some(error.to_string());
    health.last_error_ms = Some(now_ms);
    files::write_json(&paths.health(), &health)
}
