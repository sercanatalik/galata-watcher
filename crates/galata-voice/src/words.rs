//! The words a script is built from, kept as data: the table of names, the
//! banks of phrases, and what the language model is asked.
//!
//! Each is a JSON file. The service carries a copy of each and reads another
//! from its words directory where one is there, on every message, so that an
//! edit is heard on the next message without a rebuild or a restart.

use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;

const NAMES: &str = include_str!("../words/names.json");
const PHRASES: &str = include_str!("../words/phrases.json");
const MODEL: &str = include_str!("../words/model.json");

/// A small seedable source of randomness: the same seed draws the same
/// phrases.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    /// SplitMix64.
    pub fn draw(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// One of `items`; `None` when there are none.
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        if items.is_empty() {
            return None;
        }
        Some(&items[(self.draw() % items.len() as u64) as usize])
    }
}

/// How markets and books are said.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Names {
    #[serde(default)]
    markets: HashMap<String, String>,
    #[serde(default)]
    books: HashMap<String, String>,
}

impl Names {
    /// A market as said: `BTC` is Bitcoin, `xyz:NVDA` Nvidia, `ETH 3400C`
    /// and `ETH-20261225-3400-C` the Ethereum 3400 call. A ticker without an
    /// entry is said as written.
    pub fn market(&self, written: &str) -> String {
        let written = written.trim();
        if let Some((underlying, strike, call)) = option(written) {
            return format!("the {} {strike} {}", self.ticker(underlying), if call { "call" } else { "put" });
        }
        self.ticker(written)
    }

    fn ticker(&self, written: &str) -> String {
        if let Some(name) = self.markets.get(written) {
            return name.clone();
        }
        let short = written.rsplit(':').next().unwrap_or(written);
        self.markets.get(short).cloned().unwrap_or_else(|| short.to_string())
    }

    /// A book as said; one without an entry is said as written.
    pub fn book(&self, written: &str) -> String {
        self.books.get(written).cloned().unwrap_or_else(|| written.to_string())
    }

    /// An account as said: its alias, without its venue.
    pub fn account(&self, path: &str) -> String {
        path.rsplit('/').next().unwrap_or(path).to_string()
    }
}

/// An option's underlying, strike and whether it is a call, from `ETH 3400C`
/// or `ETH-20261225-3400-C`.
fn option(written: &str) -> Option<(&str, &str, bool)> {
    let strike_ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let side = |s: &str| match s {
        "C" => Some(true),
        "P" => Some(false),
        _ => None,
    };
    if let Some((underlying, rest)) = written.split_once(' ') {
        let rest = rest.trim();
        if !rest.is_empty() && rest.is_ascii() {
            let (strike, letter) = rest.split_at(rest.len() - 1);
            if strike_ok(strike) && !underlying.contains(' ') {
                return side(letter).map(|call| (underlying, strike, call));
            }
        }
        return None;
    }
    let parts: Vec<&str> = written.split('-').collect();
    match parts[..] {
        [underlying, expiry, strike, letter] if strike_ok(strike) && strike_ok(expiry) => side(letter).map(|call| (underlying, strike, call)),
        _ => None,
    }
}

/// The banks of phrases: under each key, the phrasings to draw from.
///
/// A phrase holds `{slots}`. A part in `[square brackets]` is said only when
/// every slot in it has a value. A slot written `{Capitalised}` has its
/// value's first letter raised, for the start of a sentence.
#[derive(Debug, Clone, Default)]
pub struct Phrases(HashMap<String, Vec<String>>);

/// The values a phrase's slots are filled from.
pub type Slots<'a> = [(&'a str, String)];

impl Phrases {
    /// Draw one phrasing under `key` and fill it. `None` when the key has no
    /// phrasing whose slots can all be filled.
    pub fn say(&self, key: &str, slots: &Slots, rng: &mut Rng) -> Option<String> {
        let filled: Vec<String> = self.0.get(key)?.iter().filter_map(|p| fill(p, slots)).collect();
        rng.pick(&filled).cloned()
    }

    /// Every phrasing under `key`, unfilled.
    pub fn all(&self, key: &str) -> &[String] {
        self.0.get(key).map_or(&[], Vec::as_slice)
    }
}

/// Fill a phrase's slots; `None` when a slot outside any bracket has no
/// value.
fn fill(phrase: &str, slots: &Slots) -> Option<String> {
    let value = |name: &str| -> Option<String> {
        let lower = name.to_lowercase();
        let v = slots.iter().find(|(k, _)| *k == lower)?.1.clone();
        if v.is_empty() {
            return None;
        }
        Some(if name != lower { capital(&v) } else { v })
    };
    let plain = |part: &str| -> Option<String> {
        let mut out = String::new();
        let mut rest = part;
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let close = rest[open..].find('}')? + open;
            out.push_str(&value(&rest[open + 1..close])?);
            rest = &rest[close + 1..];
        }
        out.push_str(rest);
        Some(out)
    };
    let mut out = String::new();
    let mut rest = phrase;
    while let Some(open) = rest.find('[') {
        out.push_str(&plain(&rest[..open])?);
        let close = rest[open..].find(']')? + open;
        if let Some(said) = plain(&rest[open + 1..close]) {
            out.push_str(&said);
        }
        rest = &rest[close + 1..];
    }
    out.push_str(&plain(rest)?);
    Some(out)
}

