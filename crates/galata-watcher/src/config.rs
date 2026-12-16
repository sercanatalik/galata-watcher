//! What the watcher is told to watch, as kept in `config.json`.
//!
//! A configuration is checked whole: every problem is named, and one that
//! has any is not used. There is no setting that switches off liquidation or
//! near-liquidation alerts, and a field that tries to is named as a problem
//! rather than ignored.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::alert::Topic;
use crate::client::AccountRef;

/// The allowed range for the near-liquidation distance, in percent.
pub const NEAR_LIQ_MIN: Decimal = Decimal::from_parts(2, 0, 0, false, 0);
pub const NEAR_LIQ_MAX: Decimal = Decimal::from_parts(50, 0, 0, false, 0);
pub const NEAR_LIQ_DEFAULT: Decimal = Decimal::from_parts(15, 0, 0, false, 0);

/// The allowed range for the move-alert step, in percent.
pub const MOVE_MIN: Decimal = Decimal::from_parts(5, 0, 0, false, 1);
pub const MOVE_MAX: Decimal = Decimal::from_parts(10, 0, 0, false, 0);
pub const MOVE_DEFAULT: Decimal = Decimal::from_parts(1, 0, 0, false, 0);


#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    #[default]
    Mainnet,
    Testnet,
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Above,
    Below,
}

impl Direction {
    pub fn word(self) -> &'static str {
        match self {
            Direction::Above => "above",
            Direction::Below => "below",
        }
    }
}

/// A price the trader wants to be told about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub id: String,
    pub market: String,
    #[serde(with = "rust_decimal::serde::str")]
    pub price: Decimal,
    pub direction: Direction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Raised by every re-arm. A firing recorded at an older generation no
    /// longer counts, so the level is armed again.
    #[serde(default)]
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digest {
    /// `HH:MM`, 24-hour.
    pub time: String,
    /// An IANA zone name: `UTC`, `Europe/Istanbul`.
    pub zone: String,
}

impl Default for Digest {
    fn default() -> Self {
        Self {
            time: "07:00".into(),
            zone: "UTC".into(),
        }
    }
}

impl Digest {
    /// Hour and minute; only call on a validated configuration.
    pub fn hour_minute(&self) -> (i8, i8) {
        parse_hh_mm(&self.time).unwrap_or((7, 0))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub version: u64,
    /// The watched accounts, by venue and alias. `None` watches every
    /// account galata-markets serves the watcher, a new one as soon as it is
    /// served.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<AccountRef>>,
    #[serde(default)]
    pub network: Network,
    pub telegram_chat: String,
    /// The forum topics of `telegram_chat`, by thread id: where each
    /// topic's messages are posted. A topic not named here, or every topic
    /// when this is empty, goes to the chat's General topic.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub telegram_topics: BTreeMap<Topic, u64>,
    #[serde(with = "rust_decimal::serde::str")]
    pub near_liquidation_pct: Decimal,
    #[serde(default)]
    pub digest: Digest,
    /// Take-profit and stop-loss fill alerts, for every ticker. On unless
    /// set to `false`.
    #[serde(default = "on", deserialize_with = "stop_switch")]
    pub stop_alerts: bool,
    /// The quarter-hourly PnL summary. On unless set to `false`.
    #[serde(default = "on")]
    pub pnl_summary: bool,
    /// The eight-hourly options risk digest (`add-options-risk-digest`). On
    /// unless set to `false`.
    #[serde(default = "on")]
    pub options_digest: bool,
    /// The hourly algo book update in the algos topic
    /// (`add-algo-book-update`). On unless set to `false`.
    #[serde(default = "on")]
    pub algo_book: bool,
    /// Algos the algo book leaves out, by name: the deployment's to choose.
    /// None when left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub algo_book_hide: Vec<String>,
    /// The ten-minute market update. On unless set to `false`; nothing
    /// is sent while the watchlist is empty. **The watchlist is the shared
    /// one**, read from galata-markets (`dynamic-watchlist-on-bus`); a
    /// `watchlist` an older galata-desk still writes here is accepted and
    /// ignored.
    #[serde(default = "on")]
    pub market_update: bool,
    /// The asset class the market update groups a market under, by market,
    /// where the built-in class is not the one wanted: `{"xyz:TLT":
    /// "Rates"}`. Each is one of [`crate::markets::CLASSES`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub market_classes: BTreeMap<String, String>,
    /// Alerts when a watched market moves `move_pct` from its pinned price.
    /// On unless set to `false`.
    #[serde(default = "on")]
    pub move_alerts: bool,
    /// The move, in percent of the pinned price, that is alerted.
    #[serde(default = "move_default", with = "rust_decimal::serde::str")]
    pub move_pct: Decimal,
    #[serde(default)]
    pub levels: Vec<Level>,
    /// galata-markets, on the tailnet: `http://<host>:8780`. The services
    /// mode asks its `/v1/health` each minute, and is quiet while this is
    /// absent (`add-service-health-monitoring`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markets_url: Option<String>,
}

fn on() -> bool {
    true
}

fn move_default() -> Decimal {
    MOVE_DEFAULT
}

/// `true` or `false`. A `config.json` saved by an earlier watcher holds a
/// map of tickers instead: it reads as on unless it switched one off.
fn stop_switch<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        One(bool),
        ByTicker(BTreeMap<String, bool>),
    }
    Ok(match Either::deserialize(d)? {
        Either::One(on) => on,
        Either::ByTicker(m) => m.values().all(|on| *on),
    })
}

