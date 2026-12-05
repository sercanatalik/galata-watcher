//! galata-markets, as the watcher reads it (`move-watcher-onto-markets`).
//!
//! | Asks | Answers |
//! |---|---|
//! | `GET /v1/accounts` | the accounts galata-markets serves the watcher, by venue and alias |
//! | `GET /v1/accounts/{venue}/{alias}/now` | each state kind's newest set |
//! | `GET /v1/accounts/{venue}/{alias}/{kind}?from&to` | one kind over a window |
//! | `GET /v1/accounts/live?accounts&kinds` | the account stream, resumed by `Last-Event-ID` |
//!
//! Every request carries the watcher's token. **Every row is in the
//! projection's columns** (`venue`, `account`, `dex`, `ticker`, `at_micros`,
//! `recv_micros`, then the kind's own), decimals as exact strings. The live
//! stream sends the bus's envelopes; [`envelope_rows`] puts each into the same
//! columns, so a rule reads a fill the same whichever source it came from.
//!
//! Nothing here names an address: an account is its venue and alias.

use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::StreamExt;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// One row, in the projection's columns.
pub type Row = Map<String, Value>;

/// How long one request may take. The live stream is not bound by it, only
/// its connection.
const REQUEST: Duration = Duration::from_secs(30);
/// galata-markets sends a keep-alive every 15 s; a stream silent for longer
/// than this is dead, and is opened again.
const SILENT: Duration = Duration::from_secs(45);

/// An account, as galata-markets names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AccountRef {
    pub venue: String,
    pub alias: String,
}

impl AccountRef {
    pub fn new(venue: impl Into<String>, alias: impl Into<String>) -> Self {
        Self {
            venue: venue.into(),
            alias: alias.into(),
        }
    }
    /// `venue/alias`, as the live stream's `accounts` names it.
    pub fn path(&self) -> String {
        format!("{}/{}", self.venue, self.alias)
    }
}

impl std::fmt::Display for AccountRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.venue, self.alias)
    }
}

/// One account `GET /v1/accounts` lists: the kinds held, each with its newest
/// receipt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Listed {
    pub venue: String,
    pub alias: String,
    /// What the venue calls it, such as a Derive subaccount's label
    /// (`show-venue-account-labels`): `None` where it has none, or where
    /// galata-markets predates names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub kinds: BTreeMap<String, Option<i64>>,
}

impl Listed {
    pub fn account(&self) -> AccountRef {
        AccountRef::new(&self.venue, &self.alias)
    }
}

/// One algo as galata-markets' registry states it (`GET /v1/algos`,
/// `add-algo-trade-alerts`): the account it trades on, and whether it is
/// enabled, and who last changed it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AlgoListed {
    pub name: String,
    pub alias: String,
    pub enabled: bool,
    #[serde(default)]
    pub changed_by: String,
    #[serde(default)]
    pub changed_at: i64,
    /// The account it trades on, `venue/alias`: a real account such as
    /// `hyperliquid/<alias>`, shared with other algos and the owner. `None`
    /// from a registry that predates real accounts: its paper account.
    #[serde(default)]
    pub account: Option<String>,
    /// Its number, which its orders' client ids carry on a real account
    /// (`algo-client-ids`). `None` from a registry that predates numbers.
    #[serde(default)]
    pub number: Option<u16>,
}

impl AlgoListed {
    /// The account it trades on: the registry's, else its paper account.
    pub fn account(&self) -> AccountRef {
        match self.account.as_deref().and_then(|a| a.split_once('/')) {
            Some((venue, alias)) if !venue.is_empty() && !alias.is_empty() => AccountRef::new(venue, alias),
            _ => AccountRef::new("paper", &self.alias),
        }
    }

    /// Whether it trades on its own paper account, every order its own.
    pub fn on_paper(&self) -> bool {
        self.account().venue == "paper"
    }
}

