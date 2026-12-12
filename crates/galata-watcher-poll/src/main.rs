//! galata-watcher-poll: one scheduled check, from galata-markets, printing
//! what is new.
//!
//! ```text
//! galata-watcher-poll --data /data [--digest | --pnl | --algos | --options | --markets | --moves | --services | --host | --limits] [--markets-token-file /run/secrets/markets_token]
//! ```
//!
//! Without a mode it judges the call levels. Take-profits, stop-losses and
//! liquidations are `galata-watcher-stream`'s. Every mode reads galata-markets
//! at the configuration's `markets_url`, with the token file's token, and only
//! when it has something to ask; nothing asks a venue.
//!
//! Prints one JSON alert per line, then saves its state. Exit codes, read by
//! the lane's runner:
//!
//! | code | meaning |
//! |---|---|
//! | 0 | alerts printed |
//! | 3 | nothing new (for `--digest`: no digest due; for `--pnl` and `--markets`: no slot due; for `--algos`: no hour due, the update switched off, no algos topic configured, or nothing to state; for `--moves`: no market moved; for `--services`: nothing new or recovered, health unanswered short of three asks, or no `markets_url`; for `--host`: nothing new or recovered and no status slot due, or the host never measured; for `--options`: no slot due, the digest switched off, or no measurement yet; for `--limits`: no limit changed state, or `/v1/risk` gave no answer stating limits) |
//! | 1 | broken: galata-markets or the data volume failed; nothing saved but health |
//! | 2 | bad argument, invalid configuration, or no `markets_url` or token when one is needed |

use std::io::Write;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use galata_watcher::alert::Alert;
use galata_watcher::algoupdate;
use galata_watcher::check::{self, CheckError};
use galata_watcher::digest;
use galata_watcher::host;
use galata_watcher::limits;
use galata_watcher::markets;
use galata_watcher::moves;
use galata_watcher::options;
use galata_watcher::pnl;
use galata_watcher::services;
use galata_watcher::files::Paths;

struct Args {
    data: String,
    digest: bool,
    pnl: bool,
    algos: bool,
    options: bool,
    markets: bool,
    moves: bool,
    services: bool,
    host: bool,
    limits: bool,
    markets_token_file: String,
}

