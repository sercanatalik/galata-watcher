//! A summary's sentences written by a language model on this machine.
//!
//! The model is given only the facts the rules chose, each figure standing
//! as a tag, with a speaking style and a sentence shape drawn at random. It
//! chooses words and nothing else. What it writes is checked before it is
//! used, and its tags are then replaced by the rules' figures:
//!
//! - every tag the rules issued appears exactly once, and no other;
//! - no digit and no number word appears outside a tag;
//! - each figure is in the sentence with its market, book or position, and
//!   nearer to it than to another;
//! - a word of direction that agrees with the figure's sign accompanies it,
//!   and none of the opposite sense;
//! - nothing is said of the time of day, a cause or an outlook.
//!
//! The lists of words these checks use are data, in `model.json`. They are
//! strict on purpose and refuse some sound scripts: "faded", say, is a fall
//! the list of falling words does not hold, so a script that says only
//! "faded" of a falling market is refused. A refusal costs nothing but the
//! model's wording: the summary is then worded from the phrase banks.

use std::collections::HashMap;
use std::time::Duration;

use galata_watcher::alert::Kind;
use serde::Deserialize;
use serde_json::json;

use crate::alerts::key;
use crate::say::Dir;
use crate::summary::{Figure, Plan};
use crate::words::Rng;

/// What the model is asked for one kind of summary.
#[derive(Debug, Clone, Deserialize)]
pub struct KindWords {
    pub what: String,
    pub brief: String,
    pub extra: String,
    pub shapes: Vec<String>,
    /// The verbs suggested for a move; the common ones where the kind names
    /// none.
    #[serde(default)]
    pub verbs: Option<String>,
    /// How a fall and a rise are marked in the facts: `["DOWN", "UP"]`.
    #[serde(default)]
    pub marks: Option<[String; 2]>,
    /// Words this kind's script may not hold, beyond the common ones.
    #[serde(default)]
    pub banned: Vec<String>,
    /// Whether the first fact's figure must be the first figure said.
    #[serde(default)]
    pub lead_first: bool,
}

/// The verbs suggested where a kind names none.
const VERBS: &str = "a fall might be off, lower, sliding, shedding, dropping; a rise up, higher, climbing, adding, ahead";

/// What the model is asked, and the words its script is checked against.
#[derive(Debug, Clone, Deserialize)]
pub struct ModelWords {
    pub system: Vec<String>,
    pub max_words: usize,
    pub temperature: f64,
    pub max_tokens: u64,
    pub styles: Vec<String>,
    pub kinds: HashMap<String, KindWords>,
    pub down: Vec<String>,
    pub up: Vec<String>,
    pub banned: Vec<String>,
    pub numbers: Vec<String>,
}

/// One figure as the model is given it.
#[derive(Debug, Clone, PartialEq)]
pub struct Tag {
    /// `[f1]`
    pub tag: String,
    /// The figure it stands for, as said.
    pub said: String,
    pub subject: String,
    pub dir: Option<Dir>,
}

/// One request to the model.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub system: String,
    pub user: String,
    pub tags: Vec<Tag>,
    /// Every name the script may give a figure to, or must say is flat.
    pub subjects: Vec<String>,
    /// The names said to be flat, which the script must mention.
    pub flat: Vec<String>,
    /// Words this kind's script may not hold, beyond the common ones.
    pub banned: Vec<String>,
    /// The tag that must be said before every other, where the kind asks
    /// for its first fact first and that fact has a figure.
    pub first: Option<String>,
    pub seed: u64,
}