/// What a writer said about a level's state, kept so the API can tell a
/// re-arm from a level left as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatedLevel {
    Armed,
    Fired,
    Unstated,
}

/// A configuration that passed every check, with what the writer said about
/// each level's state, by level id.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub config: Config,
    pub stated: BTreeMap<String, StatedLevel>,
}

const TOP_KEYS: &[&str] = &[
    "version",
    "accounts",
    "network",
    "telegram_chat",
    "telegram_topics",
    "near_liquidation_pct",
    "digest",
    "stop_alerts",
    "pnl_summary",
    "options_digest",
    "algo_book",
    "algo_book_hide",
    "market_update",
    "market_classes",
    // Accepted and ignored: an older galata-desk writes its watchlist here.
    "watchlist",
    "move_alerts",
    "move_pct",
    "levels",
    "markets_url",
];
const LEVEL_KEYS: &[&str] = &[
    "id",
    "market",
    "price",
    "direction",
    "note",
    "generation",
    "state",
    "fired_at",
];

/// Check a configuration document. Every problem found is returned, each
/// naming its field; none means the document can be used as it is.
pub fn check(doc: &Value) -> Result<Checked, Vec<String>> {
    let mut problems = Vec::new();
    let Some(obj) = doc.as_object() else {
        return Err(vec!["the configuration must be a JSON object".into()]);
    };
    for key in obj.keys() {
        if !TOP_KEYS.contains(&key.as_str()) {
            if key.contains("liquidation") {
                problems.push(format!(
                    "`{key}`: liquidation and near-liquidation alerts cannot be switched off"
                ));
            } else {
                problems.push(format!("`{key}`: not a configuration field"));
            }
        }
    }

    let version = obj.get("version").and_then(Value::as_u64).unwrap_or(0);

    // A configuration saved before accounts were named by alias. Its
    // address is not turned into an alias: the owner names the accounts.
    if obj.contains_key("address") {
        problems.retain(|p| !p.starts_with("`address`"));
        problems.push(
            "`address`: the watcher no longer watches an address; name accounts by venue and alias in `accounts`, or leave `accounts` out to watch every account galata-markets serves it"
                .into(),
        );
    }

    let accounts = match obj.get("accounts") {
        None | Some(Value::Null) => None,
        Some(Value::Array(rows)) if rows.is_empty() => {
            problems.push("`accounts`: name at least one account, or leave `accounts` out to watch every one".into());
            None
        }
        Some(Value::Array(rows)) => {
            let mut named: Vec<AccountRef> = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                if let Some(a) = check_account(i, row, &mut problems)
                    && !named.contains(&a)
                {
                    named.push(a);
                }
            }
            Some(named)
        }
        Some(_) => {
            problems.push("`accounts`: must be a list of {\"venue\", \"alias\"}".into());
            None
        }
    };

    let network = match obj.get("network") {
        None | Some(Value::Null) => Network::Mainnet,
        Some(v) => serde_json::from_value(v.clone()).unwrap_or_else(|_| {
            problems.push("`network`: must be `mainnet` or `testnet`".into());
            Network::Mainnet
        }),
    };

    let telegram_chat = match obj.get("telegram_chat") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => {
            problems.push("`telegram_chat`: required: the chat id the bot sends to".into());
            String::new()
        }
    };

    let mut telegram_topics = BTreeMap::new();
    match obj.get("telegram_topics") {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            for (name, id) in m {
                let Some(topic) = Topic::from_name(name) else {
                    problems.push(format!("`telegram_topics.{name}`: not a topic: use risk, markets, book, ops or algos"));
                    continue;
                };
                match id.as_u64() {
                    Some(id) if id > 0 => {
                        telegram_topics.insert(topic, id);
                    }
                    _ => problems.push(format!("`telegram_topics.{name}`: must be the topic's thread id, a whole number above 0")),
                }
            }
        }
        Some(_) => problems.push("`telegram_topics`: must be an object of topic name to thread id".into()),
    }

    let near_liquidation_pct = match obj.get("near_liquidation_pct") {
        None | Some(Value::Null) => NEAR_LIQ_DEFAULT,
        Some(v) => match decimal(v) {
            Some(d) if (NEAR_LIQ_MIN..=NEAR_LIQ_MAX).contains(&d) => d,
            _ => {
                problems.push(format!(
                    "`near_liquidation_pct`: must be a number from {NEAR_LIQ_MIN} to {NEAR_LIQ_MAX}"
                ));
                NEAR_LIQ_DEFAULT
            }
        },
    };

    let digest = match obj.get("digest") {
        None | Some(Value::Null) => Digest::default(),
        Some(v) => match serde_json::from_value::<Digest>(v.clone()) {
            Ok(d) => {
                if parse_hh_mm(&d.time).is_none() {
                    problems.push("`digest.time`: must be HH:MM, 24-hour".into());
                }
                if jiff::tz::TimeZone::get(&d.zone).is_err() {
                    problems.push(format!("`digest.zone`: `{}` is not a known time zone", d.zone));
                }
                d
            }
            Err(_) => {
                problems.push("`digest`: must be {\"time\": \"HH:MM\", \"zone\": \"<IANA zone>\"}".into());
                Digest::default()
            }
        },
    };

    let stop_alerts = match obj.get("stop_alerts") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        // Written by an earlier watcher, which set it per ticker. An empty
        // map, the only kind it ever wrote by default, meant on.
        Some(Value::Object(m)) if m.is_empty() => true,
        Some(_) => {
            problems.push("`stop_alerts`: must be true or false".into());
            true
        }
    };

    let pnl_summary = match obj.get("pnl_summary") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            problems.push("`pnl_summary`: must be true or false".into());
            true
        }
    };

    let options_digest = match obj.get("options_digest") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            problems.push("`options_digest`: must be true or false".into());
            true
        }
    };

    let algo_book = match obj.get("algo_book") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            problems.push("`algo_book`: must be true or false".into());
            true
        }
    };

    let algo_book_hide = match obj.get("algo_book_hide") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(names)) if names.iter().all(|n| n.as_str().is_some_and(|n| !n.trim().is_empty())) => {
            names.iter().filter_map(|n| n.as_str().map(|n| n.trim().to_string())).collect()
        }
        Some(_) => {
            problems.push("`algo_book_hide`: must be a list of algo names".into());
            Vec::new()
        }
    };

    let market_update = match obj.get("market_update") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            problems.push("`market_update`: must be true or false".into());
            true
        }
    };

    let mut market_classes = BTreeMap::new();
    let classes = crate::markets::CLASSES.join(", ");
    match obj.get("market_classes") {
        None | Some(Value::Null) => {}
        Some(Value::Object(by_market)) => {
            for (market, class) in by_market {
                match class.as_str().filter(|c| crate::markets::CLASSES.contains(c)) {
                    Some(c) if !market.trim().is_empty() => {
                        market_classes.insert(market.clone(), c.to_string());
                    }
                    Some(_) => problems.push("`market_classes`: a market must be named".into()),
                    None => problems.push(format!("`market_classes.{market}`: must be one of {classes}")),
                }
            }
        }
        Some(_) => problems.push("`market_classes`: must be an object of market to class".into()),
    }

    let move_alerts = match obj.get("move_alerts") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            problems.push("`move_alerts`: must be true or false".into());
            true
        }
    };

    let markets_url = match obj.get("markets_url") {
        None | Some(Value::Null) => None,
        // Parsed, not prefix-matched: a display name such as "my Mac (2)"
        // starts with http:// just as well, and every ask would then fail.
        Some(Value::String(u))
            if reqwest::Url::parse(u).is_ok_and(|p| {
                matches!(p.scheme(), "http" | "https")
                    && p.host_str().is_some_and(|h| !h.is_empty())
                    && p.path() == "/"
                    && p.query().is_none()
                    && p.fragment().is_none()
            }) =>
        {
            Some(u.trim_end_matches('/').to_string())
        }
        Some(_) => {
            problems.push("`markets_url`: must be galata-markets' address, http:// or https://".into());
            None
        }
    };
    let move_pct = match obj.get("move_pct") {
        None | Some(Value::Null) => MOVE_DEFAULT,
        Some(v) => match decimal(v) {
            Some(d) if (MOVE_MIN..=MOVE_MAX).contains(&d) => d,
            _ => {
                problems.push(format!("`move_pct`: must be a number from {MOVE_MIN} to {MOVE_MAX}"));
                MOVE_DEFAULT
            }
        },
    };

    let mut levels = Vec::new();
    let mut stated = BTreeMap::new();
    match obj.get("levels") {
        None | Some(Value::Null) => {}
        Some(Value::Array(rows)) => {
            let mut ids = BTreeSet::new();
            for (i, row) in rows.iter().enumerate() {
                if let Some((level, state)) = check_level(i, row, &mut problems) {
                    if !ids.insert(level.id.clone()) {
                        problems.push(format!("`levels[{i}].id`: `{}` is used twice", level.id));
                    }
                    stated.insert(level.id.clone(), state);
                    levels.push(level);
                }
            }
        }
        Some(_) => problems.push("`levels`: must be a list".into()),
    }

    if problems.is_empty() {
        Ok(Checked {
            config: Config {
                version,
                accounts,
                network,
                telegram_chat,
                telegram_topics,
                near_liquidation_pct,
                digest,
                stop_alerts,
                pnl_summary,
                options_digest,
                algo_book,
                algo_book_hide,
                market_update,
                market_classes,
                move_alerts,
                move_pct,
                levels,
                markets_url,
            },
            stated,
        })
    } else {
        Err(problems)
    }
}