fn parse_args() -> Result<Args, String> {
    let mut data = None;
    let mut digest = false;
    let mut pnl = false;
    let mut algos = false;
    let mut options = false;
    let mut markets = false;
    let mut moves = false;
    let mut services = false;
    let mut host = false;
    let mut limits = false;
    let mut markets_token_file = "/run/secrets/markets_token".to_string();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--data" => data = it.next(),
            "--digest" => digest = true,
            "--pnl" => pnl = true,
            "--algos" => algos = true,
            "--options" => options = true,
            "--markets" => markets = true,
            "--moves" => moves = true,
            "--services" => services = true,
            "--host" => host = true,
            "--limits" => limits = true,
            "--markets-token-file" => markets_token_file = it.next().ok_or("--markets-token-file needs a path")?,
            "--help" | "-h" => {
                return Err("usage: galata-watcher-poll --data DIR [--digest | --pnl | --algos | --options | --markets | --moves | --services | --host | --limits] [--markets-token-file PATH]".into());
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    if [digest, pnl, algos, options, markets, moves, services, host, limits].iter().filter(|on| **on).count() > 1 {
        return Err("--digest, --pnl, --algos, --options, --markets, --moves, --services, --host and --limits are separate runs".into());
    }
    Ok(Args {
        data: data.ok_or("--data is required")?,
        digest,
        pnl,
        algos,
        options,
        markets,
        moves,
        services,
        host,
        limits,
        markets_token_file,
    })
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn print(alerts: &[Alert]) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    for a in alerts {
        serde_json::to_writer(&mut out, &a.line())?;
        out.write_all(b"\n")?;
    }
    out.flush()
}

fn code(e: &CheckError) -> ExitCode {
    match e {
        CheckError::Config(_) => ExitCode::from(2),
        _ => ExitCode::from(1),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let paths = Paths::new(&args.data);
    let now = now_ms();

    // The deployment's health, from galata-markets: no venue asked. An
    // unanswered ask is not a broken watcher: it is counted, and said after
    // three (`add-service-health-monitoring`, design D8).
    if args.services {
        return match services::run(&paths, now).await {
            Ok(None) => ExitCode::from(3),
            Ok(Some(outcome)) => {
                if let Err(e) = print(&outcome.alerts).and_then(|_| services::commit(&paths, &outcome)) {
                    eprintln!("data: {e}");
                    return ExitCode::from(1);
                }
                if outcome.alerts.is_empty() { ExitCode::from(3) } else { ExitCode::SUCCESS }
            }
            Err(e) => {
                eprintln!("{e}");
                code(&e)
            }
        };
    }

    // The Mac the deployment runs on, from the collector's snapshot on the
    // data volume: nothing is asked of galata-markets or a venue, and a host
    // check is not the watcher's own health (`add-host-status-report`).
    if args.host {
        return match host::run(&paths, now) {
            Ok(None) => ExitCode::from(3),
            Ok(Some(outcome)) => {
                if let Err(e) = print(&outcome.alerts).and_then(|_| host::commit(&paths, &outcome)) {
                    eprintln!("data: {e}");
                    return ExitCode::from(1);
                }
                if outcome.alerts.is_empty() { ExitCode::from(3) } else { ExitCode::SUCCESS }
            }
            Err(e) => {
                eprintln!("{e}");
                code(&e)
            }
        };
    }

    let galata = check::Markets::new(&paths, &args.markets_token_file);

    if args.digest {
        return match digest::run(&galata, &paths, now).await {
            Ok(None) => ExitCode::from(3),
            Ok(Some(outcome)) => {
                if let Err(e) = print(std::slice::from_ref(&outcome.alert)).and_then(|_| digest::commit(&paths, &outcome)) {
                    eprintln!("data: {e}");
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                code(&e)
            }
        };
    }

    // The book's risk limits, every quarter hour, day and night
    // (`alert-risk-limit-changes`). No answer from `/v1/risk` says nothing
    // and keeps the saved states.
    if args.limits {
        return match limits::run(&galata, &paths, now).await {
            Ok(None) => ExitCode::from(3),
            Ok(Some(outcome)) => {
                if let Err(e) = print(&outcome.alerts).and_then(|_| limits::commit(&paths, &outcome)) {
                    eprintln!("data: {e}");
                    return ExitCode::from(1);
                }
                if outcome.alerts.is_empty() { ExitCode::from(3) } else { ExitCode::SUCCESS }
            }
            Err(e) => {
                eprintln!("{e}");
                code(&e)
            }
        };
    }

    if args.pnl {
        return match pnl::run(&galata, &paths, now).await {
            Ok(None) => ExitCode::from(3),
            Ok(Some(outcome)) => {
                if let Err(e) = print(std::slice::from_ref(&outcome.alert)).and_then(|_| pnl::commit(&paths, &outcome)) {
                    eprintln!("data: {e}");
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                code(&e)
            }
        };
    }

    // The algo book update, every hour (`add-algo-book-update`). An hour with
    // nothing to state is recorded and prints nothing.
    if args.algos {
        return match algoupdate::run(&galata, &paths, now).await {
            Ok(None) => ExitCode::from(3),
            Ok(Some(outcome)) => {
                if let Err(e) = print(outcome.alert.as_slice()).and_then(|_| algoupdate::commit(&paths, &outcome)) {
                    eprintln!("data: {e}");
                    return ExitCode::from(1);
                }
                if outcome.alert.is_some() { ExitCode::SUCCESS } else { ExitCode::from(3) }
            }
            Err(e) => {
                eprintln!("{e}");
                code(&e)
            }
        };
    }

    // The options risk digest, every eight hours UTC
    // (`add-options-risk-digest`). Its state is kept only once its alerts are
    // printed; galata-markets failing is exit 1, and the slot is asked again.
    if args.options {
        return match options::run(&galata, &paths, now).await {
            Ok(None) => ExitCode::from(3),
            Ok(Some(outcome)) => {
                if let Err(e) = print(&outcome.alerts).and_then(|_| options::commit(&paths, &outcome)) {
                    eprintln!("data: {e}");
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                code(&e)
            }
        };
    }

    if args.markets {
        return match markets::run(&galata, &paths, now).await {
            Ok(None) => ExitCode::from(3),
            Ok(Some(outcome)) => {
                if let Err(e) = print(std::slice::from_ref(&outcome.alert)).and_then(|_| markets::commit(&paths, &outcome)) {
                    eprintln!("data: {e}");
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                code(&e)
            }
        };
    }

    if args.moves {
        return match moves::run(&galata, &paths, now).await {
            Ok(outcome) => {
                let printed = outcome.alert.as_slice();
                if let Err(e) = print(printed).and_then(|_| moves::commit(&paths, &outcome)) {
                    eprintln!("data: {e}");
                    return ExitCode::from(1);
                }
                if printed.is_empty() { ExitCode::from(3) } else { ExitCode::SUCCESS }
            }
            Err(e) => {
                eprintln!("{e}");
                code(&e)
            }
        };
    }

    match check::run(&galata, &paths, now).await {
        Ok(outcome) => {
            if let Err(e) = print(&outcome.alerts).and_then(|_| check::commit(&paths, &outcome)) {
                eprintln!("data: {e}");
                return ExitCode::from(1);
            }
            if outcome.alerts.is_empty() { ExitCode::from(3) } else { ExitCode::SUCCESS }
        }
        Err(e) => {
            eprintln!("{e}");
            let _ = check::record_failure(&paths, &e, now);
            code(&e)
        }
    }
}
