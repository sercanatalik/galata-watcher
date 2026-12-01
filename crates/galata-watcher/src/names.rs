//! Market names short enough for a phone (`pnl-summary`, "Market names are
//! compact"; `redesign-pnl-summary-message`, design D4).
//!
//! A Derive perpetual (`ETH-PERP`) reads as its underlying, an option
//! (`ETH-20270319-2400-P`) as underlying, strike and type (`ETH 2400P`).
//! An option's expiry is added only where the names shown together would
//! otherwise read alike: as the day of the month (`ETH 2400P 19`), or as day
//! and month (`ETH 2400P 19Mar`) where those days coincide too. Names are
//! worked out over every market a message shows at once, so one option
//! reads the same in each of its sections. A Hyperliquid spot pair, which
//! the venue names by index (`@107`), reads as its base and ` sp` where it is
//! quoted in USDC (`HYPE sp`), else as base and quote (`PURR/HYPE`), from
//! galata-markets' spot pairs (`summary-algo-windows-usd-trades`). Anything
//! else is left as written.

use std::collections::{BTreeSet, HashMap};

use rust_decimal::Decimal;

use crate::client::{AccountRef, Listed};

/// **How a message names an account** (`show-venue-account-labels`): by the
/// name its venue gives it, such as a Derive subaccount's label, and by its
/// alias where it has none. A name two accounts share, or one that is another
/// account's alias, names neither: each is named by its alias, so no message
/// names two accounts alike. The alias stays every key; this is words only.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Display {
    by: HashMap<AccountRef, String>,
}

impl Display {
    /// From galata-markets' account listing.
    pub fn from_listing(listed: &[Listed]) -> Self {
        let named: Vec<(AccountRef, String)> = listed
            .iter()
            .filter_map(|l| {
                let name = l.name.as_deref()?.trim();
                (!name.is_empty()).then(|| (l.account(), name.to_string()))
            })
            .collect();
        let aliases: BTreeSet<&str> = listed.iter().map(|l| l.alias.as_str()).collect();
        let by = named
            .iter()
            .filter(|(account, name)| {
                let shared = named.iter().filter(|(_, other)| other == name).count() > 1;
                let anothers_alias = aliases.contains(name.as_str()) && account.alias != *name;
                !shared && !anothers_alias
            })
            .cloned()
            .collect();
        Display { by }
    }

    /// The words an account is named by.
    pub fn of<'a>(&'a self, account: &'a AccountRef) -> &'a str {
        self.by.get(account).map_or(account.alias.as_str(), String::as_str)
    }
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// An option in Derive's form.
struct Opt<'a> {
    underlying: &'a str,
    /// `YYYYMMDD`.
    expiry: &'a str,
    strike: &'a str,
    kind: &'a str,
}

/// The underlying of a Derive option named as the venue names it
/// (`ETH-20270129-1600-P` is `ETH`); `None` for anything that is not an
/// option, a perpetual included.
pub fn option_underlying(market: &str) -> Option<&str> {
    Opt::parse(market).map(|o| o.underlying)
}

impl Opt<'_> {
    fn parse(market: &str) -> Option<Opt<'_>> {
        let mut parts = market.split('-');
        let (underlying, expiry, strike, kind) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let ok = parts.next().is_none()
            && !underlying.is_empty()
            && expiry.len() == 8
            && expiry.bytes().all(|b| b.is_ascii_digit())
            && !strike.is_empty()
            && strike.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && (kind == "C" || kind == "P");
        ok.then_some(Opt { underlying, expiry, strike, kind })
    }

    fn base(&self) -> String {
        format!("{} {}{}", self.underlying, self.strike, self.kind)
    }

    fn day(&self) -> &str {
        self.expiry[6..].trim_start_matches('0')
    }

    fn day_month(&self) -> String {
        let month: usize = self.expiry[4..6].parse().unwrap_or(1);
        format!("{}{}", self.day(), MONTHS.get(month.wrapping_sub(1)).unwrap_or(&"?"))
    }
}

