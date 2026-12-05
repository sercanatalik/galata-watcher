//! galata-voice: turn the watcher's messages into clips to be heard.
//!
//! ```text
//! galata-voice --data DIR [--bind ADDR:PORT] [--token-file PATH] [--words DIR]
//!     [--voice-url URL] [--voice-model DIR] [--voice NAME] [--voice-timeout-s N] [--converter PROGRAM]
//!     [--model-url URL] [--model-name NAME] [--model-timeout-s N] [--model-kinds LIST|none]
//!     [--public-url URL --public-channel NAME --public-key-file PATH] [--public-kinds LIST] [--public-dry-run on|off]
//! ```
//!
//! It runs on the host, beside the voice server it renders with, and listens
//! on the host's tailnet address. It is never published to the internet.
//! Given a public host, it sends the spoken market clips out to it, and
//! nothing else: see `publish`.
//!
//! `galata-voice check FILE-OR-DIRECTORY...` runs the rules over stored
//! messages instead, and fails where one cannot be read.
//!
//! `galata-voice public-preview ENTRIES-FILE [KINDS]` prints what would be
//! published of a store's `entries.jsonl`, and sends nothing.
//!
//! It stops on SIGTERM or SIGINT, after finishing the requests in flight.

use std::process::ExitCode;

use galata_voice::store::Store;
use galata_voice::{App, Config, router};

/// Resolves on the first SIGTERM (launchd) or SIGINT (Ctrl-C).
async fn stop_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("install the SIGTERM handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "check") {
        // Run the rules over stored messages, and serve nothing.
        return match galata_voice::check::main(&args[1..]) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::from(1),
            Err(e) => {
                eprintln!("{e}");
                ExitCode::from(2)
            }
        };
    }
    if args.first().is_some_and(|a| a == "public-preview") {
        // Print what would be published of a store's entries, and serve
        // and send nothing.
        let Some(file) = args.get(1) else {
            eprintln!("usage: galata-voice public-preview ENTRIES-FILE [KINDS]");
            return ExitCode::from(2);
        };
        let list = args.get(2).cloned();
        let named = |name: &str| if name == "--public-url" { Some("http://preview".to_string()) } else if name == "--public-channel" { Some("preview".into()) } else if name == "--public-key-file" { Some("-".into()) } else if name == "--public-kinds" { list.clone() } else { None };
        let kinds = match galata_voice::publish::Public::from_given(named) {
            galata_voice::publish::Public::On(p) => p.kinds,
            galata_voice::publish::Public::Refused(why) => {
                eprintln!("{why}");
                return ExitCode::from(2);
            }
            galata_voice::publish::Public::Off => unreachable!("a public address is given"),
        };
        return match galata_voice::publish::preview(std::path::Path::new(file), &kinds) {
            Ok(entries) => {
                for entry in &entries {
                    println!("{}", serde_json::to_string(entry).expect("a public entry serialises"));
                }
                eprintln!("{} of the stored entries would be published", entries.len());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{file}: {e}");
                ExitCode::from(1)
            }
        };
    }
    let config = match Config::from_args(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let token = match std::fs::read_to_string(&config.token_file) {
        Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
        Ok(_) => {
            eprintln!("token file {} is empty", config.token_file);
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("token file {}: {}", config.token_file, e.kind());
            return ExitCode::from(2);
        }
    };
    let store = match Store::open(&config.data) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("data directory {}: {e}", config.data);
            return ExitCode::from(1);
        }
    };
    let listener = match tokio::net::TcpListener::bind(&config.bind).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot listen on {}: {e}", config.bind);
            return ExitCode::from(1);
        }
    };
    let at = listener.local_addr().map_or(config.bind.clone(), |a| a.to_string());
    eprintln!("galata-voice listening on {at}");
    eprintln!("voice {} at {}, from {}", config.voice.voice, config.voice.url, config.voice.model);
    match &config.model {
        Some(m) if !m.kinds.is_empty() => eprintln!("language model {} at {}, given {} seconds", m.name, m.url, m.timeout.as_secs()),
        _ => eprintln!("no language model: summaries are worded from the phrase banks"),
    }
    match &config.public {
        galata_voice::publish::Public::Off => eprintln!("publishing is off"),
        galata_voice::publish::Public::Refused(why) => eprintln!("publishing is refused and nothing is published: {why}"),
        galata_voice::publish::Public::On(p) => {
            let kinds: Vec<String> = p.kinds.iter().map(|k| serde_json::json!(k).as_str().unwrap_or_default().to_string()).collect();
            eprintln!("publishing {} to {} as channel {}{}", kinds.join(", "), p.url, p.channel, if p.dry_run { " (dry run: nothing is sent)" } else { "" });
        }
    }
    let app = App::new(store, token, &config);
    app.tidy();
    app.warm();
    app.publish();
    let serve = axum::serve(listener, router(app)).with_graceful_shutdown(stop_signal());
    match serve.await {
        Ok(()) => {
            eprintln!("galata-voice stopped");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}