/// **The algo number a real order's client id carries** (`algo-client-ids`):
/// `0x` and 32 hex digits whose first two bytes are `ga`, then the number,
/// big-endian, never 0. Anything else is no algo's.
pub fn algo_number(client_id: &str) -> Option<u16> {
    let hex = client_id.strip_prefix("0x")?;
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if !hex[0..4].eq_ignore_ascii_case("6761") {
        return None;
    }
    u16::from_str_radix(&hex[4..8], 16).ok().filter(|n| *n != 0)
}

/// `GET /v1/spot-pairs/{venue}`.
#[derive(Debug, Deserialize)]
struct SpotAnswer {
    read_at_micros: i64,
    pairs: Vec<SpotPairRow>,
}

#[derive(Debug, Deserialize)]
struct SpotPairRow {
    name: String,
    base: String,
    quote: String,
    #[serde(default)]
    mark: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Algos {
    algos: Vec<AlgoListed>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Accounts {
    pub accounts: Vec<Listed>,
    #[serde(default)]
    pub stream_reached: bool,
}

/// One state kind's newest set.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct NowSet {
    pub read_micros: Option<i64>,
    #[serde(default)]
    pub rows: Vec<Row>,
}

/// `GET …/now`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Now {
    pub venue: String,
    pub alias: String,
    #[serde(default)]
    pub kinds: BTreeMap<String, NowSet>,
    #[serde(default)]
    pub absent: Vec<String>,
}

/// `GET …/{kind}?from&to`: the rows in time order, and the stream position
/// the answer read to, which the live stream continues after.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct History {
    pub bound_micros: Option<i64>,
    /// Where the answer begins, micros: the range asked, or a paper account's
    /// last reset where that is later (`summary-algo-windows-usd-trades`).
    #[serde(default)]
    pub from: Option<i64>,
    pub position: u64,
    pub rows: Vec<Row>,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// galata-markets did not answer.
    #[error("galata-markets could not be reached: {0}")]
    Unreachable(String),
    /// The token was refused, or the watcher is not granted account data.
    #[error("galata-markets refused the watcher's token ({0})")]
    Unauthorised(u16),
    /// A resume point the account stream no longer holds: read the rest from
    /// history.
    #[error("galata-markets no longer holds the stream from there: {0}")]
    Aged(String),
    /// Any other refusal, with galata-markets' own words.
    #[error("galata-markets answered {status}: {body}")]
    Refused { status: u16, body: String },
    /// An answer that is not what the route serves.
    #[error("galata-markets' answer did not read: {0}")]
    Shape(String),
}

impl ClientError {
    fn from_reqwest(e: reqwest::Error) -> Self {
        ClientError::Unreachable(e.without_url().to_string())
    }
}

/// galata-markets, at its address, with the watcher's token.
#[derive(Clone)]
pub struct Client {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the token.
        f.debug_struct("Client").field("base", &self.base).finish_non_exhaustive()
    }
}