/// One spot pair as galata-markets states it (`GET /v1/spot-pairs/{venue}`).
#[derive(Debug, Clone, PartialEq)]
pub struct SpotPair {
    pub base: String,
    pub quote: String,
    /// Its mark, where the venue stated one.
    pub mark: Option<Decimal>,
    /// When the listing it is from was read.
    pub read_ms: u64,
}

/// A venue's spot pairs by the venue's name for each (`@107`).
pub type SpotPairs = HashMap<String, SpotPair>;

impl SpotPair {
    /// Its name in a message: `HYPE sp`, `PURR/HYPE`.
    pub fn name(&self) -> String {
        if self.quote == "USDC" { format!("{} sp", self.base) } else { format!("{}/{}", self.base, self.quote) }
    }
}

/// Whether a market is named as a Hyperliquid spot pair is by index.
pub fn is_spot_index(market: &str) -> bool {
    market.starts_with('@')
}

/// Each market's display name, for every market given.
pub fn names<'a>(markets: impl IntoIterator<Item = &'a str>) -> HashMap<String, String> {
    names_with(markets, &SpotPairs::new())
}

/// [`names`], naming each spot pair `spot` names; one it does not keeps the
/// venue's name.
pub fn names_with<'a>(markets: impl IntoIterator<Item = &'a str>, spot: &SpotPairs) -> HashMap<String, String> {
    let markets: BTreeSet<&str> = markets.into_iter().collect();
    let opts: Vec<(&str, Opt)> = markets.iter().filter_map(|m| Some((*m, Opt::parse(m)?))).collect();
    // The expiries shown of each underlying, strike and type.
    let mut expiries: HashMap<String, BTreeSet<&str>> = HashMap::new();
    for (_, o) in &opts {
        expiries.entry(o.base()).or_default().insert(o.expiry);
    }
    let mut out: HashMap<String, String> =
        markets.iter().map(|m| (m.to_string(), spot.get(*m).map_or_else(|| short(m), SpotPair::name))).collect();
    for (m, o) in &opts {
        let same = &expiries[&o.base()];
        let name = if same.len() < 2 {
            o.base()
        } else {
            let days: BTreeSet<&str> = same.iter().map(|e| &e[6..]).collect();
            if days.len() == same.len() { format!("{} {}", o.base(), o.day()) } else { format!("{} {}", o.base(), o.day_month()) }
        };
        out.insert(m.to_string(), name);
    }
    out
}