/// Build the request for a summary: the facts the rules chose and nothing
/// else of the message, in a style and a shape drawn with `rng`. `None`
/// where there is nothing for the model to word, or the kind has no brief.
pub fn request(kind: Kind, plan: &Plan, words: &ModelWords, rng: &mut Rng) -> Option<Request> {
    if plan.facts.is_empty() {
        return None;
    }
    let kind_words = words.kinds.get(&key(kind))?;
    let style = rng.pick(&words.styles)?.clone();
    let shape = rng.pick(&kind_words.shapes)?.clone();
    let seed = rng.draw() >> 34;

    let marks = kind_words.marks.clone().unwrap_or(["FALLING".into(), "RISING".into()]);
    let mut tags: Vec<Tag> = Vec::new();
    let mut subjects: Vec<String> = Vec::new();
    let mut flat = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut last_subject: Option<&str> = None;
    for fact in &plan.facts {
        if !subjects.contains(&fact.subject) {
            subjects.push(fact.subject.clone());
        }
        let part = match (&fact.said, fact.figure) {
            (None, _) => {
                flat.push(fact.subject.clone());
                "about FLAT, give no figure".to_string()
            }
            (Some(said), figure) => {
                let tag = format!("[f{}]", tags.len() + 1);
                tags.push(Tag { tag: tag.clone(), said: said.clone(), subject: fact.subject.clone(), dir: fact.dir });
                match (figure, fact.dir) {
                    (Figure::Move, Some(Dir::Down)) => format!("{} by {tag}", marks[0]),
                    (Figure::Move, _) => format!("{} by {tag}", marks[1]),
                    (Figure::Price, _) => format!("now priced at {tag}"),
                    (Figure::Distance, _) => format!("{tag} percent away from liquidation"),
                }
            }
        };
        let note = if fact.note.is_empty() { String::new() } else { format!("  ({})", fact.note) };
        if last_subject == Some(fact.subject.as_str()) {
            if let Some(line) = lines.last_mut() {
                line.push_str(&format!(", {part}{note}"));
            }
        } else {
            lines.push(format!("- {}: {part}{note}", fact.subject));
        }
        last_subject = Some(&fact.subject);
    }
    let fill = |s: &str| {
        s.replace("{what}", &kind_words.what)
            .replace("{style}", &style)
            .replace("{shape}", &shape)
            .replace("{max_words}", &words.max_words.to_string())
            .replace("{extra}", &kind_words.extra)
            .replace("{verbs}", kind_words.verbs.as_deref().unwrap_or(VERBS))
            .replace("{falling}", &marks[0])
            .replace("{rising}", &marks[1])
            .replace("{mood}", plan.mood.unwrap_or("mixed"))
    };
    let system = words.system.iter().map(|l| fill(l)).collect::<Vec<_>>().join("\n");
    let user = format!("{}\n{}", fill(&kind_words.brief), lines.join("\n"));
    // The first fact's own tag, where it has one.
    let first = (kind_words.lead_first && plan.facts.first().is_some_and(|f| f.said.is_some())).then(|| tags.first().map(|t| t.tag.clone())).flatten();
    Some(Request { system, user, tags, subjects, flat, banned: kind_words.banned.clone(), first, seed })
}

