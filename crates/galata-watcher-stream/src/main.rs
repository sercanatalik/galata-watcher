//! galata-watcher-stream: alerts from galata-markets' account stream, as they
//! arrive (`move-watcher-onto-markets`, design D1).
//!
//! ```text
//! galata-watcher-stream --data /data [--markets-token-file /run/secrets/markets_token]
//! ```
//!
//! It runs until its standard input closes. The lane's `watch-the-stream`
//! flow runs it, and the two speak in lines:
//!
//! | It prints | The flow |
//! |---|---|
//! | `{"alert": {…}}` | emits the alert as `account.<kind>` |
//! | `{"mark": n}` | writes `n` back on standard input once it has emitted every alert printed before it |
//!
//! **Each alert is recorded in `alerts.jsonl` before it is printed**, for the
//! alert history, as the minute check's are.
//!
//! **`stream.json` moves only on an acknowledged mark.** Each mark stands for
//! the state as it was when it was printed: the last event handled, the fills
//! held, the orders remembered. Acknowledged, that state is saved. A crash in
//! between resumes from the mark before, alerts again what followed it, and
//! galata-notify's record of each alert id sends it once.
//!
//! On start it reads galata-markets' history from the last event handled,
//! then follows the live stream after it. A dropped stream is opened again
//! after the last event handled; a resume point the stream no longer holds is
//! read from history. galata-markets being down is waited out, never an exit.
//!
//! | code | meaning |
//! |---|---|
//! | 0 | standard input closed: the flow is done with it |
//! | 1 | the data volume failed |
//! | 2 | invalid configuration, or no galata-markets token |
//! | 3 | no `markets_url` in the configuration: nothing to follow |

use std::collections::VecDeque;
use std::io::Write;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use galata_watcher::alert::{Alert, Topic};
use galata_watcher::check::{self, CheckError};
use galata_watcher::client::{AccountRef, Client, ClientError, LiveEvent};
use galata_watcher::config::Config;
use galata_watcher::files::{self, Paths};
use galata_watcher::stream::{self, StreamState};
use serde_json::json;
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;

/// How often the configuration is read again.
const RELOAD: Duration = Duration::from_secs(10);
/// How often the accounts followed are asked again: a new Derive subaccount
/// is followed within this.
const REFRESH: Duration = Duration::from_secs(60);
/// A state change with no alert is marked at most this often.
const MARK_EVERY: Duration = Duration::from_secs(5);
/// How long after a failed start the next is tried.
const RETRY: Duration = Duration::from_secs(10);

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn parse_args() -> Result<(String, String), String> {
    let mut data = None;
    let mut token_file = "/run/secrets/markets_token".to_string();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--data" => data = it.next(),
            "--markets-token-file" => token_file = it.next().ok_or("--markets-token-file needs a path")?,
            "--help" | "-h" => return Err("usage: galata-watcher-stream --data DIR [--markets-token-file PATH]".into()),
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    Ok((data.ok_or("--data is required")?, token_file))
}