/// A market not an option: a perpetual as its underlying, else as written.
fn short(market: &str) -> String {
    market.strip_suffix("-PERP").filter(|u| !u.is_empty()).unwrap_or(market).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(base: &str, quote: &str) -> SpotPair {
        SpotPair { base: base.into(), quote: quote.into(), mark: None, read_ms: 0 }
    }

    #[test]
    fn a_spot_pair_is_named_by_its_base_and_a_pair_not_known_keeps_the_venues_name() {
        let spot: SpotPairs = [("@107".to_string(), pair("HYPE", "USDC")), ("@9".to_string(), pair("PURR", "HYPE"))].into_iter().collect();
        let n = names_with(["@107", "@9", "@5", "BTC"], &spot);
        assert_eq!(n["@107"], "HYPE sp");
        assert_eq!(n["@9"], "PURR/HYPE");
        assert_eq!(n["@5"], "@5", "not in galata-markets' pairs");
        assert_eq!(n["BTC"], "BTC");
        assert_eq!(names(["@107"])["@107"], "@107", "spot pairs that cannot be read");
        assert!(is_spot_index("@107") && !is_spot_index("xyz:GOLD"));
    }

    fn listed(venue: &str, alias: &str, name: Option<&str>) -> Listed {
        Listed { venue: venue.into(), alias: alias.into(), name: name.map(str::to_string), kinds: Default::default() }
    }

    #[test]
    fn an_account_is_named_by_its_label_and_by_its_alias_without_one() {
        let d = Display::from_listing(&[
            listed("derive-xyz", "owner_s3", Some("hedge book")),
            listed("derive-xyz", "owner_s1", Some("  ")),
            listed("hyperliquid", "main", None),
        ]);
        assert_eq!(d.of(&AccountRef::new("derive-xyz", "owner_s3")), "hedge book");
        assert_eq!(d.of(&AccountRef::new("derive-xyz", "owner_s1")), "owner_s1", "a blank label is none");
        assert_eq!(d.of(&AccountRef::new("hyperliquid", "main")), "main");
        assert_eq!(d.of(&AccountRef::new("derive-xyz", "owner_s9")), "owner_s9", "not listed: its alias");
        assert_eq!(Display::default().of(&AccountRef::new("derive-xyz", "owner_s3")), "owner_s3", "no names known");
    }

    #[test]
    fn two_accounts_with_one_label_are_each_named_by_alias() {
        let d = Display::from_listing(&[
            listed("derive-xyz", "owner_s1", Some("main")),
            listed("derive-xyz", "owner_s3", Some("book")),
            listed("derive-xyz", "owner_s2", Some("book")),
            listed("hyperliquid", "main", None),
        ]);
        assert_eq!(d.of(&AccountRef::new("derive-xyz", "owner_s3")), "owner_s3");
        assert_eq!(d.of(&AccountRef::new("derive-xyz", "owner_s2")), "owner_s2");
        assert_eq!(d.of(&AccountRef::new("derive-xyz", "owner_s1")), "owner_s1", "another account's alias names neither");
    }

    #[test]
    fn a_listing_without_names_parses_and_names_by_alias() {
        let old: crate::client::Accounts =
            serde_json::from_str(r#"{"accounts": [{"venue": "derive-xyz", "alias": "owner_s3", "kinds": {}}]}"#).unwrap();
        assert_eq!(old.accounts[0].name, None);
        let d = Display::from_listing(&old.accounts);
        assert_eq!(d.of(&AccountRef::new("derive-xyz", "owner_s3")), "owner_s3");
        let new: crate::client::Accounts =
            serde_json::from_str(r#"{"accounts": [{"venue": "derive-xyz", "alias": "owner_s3", "name": "hedge book", "kinds": {}}]}"#).unwrap();
        assert_eq!(Display::from_listing(&new.accounts).of(&AccountRef::new("derive-xyz", "owner_s3")), "hedge book");
    }

    #[test]
    fn an_options_underlying_is_read_from_its_name() {
        assert_eq!(option_underlying("ETH-20270129-1600-P"), Some("ETH"));
        assert_eq!(option_underlying("BTC-20270319-90000-C"), Some("BTC"));
        for linear in ["ETH-PERP", "HYPE", "xyz:CL"] {
            assert_eq!(option_underlying(linear), None, "{linear}");
        }
    }

    fn named(markets: &[&str]) -> Vec<String> {
        let n = names(markets.iter().copied());
        markets.iter().map(|m| n[*m].clone()).collect()
    }

    #[test]
    fn a_perpetual_is_its_underlying() {
        assert_eq!(named(&["ETH-PERP", "HYPE", "xyz:GOLD"]), ["ETH", "HYPE", "xyz:GOLD"]);
    }

    #[test]
    fn one_expiry_reads_without_it() {
        assert_eq!(named(&["ETH-20270319-2400-P", "ETH-20270319-2800-C"]), ["ETH 2400P", "ETH 2800C"]);
    }

    #[test]
    fn two_expiries_of_one_strike_read_with_their_day() {
        assert_eq!(named(&["ETH-20270319-2400-P", "ETH-20270226-2400-P", "ETH-20270226-2400-C"]), ["ETH 2400P 19", "ETH 2400P 26", "ETH 2400C"]);
    }

    #[test]
    fn expiries_on_the_same_day_of_the_month_read_with_their_month() {
        assert_eq!(named(&["ETH-20270319-2400-P", "ETH-20270619-2400-P"]), ["ETH 2400P 19Mar", "ETH 2400P 19Jun"]);
    }

    #[test]
    fn a_day_reads_without_its_leading_zero() {
        assert_eq!(named(&["BTC-20270105-90000-C", "BTC-20270226-90000-C"]), ["BTC 90000C 5", "BTC 90000C 26"]);
    }

    #[test]
    fn a_name_not_in_derives_form_is_left_as_written() {
        assert_eq!(named(&["ETH-2027-2400-P", "A-B", "-PERP"]), ["ETH-2027-2400-P", "A-B", "-PERP"]);
    }
}