impl Client {
    /// `base` is galata-markets' address, `http://<host>:8780`.
    pub fn new(base: &str, token: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.trim().to_string(),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .build()
                .expect("a client with only a timeout set builds"),
        }
    }

    /// With the token read from `token_file` (a lane secret).
    pub fn from_token_file(base: &str, token_file: &std::path::Path) -> Result<Self, String> {
        let token = std::fs::read_to_string(token_file).map_err(|e| format!("{}: {}", token_file.display(), e.kind()))?;
        if token.trim().is_empty() {
            return Err(format!("{} is empty", token_file.display()));
        }
        Ok(Self::new(base, &token))
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    async fn json<T: serde::de::DeserializeOwned>(&self, request: reqwest::RequestBuilder) -> Result<T, ClientError> {
        let response = request.timeout(REQUEST).send().await.map_err(ClientError::from_reqwest)?;
        let response = refused(response).await?;
        let bytes = response.bytes().await.map_err(ClientError::from_reqwest)?;
        serde_json::from_slice(&bytes).map_err(|e| ClientError::Shape(e.to_string()))
    }

    /// The accounts galata-markets serves the watcher.
    pub async fn accounts(&self) -> Result<Accounts, ClientError> {
        self.json(self.get("/v1/accounts")).await
    }

    /// The algos galata-markets' registry holds (`add-algo-trade-alerts`).
    pub async fn algos(&self) -> Result<Vec<AlgoListed>, ClientError> {
        let listed: Algos = self.json(self.get("/v1/algos")).await?;
        Ok(listed.algos)
    }

    /// A venue's spot pairs, by the venue's name for each
    /// (`GET /v1/spot-pairs/{venue}`, `summary-algo-windows-usd-trades`).
    /// A galata-markets that predates the route, or holds no spot listing,
    /// answers 404: the caller takes any error as no pairs.
    pub async fn spot_pairs(&self, venue: &str) -> Result<crate::names::SpotPairs, ClientError> {
        let answer: SpotAnswer = self.json(self.get(&format!("/v1/spot-pairs/{venue}"))).await?;
        let read_ms = (answer.read_at_micros.max(0) / 1_000) as u64;
        Ok(answer
            .pairs
            .into_iter()
            .map(|p| {
                let mark = p.mark.and_then(|m| m.parse().ok());
                (p.name, crate::names::SpotPair { base: p.base, quote: p.quote, mark, read_ms })
            })
            .collect())
    }

    /// Each state kind's newest set for one account.
    pub async fn now(&self, account: &AccountRef) -> Result<Now, ClientError> {
        self.json(self.get(&format!("/v1/accounts/{}/{}/now", account.venue, account.alias)))
            .await
    }

    /// One kind of one account in `[from, to)`, micros.
    pub async fn history(&self, account: &AccountRef, kind: &str, from_micros: i64, to_micros: i64) -> Result<History, ClientError> {
        self.json(
            self.get(&format!("/v1/accounts/{}/{}/{kind}", account.venue, account.alias))
                .query(&[("from", from_micros), ("to", to_micros)]),
        )
        .await
    }

    /// Any other route answering JSON: `/v1/prices`, `/v1/candles`.
    pub async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T, ClientError> {
        self.json(self.get(path).query(query)).await
    }

    /// The account stream for `accounts` and `kinds`, from after `after` (a
    /// stream position), or from now.
    pub fn live(&self, accounts: &[AccountRef], kinds: &[&str], after: Option<u64>) -> Live {
        Live {
            client: self.clone(),
            accounts: accounts.iter().map(AccountRef::path).collect::<Vec<_>>().join(","),
            kinds: kinds.join(","),
            last_id: after,
            body: None,
            pending: Vec::new(),
            frame: Frame::default(),
            reconnects: 0,
        }
    }
}

async fn refused(response: reqwest::Response) -> Result<reqwest::Response, ClientError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default().trim().to_string();
    Err(match status.as_u16() {
        401 | 403 => ClientError::Unauthorised(status.as_u16()),
        410 => ClientError::Aged(body),
        code => ClientError::Refused { status: code, body },
    })
}

/// One event of the account stream, put into the projection's columns.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveEvent {
    /// Its position in the account stream: what `Last-Event-ID` resumes after.
    pub id: u64,
    pub account: AccountRef,
    /// The kind it lands in: `fills`, `order_updates`, `positions`, …
    pub kind: String,
    /// A state set's rows, or the one row of anything else. An empty state
    /// set is no rows: the account holds none of that kind.
    pub rows: Vec<Row>,
    pub recv_micros: i64,
}

