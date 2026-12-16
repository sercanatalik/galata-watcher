//! A local stand-in for galata-markets, for the scheduled modes' tests: the
//! routes they ask, answered from what a test puts in it, behind the token.
//! Shared by path with `galata-watcher-poll`'s tests.
//!
//! | Route | Answers |
//! |---|---|
//! | `GET /v1/accounts` | [`Held::accounts`] |
//! | `GET /v1/accounts/{venue}/{alias}/now` | each kind's rows in [`Held::now`], 404 for an account it holds nothing of |
//! | `GET /v1/accounts/{venue}/{alias}/{kind}` | [`Held::history`]'s rows inside `[from, to)` |
//! | `GET /v1/prices` | [`Held::prices`], each ticker asked; the others `absent` |
//! | `GET /v1/candles?format=json` | [`Held::candles`]' bars inside `[from, to)` |
//! | `GET /v1/algos` | [`Held::algos`], 404 when `None` |
//! | `GET /v1/spot-pairs/{venue}` | [`Held::spot_pairs`]' answer for the venue, else 404 |
//! | `GET /v1/strategies/{venue}/{alias}?period` | [`Held::strategies`]' answer for the period (`all` when none is asked); 400 for a period the account is not held for; else 404 |
//! | `GET /v1/strategies/{venue}/{alias}/{strategy}` | [`Held::instruments`]' answer, else one with no instruments |
//! | `GET /v1/strategies/{venue}/{alias}/{strategy}/fills` | [`Held::strategy_fills`]' rows inside `[from, to)` |
//!
//! A history answer begins at the range asked or, for an account with a
//! [`Held::reset`], at its reset where that is later, as a paper account's
//! does. A request whose path starts with one of [`Held::refused`] is 500.
//! While [`Held::down`], every route is 503. Every request is logged, path
//! and query, in [`Held::asked`].

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, Query, Request};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use serde_json::{Value, json};

pub const TOKEN: &str = "watcher-markets-token";

#[derive(Default)]
pub struct Held {
    /// `(venue, alias)`.
    pub accounts: Vec<(String, String)>,
    /// `venue/alias` → the name galata-markets serves for it.
    pub names: BTreeMap<String, String>,
    /// `venue/alias` → kind → rows.
    pub now: BTreeMap<String, BTreeMap<String, Vec<Value>>>,
    /// `venue/alias/kind` → rows, each with `at_micros`.
    pub history: BTreeMap<String, Vec<Value>>,
    /// ticker → `{price, mark?, high?, low?}`, as `/v1/prices` gives each.
    pub prices: BTreeMap<String, Value>,
    /// ticker → bars, each with `start_micros`, `close` and, but for a
    /// minute bar, `period`.
    pub candles: BTreeMap<String, Vec<Value>>,
    /// The shared watchlist's rows, as `/v1/watchlist` gives them.
    pub watchlist: Vec<Value>,
    /// `/v1/risk`'s answer; `None` answers 404, as galata-markets does
    /// before galata-risk has measured.
    pub risk: Option<Value>,
    /// The algo registry's rows, as `/v1/algos` gives them.
    pub algos: Option<Vec<Value>>,
    /// `venue/alias` → its last reset, micros.
    pub reset: BTreeMap<String, i64>,
    /// venue → `/v1/spot-pairs/{venue}`'s answer.
    pub spot_pairs: BTreeMap<String, Value>,
    /// `venue/alias` → period (`3h`, `6h`, `24h`, `30d`, `all`) → the drill-down's
    /// strategies, as `/v1/strategies/{venue}/{alias}` gives them.
    pub strategies: BTreeMap<String, BTreeMap<String, Vec<Value>>>,
    /// `venue/alias/strategy` → its instruments.
    pub instruments: BTreeMap<String, Vec<Value>>,
    /// `venue/alias/strategy` → its fills, each with `at_micros`.
    pub strategy_fills: BTreeMap<String, Vec<Value>>,
    /// Path prefixes answered 500.
    pub refused: Vec<String>,
    /// How long each `/v1/candles` answer is held back, in ms, so a test can
    /// see whether reads overlap.
    pub candle_delay_ms: u64,
    /// `/v1/candles` reads being answered now, and the most at once.
    pub candles_in_flight: usize,
    pub candles_most_at_once: usize,
    pub down: bool,
    pub asked: Vec<String>,
}