/// With its first letter raised.
pub fn capital(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Everything a script is worded from.
#[derive(Debug, Clone)]
pub struct Words {
    pub names: Names,
    pub phrases: Phrases,
    /// What the language model is asked, and what its script is checked
    /// against. The deployment's `model.json`, where there is one, stands
    /// in place of the service's whole.
    pub model: crate::model::ModelWords,
}

impl Words {
    /// The service's own copy.
    pub fn built_in() -> Self {
        Self::load(None).expect("the built-in words are valid")
    }

    /// The service's own words, with those in `dir` laid over them: a name
    /// or a key of phrases given there replaces the service's, and the rest
    /// stay. A file that is there and cannot be read as what it should be is
    /// an error, named.
    pub fn load(dir: Option<&Path>) -> Result<Self, String> {
        let mut names: Names = parse("built-in names.json", NAMES)?;
        let mut phrases: HashMap<String, Vec<String>> = parse("built-in phrases.json", PHRASES)?;
        if let Some((source, text)) = own(dir, "names.json")? {
            let over: Names = parse(&source, &text)?;
            names.markets.extend(over.markets);
            names.books.extend(over.books);
        }
        if let Some((source, text)) = own(dir, "phrases.json")? {
            let over: HashMap<String, Vec<String>> = parse(&source, &text)?;
            phrases.extend(over);
        }
        let model = match own(dir, "model.json")? {
            Some((source, text)) => parse(&source, &text)?,
            None => parse("built-in model.json", MODEL)?,
        };
        Ok(Words { names, phrases: Phrases(phrases), model })
    }
}

/// A words file of the deployment's own, where it is there.
pub(crate) fn own(dir: Option<&Path>, file: &str) -> Result<Option<(String, String)>, String> {
    let Some(path) = dir.map(|d| d.join(file)) else { return Ok(None) };
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some((path.display().to_string(), text))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(source: &str, text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|e| format!("{source}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words() -> Words {
        Words::built_in()
    }

    #[test]
    fn a_market_is_said_by_its_name() {
        let n = words().names;
        assert_eq!(n.market("BTC"), "Bitcoin");
        assert_eq!(n.market("NVDA"), "Nvidia");
        assert_eq!(n.market("xyz:NVDA"), "Nvidia");
        assert_eq!(n.market("ZZZ"), "ZZZ");
        assert_eq!(n.market("xyz:ZZZ"), "ZZZ");
    }

    #[test]
    fn an_option_is_said_by_underlying_strike_and_side() {
        let n = words().names;
        assert_eq!(n.market("ETH 3400C"), "the Ethereum 3400 call");
        assert_eq!(n.market("ETH 2800P"), "the Ethereum 2800 put");
        assert_eq!(n.market("ETH-20261225-3400-C"), "the Ethereum 3400 call");
        assert_eq!(n.market("ZZZ-20261225-12.5-P"), "the ZZZ 12.5 put");
        assert_eq!(n.market("ETH-USDC"), "ETH-USDC");
    }

    #[test]
    fn books_and_accounts() {
        let n = words().names;
        assert_eq!(n.book("Options"), "the options book");
        assert_eq!(n.book("Elsewhere"), "Elsewhere");
        assert_eq!(n.account("hyperliquid/example"), "example");
        assert_eq!(n.account("example"), "example");
    }

    #[test]
    fn editing_the_names_file_changes_what_is_said_without_a_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Words::load(Some(dir.path())).unwrap().names.market("BTC"), "Bitcoin");
        std::fs::write(dir.path().join("names.json"), r#"{"markets": {"BTC": "the big coin"}}"#).unwrap();
        let edited = Words::load(Some(dir.path())).unwrap();
        assert_eq!(edited.names.market("BTC"), "the big coin");
        // The phrases, not edited, are still the service's own.
        assert!(!edited.phrases.all("markets.open").is_empty());
    }

    #[test]
    fn a_broken_words_file_is_named() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("phrases.json"), "{").unwrap();
        let e = Words::load(Some(dir.path())).unwrap_err();
        assert!(e.contains("phrases.json"), "{e}");
    }

    #[test]
    fn a_phrase_fills_its_slots_and_drops_a_bracket_it_cannot_fill() {
        let slots = [("market", "Ethereum".to_string()), ("account", "example".to_string())];
        assert_eq!(fill("Stop-loss on {market} filled[ on {account}][: {side} {size} at {price}].", &slots).unwrap(), "Stop-loss on Ethereum filled on example.");
        assert_eq!(fill("{Market} filled.", &[("market", "gold".to_string())]).unwrap(), "Gold filled.");
        assert_eq!(fill("{market} at {price}.", &slots), None);
        assert_eq!(fill("{market}[ at {price}].", &[("market", "gold".into()), ("price", String::new())]).unwrap(), "gold.");
    }

    #[test]
    fn a_fixed_seed_draws_the_same_phrase_and_seeds_differ() {
        let p = words().phrases;
        let draw = |seed| p.say("markets.open", &[], &mut Rng::new(seed)).unwrap();
        assert_eq!(draw(7), draw(7));
        let distinct: std::collections::HashSet<String> = (0..40).map(draw).collect();
        assert!(distinct.len() > 1, "forty seeds drew one phrase");
        assert_eq!(p.say("no.such.key", &[], &mut Rng::new(1)), None);
    }

    #[test]
    fn editing_the_phrases_file_changes_what_is_said() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("phrases.json"), r#"{"markets.open": ["Right then."]}"#).unwrap();
        let w = Words::load(Some(dir.path())).unwrap();
        assert_eq!(w.phrases.say("markets.open", &[], &mut Rng::new(3)).unwrap(), "Right then.");
        // A key the file does not give is still the service's own.
        assert!(!w.phrases.all("pnl.open").is_empty());
    }
}
