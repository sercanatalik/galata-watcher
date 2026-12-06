//! From a message to its script.
//!
//! An alert is said from its fields and a health message as worded, both
//! from the phrase banks, at once. A summary's facts are chosen by rule;
//! its sentences are the language model's where one is configured for its
//! kind and what it writes passes the checks, and the phrase banks'
//! otherwise. A market update or PnL summary that says nothing new since
//! the last one spoken is scripted and marked unspoken.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;

use galata_watcher::alert::{Alert, Kind};
use galata_watcher::files;
use serde::{Deserialize, Serialize};

use crate::alerts::{self, Unrecognised};
use crate::model::{self, ModelConfig};
use crate::summary::{Plan, Said};
use crate::words::{Rng, Words};
use crate::{digest, markets, pnl};

/// How a script came by its words.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Wording {
    /// Drawn from the phrase banks.
    Phrases,
    /// Written by the language model around the rules' figures.
    Model,
    /// Drawn from the phrase banks because the model's wording was not to
    /// be had: refused, late, or the model not running.
    Fallback { reason: String },
    /// A health message, said as it was worded.
    AsWorded,
    /// The fixed line for a message the rules could not read.
    Unreadable { reason: String },
}

/// A message's script.
#[derive(Debug, Clone, PartialEq)]
pub struct Scripted {
    pub text: String,
    pub wording: Wording,
    /// Whether it is to be spoken. A routine summary that says nothing new
    /// is not.
    pub speak: bool,
}

/// What the last spoken summary of each kind said.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Spoken {
    #[serde(default)]
    last: HashMap<String, Said>,
}

pub struct Scripter {
    /// The deployment's own names and phrases, where it has any.
    words: Option<PathBuf>,
    model: Option<ModelConfig>,
    http: reqwest::Client,
    /// Where the last spoken summaries are kept across a restart.
    state: PathBuf,
    spoken: Mutex<Spoken>,
    /// The kinds spoken since this start: the first of each is spoken.
    since_start: Mutex<HashSet<String>>,
    /// The model words one summary at a time: two that arrive together
    /// (the market update and the PnL summary share every half hour) would
    /// otherwise each slow the other past its limit. The limit counts from
    /// when a summary's own turn begins.
    turn: tokio::sync::Mutex<()>,
}

impl Scripter {
    pub fn new(data: impl Into<PathBuf>, words: Option<PathBuf>, model: Option<ModelConfig>) -> Self {
        let state = data.into().join("spoken.json");
        let spoken = files::read_json(&state).ok().flatten().unwrap_or_default();
        Self { words, model, http: reqwest::Client::new(), state, spoken: Mutex::new(spoken), since_start: Mutex::new(HashSet::new()), turn: tokio::sync::Mutex::new(()) }
    }

    pub fn model(&self) -> Option<&ModelConfig> {
        self.model.as_ref()
    }

    /// The words as they stand now: read on every message, so an edit to the
    /// deployment's files is heard on the next one. A file that cannot be
    /// read leaves the service's own words in use, and says so.
    pub fn words(&self) -> Words {
        Words::load(self.words.as_deref()).unwrap_or_else(|e| {
            eprintln!("words not read, the built-in ones are used: {e}");
            Words::built_in()
        })
    }

    /// Whether what a summary says is new since the last one spoken, and if
    /// so remember it as the last spoken.
    fn is_news(&self, kind: Kind, said: &Said) -> bool {
        let key = alerts::key(kind);
        let first = self.since_start.lock().expect("lock").insert(key.clone());
        let mut spoken = self.spoken.lock().expect("lock");
        let news = first || spoken.last.get(&key).is_none_or(|last| said.differs_from(last));
        if news {
            spoken.last.insert(key, said.clone());
            if let Err(e) = files::write_json(&self.state, &*spoken) {
                eprintln!("could not keep what was last spoken: {e}");
            }
        }
        news
    }

    /// The script of a message. `movers` is how many a market update names;
    /// `seed` decides every random draw.
    pub async fn script(&self, kind: Kind, text: &str, alert: Option<&Alert>, movers: usize, seed: u64) -> Scripted {
        let words = self.words();
        let mut rng = Rng::new(seed);
        let unreadable = |why: Unrecognised, rng: &mut Rng| Scripted {
            text: alerts::unreadable(kind, &words, rng),
            wording: Wording::Unreadable { reason: why.0 },
            speak: true,
        };
        if alerts::is_alert(kind) {
            return match alert {
                Some(a) if a.kind == kind => match alerts::alert(a, &words, &mut rng) {
                    Ok(text) => Scripted { text, wording: Wording::Phrases, speak: true },
                    Err(why) => unreadable(why, &mut rng),
                },
                _ => unreadable(Unrecognised("an alert without its fields".into()), &mut rng),
            };
        }
        if alerts::is_health(kind) {
            return match alerts::health(kind, text, &words, &mut rng) {
                Ok(text) => Scripted { text, wording: if kind == Kind::HostStatus { Wording::Phrases } else { Wording::AsWorded }, speak: true },
                Err(why) => unreadable(why, &mut rng),
            };
        }
        // The algo book update is read, never heard (`add-algo-book-update`):
        // kept with no script, and not a message the rules failed to read.
        if kind == Kind::AlgoBook {
            return Scripted { text: String::new(), wording: Wording::Phrases, speak: false };
        }
        let plan: Result<Plan, Unrecognised> = match kind {
            Kind::MarketUpdate => markets::plan(text, movers, &words, &mut rng),
            Kind::PnlSummary => pnl::plan(text, &words, &mut rng),
            Kind::Digest => digest::plan(text, &words, &mut rng),
            other => Err(Unrecognised(format!("no rules for a {}", alerts::key(other)))),
        };
        let plan = match plan {
            Ok(plan) => plan,
            Err(why) => {
                // The fixed line once, not for every unreadable one after.
                let mut scripted = unreadable(why, &mut rng);
                scripted.speak = self.is_news(kind, &Said::Unreadable);
                return scripted;
            }
        };
        if !self.is_news(kind, &plan.said) {
            return Scripted { text: plan.by_phrases(), wording: Wording::Phrases, speak: false };
        }
        // The model's wording, where it is configured for this kind and
        // there is something for it to word.
        let asked = self.model.as_ref().filter(|m| m.kinds.contains(&kind)).and_then(|m| Some((m, model::request(kind, &plan, &words.model, &mut rng)?)));
        let Some((config, request)) = asked else {
            return Scripted { text: plan.by_phrases(), wording: Wording::Phrases, speak: true };
        };
        let worded = {
            let _turn = self.turn.lock().await;
            model::word(&self.http, config, &request, &words.model).await
        };
        match worded {
            Ok(body) => Scripted { text: plan.with_body(&body), wording: Wording::Model, speak: true },
            Err(failure) => Scripted { text: plan.by_phrases(), wording: Wording::Fallback { reason: failure.reason() }, speak: true },
        }
    }
}