pub type Shared = Arc<Mutex<Held>>;

/// A decimal and its time, as `/v1/prices` gives one.
pub fn seen(value: &str, at_ms: u64) -> Value {
    json!({"value": value, "at_micros": at_ms * 1_000})
}

/// A row in the projection's columns of `kind` for `venue/alias`.
pub fn row(venue: &str, alias: &str, at_ms: u64, fields: Value) -> Value {
    let mut r = json!({"venue": venue, "account": alias, "dex": null, "ticker": null, "at_micros": at_ms * 1_000, "recv_micros": at_ms * 1_000});
    for (k, v) in fields.as_object().unwrap() {
        r[k] = v.clone();
    }
    r
}

impl Held {
    pub fn account(&mut self, venue: &str, alias: &str) {
        self.accounts.push((venue.into(), alias.into()));
    }

    pub fn set_now(&mut self, venue: &str, alias: &str, kind: &str, rows: Vec<Value>) {
        self.now.entry(format!("{venue}/{alias}")).or_default().insert(kind.into(), rows);
    }

    pub fn add_history(&mut self, venue: &str, alias: &str, kind: &str, rows: Vec<Value>) {
        self.history.entry(format!("{venue}/{alias}/{kind}")).or_default().extend(rows);
    }

    /// The shared watchlist: Hyperliquid perpetuals by the watcher's names,
    /// `BTC` or `xyz:NVDA`.
    pub fn watch(&mut self, markets: &[&str]) {
        self.watchlist = markets
            .iter()
            .map(|m| {
                let (dex, ticker) = m.split_once(':').map_or((None, *m), |(d, t)| (Some(d), t));
                json!({"venue": "hyperliquid", "dex": dex, "ticker": ticker, "kind": "perpetual", "pinned": false})
            })
            .collect();
    }

    /// How many requests went to a path starting `prefix`.
    pub fn asked_of(&self, prefix: &str) -> usize {
        self.asked.iter().filter(|a| a.starts_with(prefix)).count()
    }
}