/// Lower-case, with every character that is not a letter, a digit or a
/// square bracket made a space, and one space at each end: a word or a
/// phrase is then found as ` word `.
fn flatten(text: &str) -> String {
    let mut out = String::from(" ");
    for c in text.chars() {
        if c.is_alphanumeric() || c == '[' || c == ']' {
            out.extend(c.to_lowercase());
        } else if c == '\'' || c == '’' {
            // "it's" stays one word.
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

fn has(list: &[String], flat: &str) -> Option<String> {
    list.iter().find(|w| flat.contains(&format!(" {} ", w.to_lowercase()))).cloned()
}

/// Where each name is mentioned in `text` (lower-cased): `(start, end,
/// index of the name)`. A name inside a longer name's mention is not a
/// mention of its own: "Ethereum" within "the Ethereum 3400 call".
fn mentions(text: &str, subjects: &[String]) -> Vec<(usize, usize, usize)> {
    let mut order: Vec<usize> = (0..subjects.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse(subjects[*i].len()));
    let mut found: Vec<(usize, usize, usize)> = Vec::new();
    for i in order {
        let name = subjects[i].to_lowercase();
        if name.is_empty() {
            continue;
        }
        let mut from = 0;
        while let Some(at) = text[from..].find(&name) {
            let (start, end) = (from + at, from + at + name.len());
            if !found.iter().any(|(s, e, _)| start < *e && *s < end) {
                found.push((start, end, i));
            }
            from = end;
        }
    }
    found
}

/// Check a script the model wrote. `Ok` with its tags replaced by their
/// figures, or the reason it is refused.
pub fn check(script: &str, request: &Request, words: &ModelWords) -> Result<String, String> {
    let script = script.trim().replace('’', "'");
    if script.is_empty() {
        return Err("empty".into());
    }
    // Every tag the rules issued exactly once, and no other.
    for t in &request.tags {
        let n = script.matches(&t.tag).count();
        if n != 1 {
            return Err(format!("{} used {n} times", t.tag));
        }
    }
    let mut bare = script.clone();
    for t in &request.tags {
        bare = bare.replace(&t.tag, " ");
    }
    if bare.contains('[') || bare.contains(']') {
        return Err("a tag the rules did not issue".into());
    }
    if script.split_whitespace().count() > words.max_words + 20 {
        return Err("too long".into());
    }
    // No digit or number word outside a tag. A name the rules gave may
    // hold one: "the Ethereum 3400 call".
    let lower = bare.to_lowercase();
    let mut unnamed = lower.clone();
    for (start, end, _) in mentions(&lower, &request.subjects) {
        unnamed.replace_range(start..end, &" ".repeat(end - start));
    }
    if unnamed.chars().any(|c| c.is_ascii_digit()) {
        return Err("a digit outside a tag".into());
    }
    let flat_unnamed = flatten(&unnamed);
    if let Some(word) = has(&words.numbers, &flat_unnamed) {
        return Err(format!("a number word outside a tag: `{word}`"));
    }
    // Nothing of the time of day, a cause or an outlook.
    if let Some(word) = has(&words.banned, &flat_unnamed) {
        return Err(format!("an added claim: `{word}`"));
    }
    // Nor a word this kind refuses: a continuing tense for a day's total.
    if let Some(word) = has(&request.banned, &flat_unnamed) {
        return Err(format!("a word this kind refuses: `{word}`"));
    }
    // The first fact's figure before any other.
    if let Some(first) = &request.first {
        let at = script.find(first.as_str());
        if request.tags.iter().any(|t| t.tag != *first && script.find(&t.tag) < at) {
            return Err(format!("{first} is not said first"));
        }
    }
    // A name said to be flat is mentioned.
    let said_names = mentions(&lower, &request.subjects);
    for name in &request.flat {
        let index = request.subjects.iter().position(|s| s == name);
        if !said_names.iter().any(|m| Some(m.2) == index) {
            return Err(format!("{name} is not mentioned"));
        }
    }

    for sentence in sentences(&script) {
        let lower = sentence.to_lowercase();
        let named = mentions(&lower, &request.subjects);
        let clauses = clauses(&lower, &named);
        let tags_at: Vec<(usize, &Tag)> = request.tags.iter().filter_map(|t| lower.find(&t.tag).map(|at| (at, t))).collect();
        let within = |range: &(usize, usize), at: usize| range.0 <= at && at < range.1;
        for (at, t) in &tags_at {
            let own = request.subjects.iter().position(|s| *s == t.subject);
            let clause = clauses.iter().find(|c| within(c, *at)).copied().unwrap_or((0, lower.len()));
            // The figure is beside its name: the name in its clause; or,
            // where its clause names nothing, the name last said before it;
            // or, where nothing was, the next one said.
            let distance = |m: &(usize, usize, usize)| if m.1 <= *at { at - m.1 } else { m.0.saturating_sub(*at) };
            let beside = named
                .iter()
                .filter(|m| within(&clause, m.0))
                .min_by_key(|m| distance(m))
                .or_else(|| named.iter().filter(|m| m.1 <= clause.0).max_by_key(|m| m.1))
                .or_else(|| named.iter().filter(|m| m.0 >= clause.1).min_by_key(|m| m.0));
            match beside {
                Some((_, _, i)) if Some(*i) == own => {}
                Some((_, _, i)) => return Err(format!("{} is beside {}, not {}", t.tag, request.subjects[*i], t.subject)),
                None => return Err(format!("{} is not beside {}", t.tag, t.subject)),
            }
            // A word of direction that agrees with the sign, and none
            // opposite: in the figure's clause, or in a clause of its
            // sentence that holds no other figure and no other name.
            let Some(dir) = t.dir else { continue };
            let (want, other) = if dir == Dir::Down { (&words.down, &words.up) } else { (&words.up, &words.down) };
            let words_of = |c: &(usize, usize)| {
                let mut text = lower[c.0..c.1].to_string();
                for m in named.iter().filter(|m| within(c, m.0)) {
                    text.replace_range(m.0 - c.0..m.1.min(c.1) - c.0, &" ".repeat(m.1.min(c.1) - m.0));
                }
                for tag in &request.tags {
                    text = text.replace(&tag.tag, " ");
                }
                flatten(&text)
            };
            let own_clause = words_of(&clause);
            if let Some(word) = has(other, &own_clause) {
                return Err(format!("{}: `{word}` is the wrong direction", t.subject));
            }
            if has(want, &own_clause).is_some() {
                continue;
            }
            let shared: Vec<String> = clauses
                .iter()
                .filter(|c| **c != clause)
                .filter(|c| !tags_at.iter().any(|(other_at, _)| within(c, *other_at)))
                .filter(|c| !named.iter().any(|m| within(c, m.0) && Some(m.2) != own))
                .map(words_of)
                .collect();
            if !shared.iter().any(|c| has(want, c).is_some()) {
                return Err(format!("{}: no word of direction", t.subject));
            }
            if shared.iter().any(|c| has(other, c).is_some()) {
                return Err(format!("{}: the direction is unclear", t.subject));
            }
        }
    }

    let mut out = script;
    for t in &request.tags {
        out = out.replace(&t.tag, &t.said);
    }
    Ok(out)
}

/// The sentences of a script: split after `.`, `!` or `?` where a space or
/// the end follows, so that a price such as 447.24 stays whole.
fn sentences(text: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let chars: Vec<char> = text.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        parts.last_mut().expect("one part").push(*c);
        if matches!(c, '.' | '!' | '?') && chars.get(i + 1).is_none_or(|n| n.is_whitespace()) {
            parts.push(String::new());
        }
    }
    parts.into_iter().filter(|p| !p.trim().is_empty()).collect()
}

/// The clauses of a lower-cased sentence, as ranges: split at a comma, a
/// semicolon or a colon, and at a joining word standing alone, but never
/// within a name ("the S and P").
fn clauses(sentence: &str, named: &[(usize, usize, usize)]) -> Vec<(usize, usize)> {
    let mut breaks: Vec<usize> = sentence.match_indices([',', ';', ':']).map(|(i, _)| i + 1).collect();
    for word in [" and ", " while ", " but ", " with ", " as "] {
        breaks.extend(sentence.match_indices(word).map(|(i, _)| i + 1));
    }
    breaks.retain(|b| !named.iter().any(|(start, end, _)| start < b && b < end));
    breaks.sort_unstable();
    breaks.dedup();
    let mut out = Vec::new();
    let mut from = 0;
    for b in breaks.into_iter().chain(std::iter::once(sentence.len())) {
        if b > from {
            out.push((from, b));
        }
        from = b;
    }
    out
}

/// Where the model is, and how long it is given.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelConfig {
    /// The model server's address on this machine's loopback.
    pub url: String,
    /// The model's name, as the server knows it.
    pub name: String,
    pub timeout: Duration,
    /// The kinds of summary the model words; the rest use the phrase banks.
    pub kinds: Vec<Kind>,
}

/// Why a summary was not worded by the model.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// It did not answer in time.
    Late,
    /// It could not be reached, or answered with an error.
    NotRunning(String),
    /// What it wrote did not pass the checks.
    Refused(String),
}