/// One watched account: a venue and an alias, each a name galata-markets
/// serves (letters, digits, `-` and `_`), and never an address.
fn check_account(i: usize, row: &Value, problems: &mut Vec<String>) -> Option<AccountRef> {
    let Some(obj) = row.as_object() else {
        problems.push(format!("`accounts[{i}]`: must be {{\"venue\", \"alias\"}}"));
        return None;
    };
    let before = problems.len();
    for key in obj.keys() {
        if key != "venue" && key != "alias" {
            problems.push(format!("`accounts[{i}].{key}`: not an account field; an account is its venue and alias"));
        }
    }
    let mut part = |field: &str| -> Option<String> {
        match obj.get(field).and_then(Value::as_str).map(str::trim) {
            Some(v) if is_address(v) || v.starts_with("0x") && v.len() > 20 => {
                problems.push(format!("`accounts[{i}].{field}`: `{v}` is an address; name the account by its alias, as galata-markets lists it"));
                None
            }
            Some(v) if is_name(v) => Some(v.to_string()),
            Some(v) => {
                problems.push(format!("`accounts[{i}].{field}`: `{v}` is not a name: letters, digits, `-` and `_`"));
                None
            }
            None => {
                problems.push(format!("`accounts[{i}].{field}`: required"));
                None
            }
        }
    };
    let (venue, alias) = (part("venue"), part("alias"));
    if problems.len() > before {
        return None;
    }
    Some(AccountRef::new(venue?, alias?))
}