fn q(query: &[(String, String)], name: &str) -> Option<String> {
    query.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

fn inside(row: &Value, field: &str, query: &[(String, String)]) -> bool {
    let at = row[field].as_i64().unwrap_or(0);
    let from: i64 = q(query, "from").and_then(|v| v.parse().ok()).unwrap_or(i64::MIN);
    let to: i64 = q(query, "to").and_then(|v| v.parse().ok()).unwrap_or(i64::MAX);
    from <= at && at < to
}

/// Serve `held` on a free port; returns its address.
pub async fn serve(held: Shared) -> String {
    let log = held.clone();
    let (a, n, h, p, c) = (held.clone(), held.clone(), held.clone(), held.clone(), held.clone());
    let w = held.clone();
    let r = held.clone();
    let (al, sp) = (held.clone(), held.clone());
    let (st, si, sf) = (held.clone(), held.clone(), held.clone());
    let app = Router::new()
        .route(
            "/v1/strategies/{venue}/{alias}",
            get(move |Path((venue, alias)): Path<(String, String)>, Query(query): Query<Vec<(String, String)>>| {
                let held = st.clone();
                async move {
                    let period = q(&query, "period").unwrap_or_else(|| "all".into());
                    let periods = held.lock().unwrap().strategies.get(&format!("{venue}/{alias}")).cloned();
                    match periods.as_ref().map(|p| p.get(&period).cloned()) {
                        Some(Some(strategies)) => axum::Json(json!({"venue": venue, "alias": alias, "period": period, "strategies": strategies})).into_response(),
                        // A period the account is not held for: one this
                        // galata-markets does not offer.
                        Some(None) => (StatusCode::BAD_REQUEST, format!("{period:?} is not a period\n")).into_response(),
                        None => (StatusCode::NOT_FOUND, format!("no account {venue}/{alias} is held\n")).into_response(),
                    }
                }
            }),
        )
        .route(
            "/v1/strategies/{venue}/{alias}/{strategy}",
            get(move |Path((venue, alias, strategy)): Path<(String, String, String)>| {
                let held = si.clone();
                async move {
                    let instruments = held.lock().unwrap().instruments.get(&format!("{venue}/{alias}/{strategy}")).cloned().unwrap_or_default();
                    axum::Json(json!({"venue": venue, "alias": alias, "strategy": strategy, "instruments": instruments}))
                }
            }),
        )
        .route(
            "/v1/strategies/{venue}/{alias}/{strategy}/fills",
            get(move |Path((venue, alias, strategy)): Path<(String, String, String)>, Query(query): Query<Vec<(String, String)>>| {
                let held = sf.clone();
                async move {
                    let rows: Vec<Value> = held
                        .lock()
                        .unwrap()
                        .strategy_fills
                        .get(&format!("{venue}/{alias}/{strategy}"))
                        .map(|rows| rows.iter().filter(|r| inside(r, "at_micros", &query)).cloned().collect())
                        .unwrap_or_default();
                    axum::Json(json!({"venue": venue, "alias": alias, "strategy": strategy, "rows": rows}))
                }
            }),
        )
        .route(
            "/v1/algos",
            get(move || {
                let held = al.clone();
                async move {
                    match held.lock().unwrap().algos.clone() {
                        Some(algos) => axum::Json(json!({"algos": algos})).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        )
        .route(
            "/v1/spot-pairs/{venue}",
            get(move |Path(venue): Path<String>| {
                let held = sp.clone();
                async move {
                    match held.lock().unwrap().spot_pairs.get(&venue).cloned() {
                        Some(answer) => axum::Json(answer).into_response(),
                        None => (StatusCode::NOT_FOUND, format!("no spot listing for {venue}\n")).into_response(),
                    }
                }
            }),
        )
        .route(
            "/v1/risk",
            get(move || {
                let held = r.clone();
                async move {
                    match held.lock().unwrap().risk.clone() {
                        Some(answer) => axum::Json(answer).into_response(),
                        None => axum::http::StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        )
        .route(
            "/v1/watchlist",
            get(move || {
                let held = w.clone();
                async move { axum::Json(json!({"entries": held.lock().unwrap().watchlist.clone()})) }
            }),
        )
        .route(
            "/v1/accounts",
            get(move || {
                let held = a.clone();
                async move {
                    let h = held.lock().unwrap();
                    let rows: Vec<Value> = h
                        .accounts
                        .iter()
                        .map(|(v, al)| json!({"venue": v, "alias": al, "name": h.names.get(&format!("{v}/{al}")), "kinds": {}}))
                        .collect();
                    axum::Json(json!({"accounts": rows, "stream_reached": true}))
                }
            }),
        )
        .route(
            "/v1/accounts/{venue}/{alias}/now",
            get(move |Path((venue, alias)): Path<(String, String)>| {
                let held = n.clone();
                async move {
                    let h = held.lock().unwrap();
                    let Some(kinds) = h.now.get(&format!("{venue}/{alias}")) else {
                        return (StatusCode::NOT_FOUND, format!("no account {venue}/{alias} is held\n")).into_response();
                    };
                    let sets: serde_json::Map<String, Value> = kinds
                        .iter()
                        .map(|(k, rows)| (k.clone(), json!({"read_micros": 1, "source": "projection", "rows": rows})))
                        .collect();
                    axum::Json(json!({"venue": venue, "alias": alias, "stream_reached": true, "kinds": sets, "absent": []})).into_response()
                }
            }),
        )
        .route(
            "/v1/accounts/{venue}/{alias}/{kind}",
            get(move |Path((venue, alias, kind)): Path<(String, String, String)>, Query(query): Query<Vec<(String, String)>>| {
                let held = h.clone();
                async move {
                    let h = held.lock().unwrap();
                    let rows: Vec<Value> = h
                        .history
                        .get(&format!("{venue}/{alias}/{kind}"))
                        .map(|rows| rows.iter().filter(|r| inside(r, "at_micros", &query)).cloned().collect())
                        .unwrap_or_default();
                    let asked: i64 = q(&query, "from").and_then(|v| v.parse().ok()).unwrap_or(0);
                    let from = h.reset.get(&format!("{venue}/{alias}")).map_or(asked, |r| asked.max(*r));
                    axum::Json(json!({"venue": venue, "alias": alias, "kind": kind, "from": from, "bound_micros": null, "position": 1, "rows": rows}))
                }
            }),
        )
        .route(
            "/v1/prices",
            get(move |Query(query): Query<Vec<(String, String)>>| {
                let held = p.clone();
                async move {
                    let h = held.lock().unwrap();
                    let tickers = q(&query, "tickers").unwrap_or_default();
                    let since = q(&query, "since");
                    let mut prices = serde_json::Map::new();
                    let mut absent = Vec::new();
                    for t in tickers.split(',').filter(|t| !t.is_empty()) {
                        match h.prices.get(t) {
                            Some(p) => {
                                let mark = p.get("mark").cloned().unwrap_or(Value::Null);
                                let mut one = json!({"price": p["price"], "mid": p["price"], "mark": mark});
                                if since.is_some() {
                                    one["high"] = p.get("high").cloned().unwrap_or(Value::Null);
                                    one["low"] = p.get("low").cloned().unwrap_or(Value::Null);
                                }
                                prices.insert(t.to_string(), one);
                            }
                            None => absent.push(t.to_string()),
                        }
                    }
                    axum::Json(json!({"venue": q(&query, "venue"), "since": since, "prices": prices, "absent": absent}))
                }
            }),
        )
        .route(
            "/v1/candles",
            get(move |Query(query): Query<Vec<(String, String)>>| {
                let held = c.clone();
                async move {
                    assert_eq!(q(&query, "format").as_deref(), Some("json"), "the watcher reads no Arrow");
                    let delay = {
                        let mut h = held.lock().unwrap();
                        h.candles_in_flight += 1;
                        h.candles_most_at_once = h.candles_most_at_once.max(h.candles_in_flight);
                        h.candle_delay_ms
                    };
                    if delay > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    }
                    let mut h = held.lock().unwrap();
                    h.candles_in_flight -= 1;
                    let ticker = q(&query, "ticker").unwrap_or_default();
                    let bars: Vec<Value> = h
                        .candles
                        .get(&ticker)
                        .map(|bars| {
                            // A bar without a `period` is a minute bar.
                            let period = q(&query, "period").unwrap_or_default();
                            bars.iter()
                                .filter(|b| b.get("period").and_then(Value::as_str).unwrap_or("1m") == period)
                                .filter(|b| inside(b, "start_micros", &query))
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    axum::Json(json!({"venue": q(&query, "venue"), "ticker": ticker, "period": q(&query, "period"), "bound": null, "unsourced": [], "bars": bars}))
                }
            }),
        )
        .layer(axum::middleware::from_fn(move |request: Request, next: axum::middleware::Next| {
            let held = log.clone();
            async move {
                let asked = format!("{}?{}", request.uri().path(), request.uri().query().unwrap_or(""));
                let (down, refused) = {
                    let mut h = held.lock().unwrap();
                    let refused = h.refused.iter().any(|p| asked.starts_with(p.as_str()));
                    h.asked.push(asked);
                    (h.down, refused)
                };
                if refused {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "refused by the test\n").into_response();
                }
                if request.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) != Some(&format!("Bearer {TOKEN}")) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                if down {
                    return (StatusCode::SERVICE_UNAVAILABLE, "the bus is not reachable\n").into_response();
                }
                next.run(request).await
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// A data folder whose configuration points at `url`, with `extra` fields,
/// and the token beside it. Returns the folder and the token file's path.
pub fn data(url: &str, extra: Value) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = json!({"telegram_chat": "1", "markets_url": url});
    for (k, v) in extra.as_object().unwrap() {
        config[k] = v.clone();
    }
    std::fs::write(dir.path().join("config.json"), config.to_string()).unwrap();
    let token = dir.path().join("markets_token");
    std::fs::write(&token, TOKEN).unwrap();
    (dir, token)
}