impl Failure {
    /// The reason as recorded on the entry.
    pub fn reason(&self) -> String {
        match self {
            Failure::Late => "late".into(),
            Failure::NotRunning(why) => format!("not running: {why}"),
            Failure::Refused(why) => format!("refused: {why}"),
        }
    }
}

/// Ask the model to word a request, and check what it writes.
pub async fn word(http: &reqwest::Client, config: &ModelConfig, request: &Request, words: &ModelWords) -> Result<String, Failure> {
    let body = json!({
        "model": config.name,
        "reasoning_effort": "none",
        "temperature": words.temperature,
        "seed": request.seed,
        "max_tokens": words.max_tokens,
        "messages": [
            {"role": "system", "content": request.system},
            {"role": "user", "content": request.user},
        ],
    });
    let url = format!("{}/v1/chat/completions", config.url.trim_end_matches('/'));
    let asked = async {
        let response = http.post(&url).json(&body).send().await.map_err(|e| Failure::NotRunning(reason(&e)))?;
        if !response.status().is_success() {
            return Err(Failure::NotRunning(format!("it answered {}", response.status().as_u16())));
        }
        let answer: serde_json::Value = response.json().await.map_err(|e| Failure::NotRunning(reason(&e)))?;
        answer["choices"][0]["message"]["content"].as_str().map(str::to_string).ok_or_else(|| Failure::NotRunning("its answer holds no script".into()))
    };
    let script = match tokio::time::timeout(config.timeout, asked).await {
        Ok(script) => script?,
        Err(_) => return Err(Failure::Late),
    };
    check(&script, request, words).map_err(Failure::Refused)
}