/// The kind an envelope's event lands in, by its variant's name.
fn kind_of(variant: &str) -> Option<&'static str> {
    Some(match variant {
        "Fill" => "fills",
        "OrderUpdate" => "order_updates",
        "Order" => "orders",
        "Position" => "positions",
        "Margin" => "margin",
        "MarginState" => "margin_state",
        "PositionState" => "position_state",
        "Collateral" => "collateral",
        "FundingPayment" => "funding_payments",
        "LedgerUpdate" => "ledger_updates",
        "PnlPoint" => "pnl_history",
        "Liquidation" => "liquidations",
        _ => return None,
    })
}

/// One event's fields as a row: `market` becomes `ticker`, as the projection
/// names it, and Derive's `instrument` the same.
fn event_row(fields: &Map<String, Value>, venue: &str, alias: &str, at: &Value, recv: i64) -> Row {
    let mut row = Row::new();
    row.insert("venue".into(), Value::String(venue.into()));
    row.insert("account".into(), Value::String(alias.into()));
    row.insert("at_micros".into(), at.clone());
    row.insert("recv_micros".into(), Value::from(recv));
    for (k, v) in fields {
        let k = match k.as_str() {
            "market" | "instrument" => "ticker",
            other => other,
        };
        row.insert(k.to_string(), v.clone());
    }
    row.entry("dex").or_insert(Value::Null);
    row
}

/// An envelope off the account stream, in the projection's columns. `None`
/// for an envelope that addresses no account, or an event of a kind the
/// watcher does not read.
pub fn envelope_rows(id: u64, envelope: &Value) -> Option<LiveEvent> {
    let address = envelope.get("address")?.get("Account")?;
    let venue = address.get("venue")?.as_str()?;
    let alias = address.get("account")?.as_str()?;
    let at = envelope.get("at_micros").cloned().unwrap_or(Value::Null);
    let recv = envelope.get("recv_micros")?.as_i64()?;
    let (variant, body) = envelope.get("event")?.as_object()?.iter().next()?;
    let (kind, rows) = if variant == "StateSet" {
        let kind = body.get("kind")?.as_str()?.to_string();
        let rows = body
            .get("rows")?
            .as_array()?
            .iter()
            .filter_map(|r| r.as_object()?.values().next()?.as_object().map(|f| event_row(f, venue, alias, &at, recv)))
            .collect();
        (kind, rows)
    } else {
        let kind = kind_of(variant)?.to_string();
        (kind, vec![event_row(body.as_object()?, venue, alias, &at, recv)])
    };
    Some(LiveEvent {
        id,
        account: AccountRef::new(venue, alias),
        kind,
        rows,
        recv_micros: recv,
    })
}

/// One server-sent event, as it is read.
#[derive(Debug, Default)]
struct Frame {
    id: Option<String>,
    event: Option<String>,
    data: String,
    behind: bool,
}

/// What one line of a stream ends.
enum Line {
    /// Nothing yet.
    More,
    /// A whole event.
    Event { id: Option<String>, event: Option<String>, data: String },
    /// galata-markets said this client fell behind; it ends the stream.
    Behind,
}

impl Frame {
    fn line(&mut self, line: &str) -> Line {
        if line.is_empty() {
            let taken = std::mem::take(self);
            if taken.behind {
                return Line::Behind;
            }
            if taken.data.is_empty() {
                return Line::More;
            }
            return Line::Event {
                id: taken.id,
                event: taken.event,
                data: taken.data,
            };
        }
        if let Some(comment) = line.strip_prefix(':') {
            if comment.trim_start().starts_with("behind") {
                self.behind = true;
            }
            return Line::More;
        }
        let (field, value) = line.split_once(':').map_or((line, ""), |(f, v)| (f, v.strip_prefix(' ').unwrap_or(v)));
        match field {
            "id" => self.id = Some(value.to_string()),
            "event" => self.event = Some(value.to_string()),
            "data" => {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
            }
            _ => {}
        }
        Line::More
    }
}

type Body = std::pin::Pin<Box<dyn futures_util::Stream<Item = reqwest::Result<bytes::Bytes>> + Send>>;