/// A venue or alias as galata-markets names one.
fn is_name(v: &str) -> bool {
    !v.is_empty() && v.len() <= 64 && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The accounts in `named` that galata-markets does not list, each as the
/// problem a write is refused with.
pub fn unserved(named: &[AccountRef], listed: &[AccountRef]) -> Vec<String> {
    named
        .iter()
        .enumerate()
        .filter(|(_, a)| !listed.contains(a))
        .map(|(i, a)| format!("`accounts[{i}]`: galata-markets serves the watcher no account {} {}", a.venue, a.alias))
        .collect()
}

fn check_level(i: usize, row: &Value, problems: &mut Vec<String>) -> Option<(Level, StatedLevel)> {
    let Some(obj) = row.as_object() else {
        problems.push(format!("`levels[{i}]`: must be an object"));
        return None;
    };
    let before = problems.len();
    for key in obj.keys() {
        if !LEVEL_KEYS.contains(&key.as_str()) {
            problems.push(format!("`levels[{i}].{key}`: not a level field"));
        }
    }
    let market = obj
        .get("market")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    if market.is_none() {
        problems.push(format!("`levels[{i}].market`: required"));
    }
    let price = obj.get("price").and_then(decimal).filter(|p| *p > Decimal::ZERO);
    if price.is_none() {
        problems.push(format!("`levels[{i}].price`: must be a positive number"));
    }
    let direction = obj
        .get("direction")
        .and_then(|v| serde_json::from_value::<Direction>(v.clone()).ok());
    if direction.is_none() {
        problems.push(format!("`levels[{i}].direction`: must be `above` or `below`"));
    }
    let note = match obj.get("note") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(s.trim().to_string()),
        Some(_) => {
            problems.push(format!("`levels[{i}].note`: must be text"));
            None
        }
    };
    let generation = obj.get("generation").and_then(Value::as_u64).unwrap_or(0);
    let state = match obj.get("state").and_then(Value::as_str) {
        None => StatedLevel::Unstated,
        Some("armed") => StatedLevel::Armed,
        Some("fired") => StatedLevel::Fired,
        Some(_) => {
            problems.push(format!("`levels[{i}].state`: must be `armed` or `fired`"));
            StatedLevel::Unstated
        }
    };
    if problems.len() > before {
        return None;
    }
    let (market, price, direction) = (market?, price?, direction?);
    let id = match obj.get("id").and_then(Value::as_str).map(str::trim) {
        Some(id) if !id.is_empty() => id.to_string(),
        // A level written by hand without an id gets one from what it is,
        // so the same level keeps the same id across edits.
        _ => format!("{}-{}-{}", market, direction.word(), price.normalize()),
    };
    Some((
        Level {
            id,
            market,
            price,
            direction,
            note,
            generation,
        },
        state,
    ))
}