/// A request error without its address: only what went wrong.
fn reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_connect() {
        "no connection".into()
    } else if e.is_decode() {
        "an answer that is not JSON".into()
    } else {
        "the request failed".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::summary::{Fact, Said};
    use crate::words::Words;

    fn words() -> Words {
        Words::built_in()
    }

    fn fact(subject: &str, figure: Figure, said: Option<&str>, dir: Option<Dir>, note: &'static str) -> Fact {
        Fact { subject: subject.into(), figure, said: said.map(str::to_string), dir, note }
    }

    /// Three falling markets, the first with its price: invented figures.
    fn falling() -> Plan {
        Plan {
            before: vec![],
            body: vec!["Markets check.".into()],
            after: vec![],
            facts: vec![
                fact("A M D", Figure::Move, Some("9.2 percent"), Some(Dir::Down), "the biggest mover"),
                fact("A M D", Figure::Price, Some("447.24"), None, ""),
                fact("Bitcoin", Figure::Move, Some("8.9 percent"), Some(Dir::Down), ""),
                fact("Nvidia", Figure::Move, Some("8.1 percent"), Some(Dir::Down), ""),
            ],
            mood: Some("all falling"),
            said: Said::Always,
        }
    }

    fn req() -> Request {
        request(Kind::MarketUpdate, &falling(), &words().model, &mut Rng::new(3)).unwrap()
    }

    fn refused(script: &str) -> String {
        check(script, &req(), &words().model).unwrap_err()
    }

    const GOOD: &str = "It's a rough screen. A M D is the biggest mover, off [f1] and trading at [f2]. Bitcoin is lower by [f3], and Nvidia has shed [f4].";

    #[test]
    fn the_request_holds_only_the_chosen_facts() {
        let r = req();
        assert_eq!(
            r.user,
            "The day's biggest movers by 24-hour change (overall: all falling):\n\
             - A M D: FALLING by [f1]  (the biggest mover), now priced at [f2]\n\
             - Bitcoin: FALLING by [f3]\n\
             - Nvidia: FALLING by [f4]"
        );
        // No figure is given to the model: only tags.
        for figure in ["9.2", "447.24", "8.9", "8.1"] {
            assert!(!r.user.contains(figure) && !r.system.contains(figure), "{figure}");
        }
        assert_eq!(r.tags.iter().map(|t| t.said.as_str()).collect::<Vec<_>>(), ["9.2 percent", "447.24", "8.9 percent", "8.1 percent"]);
        assert_eq!(r.subjects, ["A M D", "Bitcoin", "Nvidia"]);
        assert!(r.system.contains("market update") && r.system.contains("Style: ") && !r.system.contains('{'), "{}", r.system);
    }

    #[test]
    fn a_fixed_seed_reproduces_the_request_and_seeds_draw_other_styles() {
        let w = words();
        let make = |seed| request(Kind::MarketUpdate, &falling(), &w.model, &mut Rng::new(seed)).unwrap();
        assert_eq!(make(11), make(11));
        let systems: std::collections::HashSet<String> = (0..40).map(|s| make(s).system).collect();
        assert!(systems.len() > 5, "{} styles and shapes over forty seeds", systems.len());
        // The facts are the same whatever the style.
        assert!((0..40).all(|s| make(s).user == make(0).user));
    }

    #[test]
    fn nothing_to_word_asks_nothing() {
        let mut plan = falling();
        plan.facts.clear();
        assert_eq!(request(Kind::MarketUpdate, &plan, &words().model, &mut Rng::new(1)), None);
        assert_eq!(request(Kind::HostStatus, &falling(), &words().model, &mut Rng::new(1)), None);
    }

    #[test]
    fn a_sound_script_passes_and_its_tags_become_figures() {
        assert_eq!(
            check(GOOD, &req(), &words().model).unwrap(),
            "It's a rough screen. A M D is the biggest mover, off 9.2 percent and trading at 447.24. Bitcoin is lower by 8.9 percent, and Nvidia has shed 8.1 percent."
        );
    }

    #[test]
    fn a_figure_left_out_or_repeated_is_refused() {
        assert_eq!(refused("A M D is the biggest mover, off [f1] and trading at [f2]. Bitcoin is lower by [f3]."), "[f4] used 0 times");
        assert_eq!(refused(&GOOD.replace("[f4]", "[f3]")), "[f3] used 2 times");
        assert_eq!(refused(&format!("{GOOD} Ethereum is off [f5].")), "a tag the rules did not issue");
        assert_eq!(refused(""), "empty");
    }

    #[test]
    fn a_reversed_direction_is_refused() {
        assert!(refused(&GOOD.replace("is lower by [f3]", "is up [f3]")).contains("wrong direction"));
        assert!(refused(&GOOD.replace("has shed [f4]", "climbs [f4]")).contains("Nvidia"));
        assert!(refused(&GOOD.replace("is lower by [f3]", "moves [f3]")).contains("no word of direction"));
    }

    #[test]
    fn an_added_claim_is_refused() {
        assert_eq!(refused(&GOOD.replace("It's a rough screen.", "Heading into the close, it's a rough screen.")), "an added claim: `close`");
        assert!(refused(&GOOD.replace("It's a rough screen.", "Sellers will keep pressing.")).contains("will"));
        assert!(refused(&GOOD.replace("It's a rough screen.", "It's rough because of earnings.")).contains("added claim"));
    }

    #[test]
    fn a_figure_of_the_models_own_is_refused() {
        assert_eq!(refused(&GOOD.replace("It's a rough screen.", "All 3 are lower.")), "a digit outside a tag");
        assert_eq!(refused(&GOOD.replace("It's a rough screen.", "All three are lower.")), "a number word outside a tag: `three`");
        assert!(refused(&GOOD.replace("off [f1]", "off nearly ten percent, [f1],")).contains("number word"));
    }

    #[test]
    fn a_figure_beside_another_market_is_refused() {
        // Each tag in its own sentence, with the wrong name.
        let swapped = "A M D is the biggest mover, off [f3] and trading at [f2]. Bitcoin is lower by [f1], and Nvidia has shed [f4].";
        assert_eq!(refused(swapped), "[f3] is beside A M D, not Bitcoin");
        // Both names in one sentence, the figures crossed.
        let crossed = "A M D is the biggest mover, off [f1] and trading at [f2]. Bitcoin is lower by [f4], and Nvidia has shed [f3].";
        assert_eq!(refused(crossed), "[f3] is beside Nvidia, not Bitcoin");
        assert_eq!(refused("The biggest mover is off [f1], trading at [f2]. Bitcoin is lower by [f3], and Nvidia has shed [f4]."), "[f1] is not beside A M D");
        // A figure before its name, in a clause of its own, is beside it.
        let before = "Off [f1], A M D is the biggest mover, last at [f2]. Bitcoin is lower by [f3], and Nvidia has shed [f4].";
        assert!(check(before, &req(), &words().model).is_ok());
    }

    #[test]
    fn faded_is_a_known_false_refusal() {
        // "faded" is a fall, and the list of falling words does not hold it:
        // a sound script is refused, and the summary falls back to the
        // phrase banks.
        assert_eq!(refused(&GOOD.replace("has shed [f4]", "faded [f4]")), "Nvidia: no word of direction");
    }

    #[test]
    fn a_direction_elsewhere_in_the_sentence_serves_where_none_opposes_it() {
        let ok = "Everything is lower: A M D, the biggest mover, by [f1] to [f2], Bitcoin by [f3], Nvidia by [f4].";
        assert!(check(ok, &req(), &words().model).is_ok(), "{:?}", check(ok, &req(), &words().model));
    }

    #[test]
    fn a_name_with_a_number_in_it_is_not_a_figure_of_the_models_own() {
        let plan = Plan {
            before: vec![],
            body: vec![],
            after: vec![],
            facts: vec![
                fact("the book", Figure::Move, Some("3k"), Some(Dir::Up), "total"),
                fact("the Ethereum 3400 call", Figure::Move, Some("400 dollars"), Some(Dir::Down), "moved most"),
                fact("Ethereum", Figure::Move, None, None, "flat"),
            ],
            mood: None,
            said: Said::Always,
        };
        let w = words();
        let r = request(Kind::PnlSummary, &plan, &w.model, &mut Rng::new(1)).unwrap();
        assert!(r.user.contains("- Ethereum: about FLAT, give no figure"), "{}", r.user);
        let ok = "The book is ahead [f1]. The Ethereum 3400 call is the drag, off [f2], and Ethereum itself is about flat.";
        assert_eq!(check(ok, &r, &w.model).unwrap(), "The book is ahead 3k. The Ethereum 3400 call is the drag, off 400 dollars, and Ethereum itself is about flat.");
        // The flat name left out.
        assert_eq!(check("The book is ahead [f1]. The Ethereum 3400 call is off [f2].", &r, &w.model).unwrap_err(), "Ethereum is not mentioned");
        // A strike that is not the name's is a digit of the model's own.
        assert_eq!(check("The book is ahead [f1]. The Ethereum 3500 call is off [f2], Ethereum flat.", &r, &w.model).unwrap_err(), "a digit outside a tag");
    }

    #[test]
    fn a_pnl_summary_is_a_days_total_said_total_first() {
        let plan = Plan {
            before: vec!["P and L over twenty-four hours.".into()],
            body: vec![],
            after: vec![],
            facts: vec![
                fact("the book", Figure::Move, Some("12k"), Some(Dir::Down), "the whole book's total"),
                fact("Options", Figure::Move, Some("9k"), Some(Dir::Down), "the book that contributed most to the total"),
            ],
            mood: None,
            said: Said::Always,
        };
        let w = words();
        let r = request(Kind::PnlSummary, &plan, &w.model, &mut Rng::new(1)).unwrap();
        // The facts mark a loss as down, not as falling, and the model is
        // told the day is over and the period already said.
        assert!(r.user.contains("- the book: DOWN by [f1]") && r.user.contains("- Options: DOWN by [f2]"), "{}", r.user);
        assert!(r.system.contains("must match DOWN or UP") && r.system.contains("has lost") && !r.system.contains('{'), "{}", r.system);
        assert!(r.user.contains("do not say it"), "{}", r.user);
        let ok = "the book is down [f1]. Options has lost [f2], the book that contributed most.";
        let body = check(ok, &r, &w.model).unwrap();
        // Its first letter is raised where it joins the script.
        assert_eq!(plan.with_body(&body), "P and L over twenty-four hours. The book is down 12k. Options has lost 9k, the book that contributed most.");
        // A continuing tense is refused: the day's total is not moving now.
        assert_eq!(check("The book is falling by [f1]. Options is down [f2].", &r, &w.model).unwrap_err(), "a word this kind refuses: `falling`");
        assert_eq!(check("The book is down [f1]. Options is slipping, lower by [f2].", &r, &w.model).unwrap_err(), "a word this kind refuses: `slipping`");
        // The total is said first.
        assert_eq!(check("Options is down [f2], and the book is lower by [f1].", &r, &w.model).unwrap_err(), "[f1] is not said first");
        // A market update may still say a market is sliding.
        assert!(check(GOOD.replace("is lower by", "is sliding").as_str(), &req(), &w.model).is_ok());
    }
}