/// The account stream, opened again after any drop from after the last event
/// it returned, as `Last-Event-ID`.
pub struct Live {
    client: Client,
    accounts: String,
    kinds: String,
    last_id: Option<u64>,
    body: Option<Body>,
    pending: Vec<u8>,
    frame: Frame,
    reconnects: u32,
}

impl Live {
    /// The position of the last event returned.
    pub fn last_id(&self) -> Option<u64> {
        self.last_id
    }

    /// How many times the stream was opened again.
    pub fn reconnects(&self) -> u32 {
        self.reconnects
    }

    async fn open(&mut self) -> Result<(), ClientError> {
        let mut request = self
            .client
            .get("/v1/accounts/live")
            .query(&[("accounts", self.accounts.as_str()), ("kinds", self.kinds.as_str())])
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(id) = self.last_id {
            request = request.header("Last-Event-ID", id.to_string());
        }
        let response = request.send().await.map_err(ClientError::from_reqwest)?;
        let response = refused(response).await?;
        self.body = Some(Box::pin(response.bytes_stream()));
        self.pending.clear();
        self.frame = Frame::default();
        Ok(())
    }

    /// The next event of the watched accounts, opening the stream if it is
    /// not open. A drop ends the open stream and is returned as an error; the
    /// next call opens it again from after the last event returned. An aged
    /// resume point is [`ClientError::Aged`]: read history from there first.
    pub async fn next(&mut self) -> Result<LiveEvent, ClientError> {
        loop {
            if self.body.is_none() {
                if self.last_id.is_some() || self.reconnects > 0 {
                    self.reconnects += 1;
                }
                self.open().await?;
            }
            // Whole lines already read, before asking for more.
            while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
                let raw: Vec<u8> = self.pending.drain(..=end).collect();
                let line = String::from_utf8_lossy(&raw);
                let line = line.trim_end_matches(['\n', '\r']);
                match self.frame.line(line) {
                    Line::More => {}
                    Line::Behind => {
                        self.body = None;
                        return Err(ClientError::Unreachable("galata-markets said the watcher fell behind".into()));
                    }
                    Line::Event { id, event, data } => {
                        // Only the stream's own events carry envelopes.
                        if event.as_deref().is_some_and(|e| e != "message") {
                            continue;
                        }
                        let Some(id) = id.and_then(|i| i.trim().parse::<u64>().ok()) else {
                            continue;
                        };
                        self.last_id = Some(id);
                        let envelope: Value = match serde_json::from_str(&data) {
                            Ok(v) => v,
                            Err(e) => return Err(ClientError::Shape(format!("event {id}: {e}"))),
                        };
                        match envelope_rows(id, &envelope) {
                            Some(event) => return Ok(event),
                            None => continue,
                        }
                    }
                }
            }
            let body = self.body.as_mut().expect("opened above");
            match tokio::time::timeout(SILENT, body.next()).await {
                Ok(Some(Ok(chunk))) => self.pending.extend_from_slice(&chunk),
                Ok(Some(Err(e))) => {
                    self.body = None;
                    return Err(ClientError::from_reqwest(e));
                }
                Ok(None) => {
                    self.body = None;
                    return Err(ClientError::Unreachable("galata-markets closed the account stream".into()));
                }
                Err(_) => {
                    self.body = None;
                    return Err(ClientError::Unreachable(format!("the account stream was silent for {} s", SILENT.as_secs())));
                }
            }
        }
    }
}

// ---- reading a row ----------------------------------------------------------

/// A text column.
pub fn text<'a>(row: &'a Row, column: &str) -> Option<&'a str> {
    row.get(column)?.as_str()
}

/// A decimal column, from its exact string (or a number, from a test).
pub fn dec(row: &Row, column: &str) -> Option<Decimal> {
    match row.get(column)? {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    }
}

/// A whole-number column.
pub fn int(row: &Row, column: &str) -> Option<i64> {
    row.get(column)?.as_i64()
}