/// The live stream, followed in a task of its own so its connection is never
/// cut short by the loop's other work.
struct Following {
    accounts: Vec<AccountRef>,
    events: mpsc::Receiver<Result<LiveEvent, ClientError>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Following {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn follow(client: Client, accounts: Vec<AccountRef>, after: Option<u64>) -> Following {
    let (tx, events) = mpsc::channel(1024);
    let followed = accounts.clone();
    let task = tokio::spawn(async move {
        let mut live = client.live(&followed, &stream::KINDS, after);
        let mut backoff = Duration::from_secs(1);
        loop {
            match live.next().await {
                Ok(event) => {
                    backoff = Duration::from_secs(1);
                    if tx.send(Ok(event)).await.is_err() {
                        return;
                    }
                }
                Err(aged @ ClientError::Aged(_)) => {
                    let _ = tx.send(Err(aged)).await;
                    return;
                }
                Err(e) => {
                    if tx.send(Err(e)).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                }
            }
        }
    });
    Following { accounts, events, task }
}

struct Run {
    paths: Paths,
    config: Config,
    client: Client,
    state: StreamState,
    /// States printed as marks and not yet acknowledged, oldest first.
    marks: VecDeque<(u64, StreamState)>,
    next_mark: u64,
    /// The state changed since the last mark.
    dirty: bool,
    last_said: Option<String>,
}

impl Run {
    fn print(&self, line: &serde_json::Value) -> std::io::Result<()> {
        let mut out = std::io::stdout().lock();
        serde_json::to_writer(&mut out, line)?;
        out.write_all(b"\n")?;
        out.flush()
    }

    /// Record the alerts in `alerts.jsonl`, print them, then a mark standing
    /// for the state now. Recorded first, as the minute check does, so the
    /// alert history, `GET /alerts` and the digest's count hold every alert
    /// sent. One printed again after a crash is recorded again under the same
    /// id, which `GET /alerts` shows once.
    fn emit(&mut self, alerts: &[Alert]) -> std::io::Result<()> {
        // No algos topic, no algo message (`add-algo-trade-alerts`, design
        // D5): recorded as unrouted, never printed, so none reaches General.
        let routed = |a: &Alert| {
            a.kind.topic() != Topic::Algos || self.config.telegram_topics.contains_key(&Topic::Algos)
        };
        for a in alerts {
            if routed(a) {
                files::append_line(&self.paths.alerts(), a)?;
            } else {
                let mut line = serde_json::to_value(a).map_err(std::io::Error::other)?;
                line["unrouted"] = json!(true);
                files::append_line(&self.paths.alerts(), &line)?;
            }
        }
        for a in alerts.iter().filter(|a| routed(a)) {
            self.print(&json!({ "alert": a.line() }))?;
        }
        self.next_mark += 1;
        self.marks.push_back((self.next_mark, self.state.clone()));
        self.dirty = false;
        self.print(&json!({ "mark": self.next_mark }))
    }

    /// Alerts, marked at once; or a quieter change, marked within
    /// [`MARK_EVERY`].
    fn handled(&mut self, alerts: Vec<Alert>) -> std::io::Result<()> {
        if alerts.is_empty() {
            self.dirty = true;
            Ok(())
        } else {
            self.emit(&alerts)
        }
    }

    /// The flow has emitted everything before mark `n`: save the state it
    /// stands for.
    fn acknowledged(&mut self, n: u64) -> std::io::Result<()> {
        let mut saved = None;
        while self.marks.front().is_some_and(|(m, _)| *m <= n) {
            saved = self.marks.pop_front();
        }
        match saved {
            Some((_, state)) => state.save(&self.paths.stream()),
            None => Ok(()),
        }
    }

    /// Said on standard error once, not every retry.
    fn say(&mut self, what: String) {
        if self.last_said.as_deref() != Some(what.as_str()) {
            eprintln!("{what}");
            self.last_said = Some(what);
        }
    }

    /// The accounts to follow, what was missed, and the live stream after it.
    async fn start(&mut self) -> Result<Following, ClientError> {
        // With how each is named in an alert (`show-venue-account-labels`).
        let (mut accounts, display) = stream::watched_named(&self.config, &self.client).await?;
        self.state.display = display;
        // Each algo's paper account (`add-algo-trade-alerts`), whatever
        // `accounts` names; a registry that cannot be read adds none.
        let switches = match stream::algos(&self.client).await {
            Ok(listed) => self.state.take_algos(&listed, now_ms()),
            Err(e) => {
                self.say(format!("the algo registry did not read; following no algo account: {e}"));
                Vec::new()
            }
        };
        self.emit(&switches).map_err(|e| ClientError::Shape(format!("stdout: {e}")))?;
        accounts.extend(algo_accounts(&self.state));
        accounts.sort();
        accounts.dedup();
        let (alerts, after) = stream::catch_up(&mut self.state, &self.client, &accounts, &self.config, now_ms()).await?;
        self.emit(&alerts).map_err(|e| ClientError::Shape(format!("stdout: {e}")))?;
        let names: Vec<String> = accounts.iter().map(|a| a.path()).collect();
        self.say(format!(
            "following {} account(s) after {}: {}",
            accounts.len(),
            after.map_or("now".to_string(), |a| a.to_string()),
            names.join(", ")
        ));
        Ok(follow(self.client.clone(), accounts, after))
    }
}

/// The paper accounts the registry names as algos'.
fn algo_accounts(state: &StreamState) -> Vec<AccountRef> {
    state
        .algos
        .keys()
        .filter_map(|path| path.split_once('/').map(|(venue, alias)| AccountRef::new(venue, alias)))
        .collect()
}

fn load(paths: &Paths) -> Result<Config, ExitCode> {
    match check::load_config(paths) {
        Ok(c) => Ok(c),
        Err(e @ CheckError::Config(_)) => {
            eprintln!("{e}");
            Err(ExitCode::from(2))
        }
        Err(e) => {
            eprintln!("{e}");
            Err(ExitCode::from(1))
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let (data, token_file) = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let paths = Paths::new(&data);
    let config = match load(&paths) {
        Ok(c) => c,
        Err(code) => return code,
    };
    let Some(url) = config.markets_url.clone() else {
        eprintln!("the configuration has no `markets_url`: there is no account stream to follow");
        return ExitCode::from(3);
    };
    let client = match Client::from_token_file(&url, std::path::Path::new(&token_file)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("galata-markets token: {e}");
            return ExitCode::from(2);
        }
    };
    let mut state = match StreamState::load(&paths.stream()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("data: {e}");
            return ExitCode::from(1);
        }
    };
    // A first start begins at its own time, so a restart after it reads
    // history from here even if nothing has happened yet.
    if state.last_event_ms.is_none() {
        state.last_event_ms = Some(now_ms());
    }

    let mut run = Run {
        paths,
        config,
        client,
        state,
        marks: VecDeque::new(),
        next_mark: 0,
        dirty: false,
        last_said: None,
    };
    if let Err(e) = run.emit(&[]) {
        eprintln!("stdout: {e}");
        return ExitCode::from(1);
    }

    // Acknowledgements, a mark number a line; `None` when the flow is done.
    let (ack_tx, mut acks) = mpsc::channel::<Option<u64>>(1024);
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    if let Ok(n) = line.trim().parse()
                        && ack_tx.send(Some(n)).await.is_err()
                    {
                        return;
                    }
                }
                _ => {
                    let _ = ack_tx.send(None).await;
                    return;
                }
            }
        }
    });

    let mut following: Option<Following> = None;
    let mut retry_at = tokio::time::Instant::now();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let (mut reloaded, mut refreshed, mut marked) = (tokio::time::Instant::now(), tokio::time::Instant::now(), tokio::time::Instant::now());

    loop {
        if following.is_none() && tokio::time::Instant::now() >= retry_at {
            match run.start().await {
                Ok(f) => following = Some(f),
                Err(e) => {
                    run.say(format!("not following yet: {e}"));
                    retry_at = tokio::time::Instant::now() + RETRY;
                }
            }
            refreshed = tokio::time::Instant::now();
        }
        let next_event = async {
            match following.as_mut() {
                Some(f) => f.events.recv().await,
                None => std::future::pending().await,
            }
        };
        let step: std::io::Result<()> = tokio::select! {
            ack = acks.recv() => match ack.flatten() {
                Some(n) => run.acknowledged(n),
                None => return ExitCode::SUCCESS,
            },
            event = next_event => match event {
                Some(Ok(event)) => {
                    run.last_said = None;
                    let alerts = run.state.handle_event(&event, &run.config, now_ms());
                    run.handled(alerts)
                }
                Some(Err(ClientError::Aged(why))) => {
                    // Read from history instead; the live stream continues
                    // from where history ends.
                    run.say(format!("the account stream no longer holds the last event handled ({why}); reading history"));
                    run.state.last_id = None;
                    following = None;
                    Ok(())
                }
                Some(Err(e)) => {
                    run.say(format!("galata-markets: {e}; opening the stream again"));
                    Ok(())
                }
                None => {
                    following = None;
                    Ok(())
                }
            },
            _ = tick.tick() => {
                let now = tokio::time::Instant::now();
                let alerts = run.state.tick(&run.config, now_ms());
                let mut result = if alerts.is_empty() { Ok(()) } else { run.emit(&alerts) };
                if result.is_ok() && run.dirty && now.duration_since(marked) >= MARK_EVERY {
                    result = run.emit(&[]);
                    marked = now;
                }
                if now.duration_since(reloaded) >= RELOAD {
                    reloaded = now;
                    match check::load_config(&run.paths) {
                        Ok(c) if c != run.config => {
                            let moved = c.markets_url != run.config.markets_url || c.accounts != run.config.accounts;
                            if c.markets_url.is_none() {
                                eprintln!("the configuration no longer has `markets_url`: stopping");
                                return ExitCode::from(3);
                            }
                            if moved {
                                match Client::from_token_file(c.markets_url.as_deref().unwrap_or_default(), std::path::Path::new(&token_file)) {
                                    Ok(client) => run.client = client,
                                    Err(e) => run.say(format!("galata-markets token: {e}")),
                                }
                                following = None;
                            }
                            run.config = c;
                        }
                        Ok(_) => {}
                        // Kept as it was: a configuration that will not read
                        // does not stop alerts.
                        Err(e) => run.say(format!("the configuration did not read; keeping the last one: {e}")),
                    }
                }
                if following.is_some() && now.duration_since(refreshed) >= REFRESH {
                    refreshed = now;
                    if let Ok((mut accounts, display)) = stream::watched_named(&run.config, &run.client).await {
                        // A renamed label is used from the next alert.
                        run.state.display = display;
                        // An algo enabled, disabled, added or removed.
                        if let Ok(listed) = stream::algos(&run.client).await {
                            let switches = run.state.take_algos(&listed, now_ms());
                            if let Err(e) = run.handled(switches) {
                                eprintln!("data: {e}");
                                return ExitCode::from(1);
                            }
                        }
                        accounts.extend(algo_accounts(&run.state));
                        accounts.sort();
                        accounts.dedup();
                        if following.as_ref().is_some_and(|f| f.accounts != accounts) {
                            following = None;
                        }
                    }
                }
                result
            }
        };
        if let Err(e) = step {
            eprintln!("data: {e}");
            return ExitCode::from(1);
        }
    }
}