fn decimal(v: &Value) -> Option<Decimal> {
    match v {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    }
}

fn is_address(a: &str) -> bool {
    a.len() == 42 && a.starts_with("0x") && a[2..].chars().all(|c| c.is_ascii_hexdigit())
}

fn parse_hh_mm(s: &str) -> Option<(i8, i8)> {
    let (h, m) = s.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let (h, m): (i8, i8) = (h.parse().ok()?, m.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h, m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub fn valid() -> Value {
        json!({
            "accounts": [{"venue": "hyperliquid", "alias": "acct"}, {"venue": "derive-xyz", "alias": "purse_s3"}],
            "telegram_chat": "12345",
            "near_liquidation_pct": "15",
            "digest": {"time": "07:00", "zone": "Europe/Istanbul"},
            "stop_alerts": false,
            "levels": [{"id": "btc-58k", "market": "BTC", "price": "58000", "direction": "below", "note": "support"}]
        })
    }

    #[test]
    fn accounts_absent_watch_every_account_and_named_ones_are_venue_and_alias() {
        let mut doc = valid();
        doc.as_object_mut().unwrap().remove("accounts");
        let c = check(&doc).unwrap().config;
        assert_eq!(c.accounts, None, "absent: every account galata-markets serves");
        assert!(!serde_json::to_value(&c).unwrap().as_object().unwrap().contains_key("accounts"), "saved as absent");
        doc["accounts"] = Value::Null;
        assert_eq!(check(&doc).unwrap().config.accounts, None);

        doc["accounts"] = json!([{"venue": "hyperliquid", "alias": "acct"}, {"venue": "hyperliquid", "alias": "acct"}]);
        assert_eq!(check(&doc).unwrap().config.accounts.unwrap().len(), 1, "named twice, watched once");

        for (bad, named) in [
            (json!([]), "`accounts`: name at least one"),
            (json!("acct"), "`accounts`: must be a list"),
            (json!(["acct"]), "`accounts[0]`: must be"),
            (json!([{"venue": "hyperliquid", "alias": "my acct"}]), "`accounts[0].alias`: `my acct` is not a name"),
            (json!([{"venue": "hyperliquid", "alias": "acct", "address": "x"}]), "`accounts[0].address`: not an account field"),
        ] {
            doc["accounts"] = bad;
            let problems = check(&doc).unwrap_err();
            assert!(problems.iter().any(|p| p.starts_with(named)), "{named}: {problems:?}");
        }
    }

    #[test]
    fn an_address_where_an_alias_belongs_is_refused_naming_the_account() {
        let mut doc = valid();
        doc["accounts"] = json!([{"venue": "hyperliquid", "alias": "0x00000000000000000000000000000000000000AA"}]);
        let problems = check(&doc).unwrap_err();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].starts_with("`accounts[0].alias`") && problems[0].contains("is an address"), "{problems:?}");
    }

    #[test]
    fn a_configuration_holding_an_address_is_refused_naming_accounts() {
        let mut old = valid();
        old.as_object_mut().unwrap().remove("accounts");
        old["address"] = json!("0x00000000000000000000000000000000000000aa");
        old["version"] = json!(1);
        let problems = check(&old).unwrap_err();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].starts_with("`address`") && problems[0].contains("`accounts`"), "{problems:?}");
        // Read as saved, it holds no address either: nothing guesses an alias.
        let read: Config = serde_json::from_value(old).unwrap();
        assert!(read.accounts.is_none());
        assert!(!serde_json::to_string(&read).unwrap().contains("0x"));
    }

    #[test]
    fn an_account_galata_markets_does_not_list_is_named() {
        let listed = [AccountRef::new("hyperliquid", "acct")];
        let named = [AccountRef::new("hyperliquid", "acct"), AccountRef::new("derive-xyz", "purse_s9")];
        assert_eq!(unserved(&named, &listed), ["`accounts[1]`: galata-markets serves the watcher no account derive-xyz purse_s9"]);
        assert!(unserved(&named[..1], &listed).is_empty());
    }

    #[test]
    fn telegram_topics_are_thread_ids_by_topic_name_or_absent() {
        let c = check(&valid()).unwrap().config;
        assert!(c.telegram_topics.is_empty(), "absent: everything to General");
        assert!(!serde_json::to_value(&c).unwrap().as_object().unwrap().contains_key("telegram_topics"), "saved as absent");

        let mut doc = valid();
        doc["telegram_topics"] = json!({"risk": 42, "markets": 43, "book": 44, "ops": 1});
        let c = check(&doc).unwrap().config;
        assert_eq!(c.telegram_topics[&Topic::Risk], 42);
        assert_eq!(c.telegram_topics[&Topic::Ops], 1, "1 is General, and accepted");
        assert_eq!(serde_json::to_value(&c).unwrap()["telegram_topics"], json!({"risk": 42, "markets": 43, "book": 44, "ops": 1}));
        doc["telegram_topics"] = json!({"risk": 42, "algos": 77});
        let c = check(&doc).unwrap().config;
        assert_eq!(c.telegram_topics[&Topic::Algos], 77, "the algos topic (`add-algo-trade-alerts`)");
        doc["telegram_topics"] = Value::Null;
        assert!(check(&doc).unwrap().config.telegram_topics.is_empty());

        for (bad, named) in [
            (json!({"general": 1}), "`telegram_topics.general`"),
            (json!({"risk": 0}), "`telegram_topics.risk`"),
            (json!({"risk": -3}), "`telegram_topics.risk`"),
            (json!({"risk": 4.5}), "`telegram_topics.risk`"),
            (json!({"risk": "42"}), "`telegram_topics.risk`"),
            (json!([42]), "`telegram_topics`"),
        ] {
            doc["telegram_topics"] = bad;
            let problems = check(&doc).unwrap_err();
            assert!(problems.iter().any(|p| p.contains(named)), "{problems:?}");
        }
    }

    #[test]
    fn markets_url_is_galata_markets_address_or_absent() {
        assert_eq!(check(&valid()).unwrap().config.markets_url, None, "absent: the services mode is quiet");
        let mut doc = valid();
        doc["markets_url"] = json!("http://100.64.0.7:8780/");
        assert_eq!(
            check(&doc).unwrap().config.markets_url.as_deref(),
            Some("http://100.64.0.7:8780"),
            "kept without its trailing slash"
        );
        doc["markets_url"] = json!("http://my-mac:8780");
        assert!(check(&doc).is_ok(), "a tailnet name");
        for bad in [
            json!("100.64.0.7:8780"),
            json!(8780),
            json!("ftp://x"),
            json!("http://"),
            json!("http://my Mac (2):8780"),
            json!("http://my-mac:8780/v1/health"),
            json!("http://my-mac:8780/?x=1"),
        ] {
            doc["markets_url"] = bad;
            let problems = check(&doc).unwrap_err();
            assert!(problems.iter().any(|p| p.contains("`markets_url`")), "{problems:?}");
        }
    }

    #[test]
    fn a_valid_configuration_is_accepted_with_defaults_filled() {
        let c = check(&valid()).unwrap().config;
        let named = c.accounts.as_deref().unwrap();
        assert_eq!(named, [AccountRef::new("hyperliquid", "acct"), AccountRef::new("derive-xyz", "purse_s3")]);
        assert_eq!(c.network, Network::Mainnet);
        assert!(!c.stop_alerts);
        assert_eq!(c.levels[0].generation, 0);
        assert_eq!(c.digest.hour_minute(), (7, 0));
    }

    #[test]
    fn stop_alerts_are_one_switch_on_by_default() {
        let mut doc = valid();
        doc.as_object_mut().unwrap().remove("stop_alerts");
        assert!(check(&doc).unwrap().config.stop_alerts);
        doc["stop_alerts"] = json!({});
        assert!(check(&doc).unwrap().config.stop_alerts, "an earlier watcher's empty map");
        doc["stop_alerts"] = json!({"SOL": false});
        assert_eq!(check(&doc).unwrap_err(), ["`stop_alerts`: must be true or false"]);
    }

    #[test]
    fn the_options_digest_is_one_switch_on_by_default() {
        let doc = valid();
        assert!(check(&doc).unwrap().config.options_digest, "absent reads on");
        let mut off = doc.clone();
        off["options_digest"] = json!(false);
        assert!(!check(&off).unwrap().config.options_digest);
        off["options_digest"] = json!("sometimes");
        assert_eq!(check(&off).unwrap_err(), ["`options_digest`: must be true or false"]);
    }

    #[test]
    fn the_algo_book_hides_the_algos_named() {
        let mut doc = json!({"telegram_chat": "1"});
        assert!(check(&doc).unwrap().config.algo_book_hide.is_empty(), "none when left out");
        doc["algo_book_hide"] = json!(["a1", " a2 "]);
        assert_eq!(check(&doc).unwrap().config.algo_book_hide, ["a1", "a2"]);
        for bad in [json!("a1"), json!([1]), json!([""])] {
            doc["algo_book_hide"] = bad;
            assert_eq!(check(&doc).unwrap_err(), ["`algo_book_hide`: must be a list of algo names"]);
        }
    }

    #[test]
    fn the_algo_book_update_is_one_switch_on_by_default() {
        let doc = valid();
        assert!(check(&doc).unwrap().config.algo_book, "absent reads on");
        let mut off = doc.clone();
        off["algo_book"] = json!(false);
        assert!(!check(&off).unwrap().config.algo_book);
        off["algo_book"] = json!("hourly");
        assert_eq!(check(&off).unwrap_err(), ["`algo_book`: must be true or false"]);
        let mut earlier = serde_json::to_value(check(&doc).unwrap().config).unwrap();
        earlier.as_object_mut().unwrap().remove("algo_book");
        assert!(serde_json::from_value::<Config>(earlier).unwrap().algo_book, "a config.json without it");
    }

    #[test]
    fn the_pnl_summary_is_one_switch_on_by_default() {
        let doc = valid();
        assert!(check(&doc).unwrap().config.pnl_summary, "absent reads on");
        let mut off = doc.clone();
        off["pnl_summary"] = json!(false);
        assert!(!check(&off).unwrap().config.pnl_summary);
        off["pnl_summary"] = json!("sometimes");
        assert_eq!(check(&off).unwrap_err(), ["`pnl_summary`: must be true or false"]);
        let saved = serde_json::to_value(check(&doc).unwrap().config).unwrap();
        let mut earlier = saved.clone();
        earlier.as_object_mut().unwrap().remove("pnl_summary");
        assert!(serde_json::from_value::<Config>(earlier).unwrap().pnl_summary, "a config.json without it");
    }

    #[test]
    fn the_documented_example_is_a_valid_configuration() {
        let doc = include_str!("../../../docs/src/configuration.md");
        let block = doc.split("```json").nth(1).and_then(|b| b.split("```").next()).unwrap();
        let c = check(&serde_json::from_str(block).unwrap()).unwrap().config;
        assert!(c.move_alerts);
        assert_eq!(c.move_pct, MOVE_DEFAULT);
    }

    #[test]
    fn move_alerts_are_a_switch_and_a_step_in_range() {
        let doc = valid();
        let c = check(&doc).unwrap().config;
        assert!(c.move_alerts, "absent reads on");
        assert_eq!(c.move_pct, MOVE_DEFAULT, "absent reads 1%");

        let mut set = doc.clone();
        set["move_alerts"] = json!(false);
        set["move_pct"] = json!("2");
        let c = check(&set).unwrap().config;
        assert!(!c.move_alerts);
        assert_eq!(c.move_pct, Decimal::from(2));
        set["move_pct"] = json!(0.5);
        assert_eq!(check(&set).unwrap().config.move_pct.to_string(), "0.5", "the lower bound is allowed");

        for bad in [json!("0.2"), json!(15), json!("wide")] {
            let mut d = doc.clone();
            d["move_pct"] = bad;
            assert_eq!(check(&d).unwrap_err(), ["`move_pct`: must be a number from 0.5 to 10"]);
        }
        let mut d = doc.clone();
        d["move_alerts"] = json!("sometimes");
        assert_eq!(check(&d).unwrap_err(), ["`move_alerts`: must be true or false"]);

        let saved = serde_json::to_value(check(&doc).unwrap().config).unwrap();
        assert_eq!(saved["move_pct"], json!("1"));
        let mut earlier = saved.clone();
        earlier.as_object_mut().unwrap().remove("move_alerts");
        earlier.as_object_mut().unwrap().remove("move_pct");
        let c = serde_json::from_value::<Config>(earlier).unwrap();
        assert!(c.move_alerts && c.move_pct == MOVE_DEFAULT, "a config.json without them");
    }

    #[test]
    fn the_market_update_is_a_switch_and_a_watchlist_written_here_is_ignored() {
        let doc = valid();
        let c = check(&doc).unwrap().config;
        assert!(c.market_update, "absent: on");

        // An older galata-desk still writes its watchlist: accepted, ignored,
        // and not in what is read back.
        let mut listed = doc.clone();
        listed["market_update"] = json!(false);
        listed["watchlist"] = json!(["BTC", "xyz:NVDA"]);
        let c = check(&listed).unwrap().config;
        assert!(!c.market_update);
        let read = serde_json::to_value(&c).unwrap();
        assert!(read.get("watchlist").is_none(), "{read}");

        let mut bad = doc.clone();
        bad["market_update"] = json!("hourly");
        assert_eq!(check(&bad).unwrap_err(), ["`market_update`: must be true or false"]);

        // A config.json saved with a watchlist, by an earlier watcher.
        let mut earlier = serde_json::to_value(check(&doc).unwrap().config).unwrap();
        earlier.as_object_mut().unwrap().remove("market_update");
        earlier["watchlist"] = json!(["BTC"]);
        let read = serde_json::from_value::<Config>(earlier).unwrap();
        assert!(read.market_update);
    }

    #[test]
    fn a_markets_class_is_one_the_update_knows() {
        let doc = valid();
        assert!(check(&doc).unwrap().config.market_classes.is_empty(), "absent: the built-in classes");
        let read = serde_json::to_value(check(&doc).unwrap().config).unwrap();
        assert!(read.get("market_classes").is_none(), "{read}");

        let mut set = doc.clone();
        set["market_classes"] = json!({"xyz:TLT": "Rates", "xyz:ANT": "Other"});
        let c = check(&set).unwrap().config;
        assert_eq!(c.market_classes.get("xyz:TLT").map(String::as_str), Some("Rates"));
        let again = serde_json::from_value::<Config>(serde_json::to_value(&c).unwrap()).unwrap();
        assert_eq!(again.market_classes, c.market_classes, "saved and read back");

        for (bad, problem) in [
            (json!({"xyz:TLT": "Bonds"}), "`market_classes.xyz:TLT`: must be one of"),
            (json!({"xyz:TLT": 3}), "`market_classes.xyz:TLT`: must be one of"),
            (json!({" ": "Rates"}), "`market_classes`: a market must be named"),
            (json!(["xyz:TLT"]), "`market_classes`: must be an object"),
        ] {
            let mut d = doc.clone();
            d["market_classes"] = bad;
            let problems = check(&d).unwrap_err();
            assert!(problems.len() == 1 && problems[0].starts_with(problem), "{problems:?}");
        }
    }

    #[test]
    fn a_config_json_saved_by_an_earlier_watcher_still_reads() {
        let mut saved = serde_json::to_value(check(&valid()).unwrap().config).unwrap();
        saved["stop_alerts"] = json!({});
        assert!(serde_json::from_value::<Config>(saved.clone()).unwrap().stop_alerts);
        saved["stop_alerts"] = json!({"SOL": false});
        assert!(!serde_json::from_value::<Config>(saved).unwrap().stop_alerts);
    }

    #[test]
    fn a_distance_of_80_percent_is_refused_naming_the_distance() {
        let mut doc = valid();
        doc["near_liquidation_pct"] = json!(80);
        let problems = check(&doc).unwrap_err();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("`near_liquidation_pct`"));
    }

    #[test]
    fn the_distance_range_is_inclusive() {
        for ok in ["2", "50"] {
            let mut doc = valid();
            doc["near_liquidation_pct"] = json!(ok);
            assert!(check(&doc).is_ok(), "{ok}");
        }
        for bad in ["1.99", "50.01", "-5"] {
            let mut doc = valid();
            doc["near_liquidation_pct"] = json!(bad);
            assert!(check(&doc).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_field_that_would_switch_off_liquidation_alerts_is_named() {
        let mut doc = valid();
        doc["liquidation_alerts"] = json!(false);
        let problems = check(&doc).unwrap_err();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("`liquidation_alerts`"));
        assert!(problems[0].contains("cannot be switched off"));
    }

    #[test]
    fn every_problem_is_named_at_once() {
        let doc = json!({
            "accounts": [{"venue": "hyperliquid"}],
            "levels": [{"price": "-1", "direction": "sideways"}],
            "digest": {"time": "7am", "zone": "Mars/Base"}
        });
        let problems = check(&doc).unwrap_err();
        for field in [
            "`accounts[0].alias`",
            "`telegram_chat`",
            "`levels[0].market`",
            "`levels[0].price`",
            "`levels[0].direction`",
            "`digest.time`",
            "`digest.zone`",
        ] {
            assert!(problems.iter().any(|p| p.starts_with(field)), "{field} in {problems:?}");
        }
    }

    #[test]
    fn a_level_without_an_id_gets_one_from_what_it_is() {
        let mut doc = valid();
        doc["levels"] = json!([{"market": "BTC", "price": "58000.0", "direction": "below"}]);
        let c = check(&doc).unwrap().config;
        assert_eq!(c.levels[0].id, "BTC-below-58000");
    }

    #[test]
    fn two_levels_with_one_id_are_refused() {
        let mut doc = valid();
        doc["levels"] = json!([
            {"id": "a", "market": "BTC", "price": "1", "direction": "below"},
            {"id": "a", "market": "ETH", "price": "1", "direction": "above"}
        ]);
        let problems = check(&doc).unwrap_err();
        assert!(problems[0].contains("used twice"));
    }

    #[test]
    fn a_stated_level_state_is_kept_for_the_api() {
        let mut doc = valid();
        doc["levels"][0]["state"] = json!("armed");
        let checked = check(&doc).unwrap();
        assert_eq!(checked.stated["btc-58k"], StatedLevel::Armed);
    }

    #[test]
    fn a_saved_configuration_reads_back_the_same() {
        let c = check(&valid()).unwrap().config;
        let again: Config = serde_json::from_value(serde_json::to_value(&c).unwrap()).unwrap();
        assert_eq!(c, again);
        assert_eq!(check(&serde_json::to_value(&c).unwrap()).unwrap().config, c);
    }
}