/// A true-or-false column.
pub fn flag(row: &Row, column: &str) -> Option<bool> {
    row.get(column)?.as_bool()
}

/// The market a row names, as the watcher shows it: `BTC`, `xyz:NVDA`,
/// `ETH-PERP`.
pub fn market(row: &Row) -> String {
    let ticker = text(row, "ticker").unwrap_or("");
    match text(row, "dex") {
        Some(dex) if !dex.is_empty() => format!("{dex}:{ticker}"),
        _ => ticker.to_string(),
    }
}

/// A row's time in milliseconds: the venue's, else its receipt.
pub fn time_ms(row: &Row) -> u64 {
    let micros = int(row, "at_micros").or_else(|| int(row, "recv_micros")).unwrap_or(0);
    (micros.max(0) / 1_000) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_fill_envelope_reads_in_the_projections_columns() {
        let e = json!({"address":{"Account":{"venue":"hyperliquid","account":"acct"}},"seq":0,"at_micros":1_000_000,"recv_micros":2_000_000,
            "event":{"Fill":{"dex":"xyz","market":"NVDA","side":"ask","price":"61240","size":"0.5","order_id":"77","trade_id":"9"}}});
        let ev = envelope_rows(5, &e).unwrap();
        assert_eq!((ev.id, ev.kind.as_str(), ev.account.path()), (5, "fills", "hyperliquid/acct".into()));
        let r = &ev.rows[0];
        assert_eq!(market(r), "xyz:NVDA");
        assert_eq!(dec(r, "price"), Some("61240".parse().unwrap()));
        assert_eq!(time_ms(r), 1_000);
        assert!(!r.contains_key("market"));
    }

    #[test]
    fn a_state_set_is_its_rows_and_an_empty_one_is_none() {
        let e = json!({"address":{"Account":{"venue":"derive-xyz","account":"purse_s3"}},"at_micros":null,"recv_micros":7,
            "event":{"StateSet":{"kind":"margin_state","rows":[{"MarginState":{"value":"10000","maintenance_margin":"1200","under_liquidation":false}}]}}});
        let ev = envelope_rows(1, &e).unwrap();
        assert_eq!(ev.kind, "margin_state");
        assert_eq!(dec(&ev.rows[0], "maintenance_margin"), Some(Decimal::from(1200)));
        assert_eq!(time_ms(&ev.rows[0]), 0, "7 µs is under a millisecond");
        let mut empty = e.clone();
        empty["event"]["StateSet"]["rows"] = json!([]);
        assert!(envelope_rows(2, &empty).unwrap().rows.is_empty());
    }

    #[test]
    fn a_market_envelope_or_an_unknown_event_is_not_an_account_event() {
        let market = json!({"address":{"Venue":{"venue":"hyperliquid","ticker":"BTC"}},"recv_micros":1,"event":{"Quote":{}}});
        assert!(envelope_rows(1, &market).is_none());
        let other = json!({"address":{"Account":{"venue":"hyperliquid","account":"acct"}},"recv_micros":1,"event":{"EventsReach":{}}});
        assert!(envelope_rows(1, &other).is_none());
    }

    #[test]
    fn a_frame_reads_ids_data_and_the_behind_comment() {
        let mut f = Frame::default();
        for l in ["id: 4", "data: {\"a\":", "data: 1}"] {
            assert!(matches!(f.line(l), Line::More));
        }
        match f.line("") {
            Line::Event { id, data, .. } => assert_eq!((id.as_deref(), data.as_str()), (Some("4"), "{\"a\":\n1}")),
            _ => panic!("an event"),
        }
        assert!(matches!(f.line(":"), Line::More), "a keep-alive");
        assert!(matches!(f.line(""), Line::More));
        f.line(": behind: this client fell behind the stream; reconnect with Last-Event-ID");
        assert!(matches!(f.line(""), Line::Behind));
    }
}
