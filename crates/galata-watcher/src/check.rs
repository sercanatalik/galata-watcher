//! The minute check: the call levels, judged from galata-markets' prices
//! since the previous check (`move-watcher-onto-markets`, design D4).
//!
//! Take-profits, stop-losses, liquidations and near-liquidation come from
//! the account stream instead (`stream`, design D1), within seconds.
//!
//! [`run`] asks galata-markets and decides, but saves nothing. The caller
//! prints the alerts and only then calls [`commit`], so a crash in between
//! sends an alert twice rather than losing it. A check that fails saves
//! nothing but its failure in `health.json`.

use std::io;

use serde::{Deserialize, Serialize};

use crate::alert::Alert;
use crate::client::{Client, ClientError};
use crate::config::{self, Config};
use crate::files::{self, Paths};
use crate::levels;
use crate::source;
use crate::state::State;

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

/// Check the levels once, as of `now_ms`. Asks nothing while no level is
/// armed.
pub async fn run(galata: &Markets, paths: &Paths, now_ms: u64) -> Result<Outcome, CheckError> {
    let config = load_config(paths)?;
    let mut state = State::load(&paths.state())?;

    // Call levels, over the minutes since the previous check: each armed
    // market's high and low since then.
    let window = levels::window_start(state.last_ok_ms, now_ms);
    let markets = levels::markets_to_read(&config.levels, &state);
    let ranges = if markets.is_empty() { Default::default() } else { source::prices(&galata.client()?, &markets, Some(window)).await? };
    let alerts = levels::check(&config.levels, &ranges, &mut state, window, now_ms);
    state.last_ok_ms = Some(now_ms);
    Ok(Outcome { alerts, state, config })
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
