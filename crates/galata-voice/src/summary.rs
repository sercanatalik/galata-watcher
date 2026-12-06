//! What a summary's script is made of, whichever way it is worded.
//!
//! The rules read a market update, a PnL summary or a digest and choose what
//! is said: the facts, and every figure. A [`Plan`] holds that choice twice
//! over: as sentences worded from the phrase banks, and as the bare facts a
//! language model may word instead. Either way the figures are the rules'.

use serde::{Deserialize, Serialize};

use crate::say::Dir;

/// What kind of figure a fact holds, which decides how the language model
/// is told of it and how its script is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Figure {
    /// A rise or a fall of this size: the script needs a word of direction.
    Move,
    /// A price, said as written.
    Price,
    /// A distance from liquidation, in percent.
    Distance,
}

/// One thing the rules chose to say: a figure, and what it is a figure of.
#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    /// The market, book or position, as said. The figure belongs beside it.
    pub subject: String,
    pub figure: Figure,
    /// The figure as said, without its direction: `9.2 percent`, `3k`.
    /// `None` for an amount too small to give a number.
    pub said: Option<String>,
    /// Which way it points; `None` for a price or a distance.
    pub dir: Option<Dir>,
    /// What the fact is, told to the model: `the biggest mover`.
    pub note: &'static str,
}

/// What a summary would say, for telling whether the next one says anything
/// new. Only what is compared is kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Said {
    /// The movers named, biggest first, each with its change in percent.
    Movers { movers: Vec<(String, f64)> },
    /// No market moved one percent.
    Still,
    /// The update gave no change for any market.
    Unavailable,
    /// A PnL summary: its total, leading book and biggest position as said,
    /// the state of its risk, and what its warnings concern.
    Pnl { total: Option<String>, lead: Option<String>, position: Option<String>, risk: String, warnings: Vec<String> },
    /// An algo book update: each algo's figures as said, what it holds and
    /// the newest trade.
    Algos { said: Vec<String> },
    /// A summary the rules could not read: its fixed line is said once,
    /// not again for each one after it.
    Unreadable,
    /// A summary that is said every time.
    Always,
}

impl Said {
    /// Whether this says something the last spoken one of its kind did not.
    pub fn differs_from(&self, last: &Said) -> bool {
        match (self, last) {
            // The same markets in the same order, none a further 1% on.
            (Said::Movers { movers: now }, Said::Movers { movers: then }) => {
                now.len() != then.len() || now.iter().zip(then).any(|(n, t)| n.0 != t.0 || (n.1 - t.1).abs() >= 1.0)
            }
            (Said::Always, _) => true,
            (now, then) => now != then,
        }
    }
}

/// What the rules chose from one summary.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Sentences said before the body however it is worded: the rules' own.
    pub before: Vec<String>,
    /// The facts worded from the phrase banks.
    pub body: Vec<String>,
    /// Sentences said after the body however it is worded: the rules' own,
    /// never the model's.
    pub after: Vec<String>,
    /// The facts a language model may word in the body's place. Empty where
    /// there is nothing for it to word, and it is not asked.
    pub facts: Vec<Fact>,
    /// The picture as a whole, told to the model: `all falling`.
    pub mood: Option<&'static str>,
    pub said: Said,
}

impl Plan {
    /// The script worded from the phrase banks.
    pub fn by_phrases(&self) -> String {
        join(self.before.iter().chain(&self.body).chain(&self.after))
    }

    /// The script with the body worded by a model.
    pub fn with_body(&self, body: &str) -> String {
        join(self.before.iter().chain(std::iter::once(&crate::words::capital(body.trim()))).chain(&self.after))
    }
}

fn join<'a>(sentences: impl Iterator<Item = &'a String>) -> String {
    sentences.map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The picture as a whole: all down, all up, or mixed.
pub fn mood(dirs: &[Dir]) -> &'static str {
    if dirs.iter().all(|d| *d == Dir::Down) {
        "down"
    } else if dirs.iter().all(|d| *d == Dir::Up) {
        "up"
    } else {
        "mixed"
    }
}

/// A list as spoken: `a`, `a and b`, `a, b and c`.
pub fn list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}
