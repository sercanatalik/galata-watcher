//! galata-watcher-stream against a local stand-in for galata-markets, run as
//! the lane runs it: alerts and marks on standard output, acknowledgements on
//! standard input (tasks 4.1 and 4.5).
//!
//! The stand-in keeps an account stream of numbered envelopes, serves it live
//! after `Last-Event-ID` with the connection held open, refuses a resume
//! point older than it holds with 410, and answers history from the same
//! envelopes.

use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, Request};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const TOKEN: &str = "watcher-markets-token";

#[derive(Default)]
struct Bus {
    /// `(id, envelope)`, ids rising.
    events: Vec<(u64, Value)>,
    /// The oldest id the stream still holds.
    oldest: u64,
    /// Each live connection's `Last-Event-ID`.
    asked: Vec<Option<String>>,
    /// Each history read: kind, from, to.
    history: Vec<(String, i64, i64)>,
    /// The algo registry, as `GET /v1/algos` answers it.
    algos: Vec<Value>,
}

type Shared = Arc<Mutex<Bus>>;

fn envelope(kind: &str, at_ms: i64, fields: Value) -> Value {
    json!({"address": {"Account": {"venue": "hyperliquid", "account": "acct"}}, "seq": 0,
        "at_micros": at_ms * 1000, "recv_micros": at_ms * 1000, "event": {kind: fields}})
}

/// A stop of `order` filling `size`, as its order update and its fill.
fn stop(bus: &Shared, order: &str, at_ms: i64) {
    let mut b = bus.lock().unwrap();
    let next = b.events.last().map_or(1, |(id, _)| id + 1);
    b.events.push((next, envelope("OrderUpdate", at_ms, json!({"dex": null, "market": "BTC", "side": "ask", "order_id": order,
        "order_type": "Stop Market", "is_trigger": false, "size": "0.5", "remaining": "0", "status": "filled"}))));
    b.events.push((next + 1, envelope("Fill", at_ms, json!({"dex": null, "market": "BTC", "side": "ask", "price": "61240", "size": "0.5",
        "direction": "Close Long", "order_id": order, "trade_id": format!("t-{order}")}))));
}

/// An algo's market buy on `paper/p1` filling at once, as its order update
/// and its fill (`add-algo-trade-alerts`).
fn algo_buy(bus: &Shared, order: &str, at_ms: i64) {
    let paper = |kind: &str, fields: Value| {
        json!({"address": {"Account": {"venue": "paper", "account": "p1"}}, "seq": 0,
            "at_micros": at_ms * 1000, "recv_micros": at_ms * 1000, "event": {kind: fields}})
    };
    let mut b = bus.lock().unwrap();
    let next = b.events.last().map_or(1, |(id, _)| id + 1);
    b.events.push((next, paper("OrderUpdate", json!({"dex": null, "market": "HYPE", "side": "bid", "order_id": order,
        "client_id": order, "order_type": "market", "is_trigger": false, "size": "2", "remaining": "0", "status": "filled",
        "instrument_venue": "hyperliquid"}))));
    b.events.push((next + 1, paper("Fill", json!({"dex": null, "market": "HYPE", "side": "bid", "price": "64", "size": "2",
        "start_position": "0", "order_id": order, "trade_id": format!("t-{order}"), "instrument_venue": "hyperliquid"}))));
}

/// The projection's columns for one envelope.
fn row(e: &Value) -> Value {
    let (_, body) = e["event"].as_object().unwrap().iter().next().unwrap();
    let mut r = body.clone();
    let market = r.as_object_mut().unwrap().remove("market").unwrap();
    r["ticker"] = market;
    r["venue"] = json!("hyperliquid");
    r["account"] = json!("acct");
    r["at_micros"] = e["at_micros"].clone();
    r["recv_micros"] = e["recv_micros"].clone();
    r
}

async fn serve(bus: Shared) -> String {
    let live_bus = bus.clone();
    let history_bus = bus.clone();
    let algos_bus = bus.clone();
    let app = Router::new()
        .route(
            "/v1/algos",
            get(move || {
                let bus = algos_bus.clone();
                async move { axum::Json(json!({"algos": bus.lock().unwrap().algos.clone()})) }
            }),
        )
        .route("/v1/accounts", get(|| async { axum::Json(json!({"accounts": [{"venue": "hyperliquid", "alias": "acct", "kinds": {}}], "stream_reached": true})) }))
        .route(
            "/v1/accounts/{venue}/{alias}/{kind}",
            get(move |Path((_, _, kind)): Path<(String, String, String)>, Query(q): Query<Vec<(String, i64)>>| {
                let bus = history_bus.clone();
                async move {
                    let (from, to) = (q.iter().find(|(k, _)| k == "from").unwrap().1, q.iter().find(|(k, _)| k == "to").unwrap().1);
                    let mut b = bus.lock().unwrap();
                    b.history.push((kind.clone(), from, to));
                    let variant = if kind == "fills" { "Fill" } else { "OrderUpdate" };
                    let rows: Vec<Value> = b
                        .events
                        .iter()
                        .filter(|(_, e)| e["event"].get(variant).is_some())
                        .filter(|(_, e)| (from..to).contains(&e["at_micros"].as_i64().unwrap()))
                        .map(|(_, e)| row(e))
                        .collect();
                    // The stream's position now, never before what it holds.
                    let position = b.events.last().map_or(0, |(id, _)| *id).max(b.oldest.saturating_sub(1));
                    axum::Json(json!({"kind": kind, "bound_micros": null, "position": position, "rows": rows}))
                }
            }),
        )
        .route(
            "/v1/accounts/live",
            get(move |request: Request| {
                let bus = live_bus.clone();
                async move {
                    let last = request.headers().get("last-event-id").and_then(|v| v.to_str().ok()).map(str::to_string);
                    let mut b = bus.lock().unwrap();
                    b.asked.push(last.clone());
                    let after = match last.as_deref().map(|l| l.parse::<u64>().unwrap()) {
                        Some(a) if a + 1 < b.oldest => {
                            return (StatusCode::GONE, format!("position {a} has left the account stream; the oldest it holds is {}\n", b.oldest)).into_response();
                        }
                        Some(a) => a,
                        // From now: what comes after this connection.
                        None => b.events.last().map_or(0, |(id, _)| *id),
                    };
                    drop(b);
                    let body = futures_util::stream::unfold((bus, after), |(bus, mut after)| async move {
                        loop {
                            let next = bus.lock().unwrap().events.iter().find(|(id, _)| *id > after).cloned();
                            match next {
                                Some((id, e)) => {
                                    after = id;
                                    return Some((Ok::<_, std::convert::Infallible>(format!("id: {id}\ndata: {e}\n\n")), (bus, after)));
                                }
                                None => tokio::time::sleep(Duration::from_millis(20)).await,
                            }
                        }
                    });
                    ([(header::CONTENT_TYPE, "text/event-stream")], Body::from_stream(body)).into_response()
                }
            }),
        )
        .layer(axum::middleware::from_fn(|request: Request, next: axum::middleware::Next| async move {
            if request.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) != Some(&format!("Bearer {TOKEN}")) {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            next.run(request).await
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

struct Watcher {
    child: Child,
    stdin: ChildStdin,
    stdout: tokio::io::Lines<BufReader<ChildStdout>>,
}

impl Watcher {
    fn start(dir: &std::path::Path) -> Watcher {
        let mut child = Command::new(env!("CARGO_BIN_EXE_galata-watcher-stream"))
            .args(["--data", dir.to_str().unwrap(), "--markets-token-file", dir.join("markets_token").to_str().unwrap()])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        Watcher { child, stdin, stdout }
    }

    /// Lines until `want` alerts have been read, acknowledging each mark when
    /// `ack`. Returns the alerts' ids and the last mark read.
    async fn alerts(&mut self, want: usize, ack: bool) -> (Vec<Value>, u64) {
        let mut alerts = Vec::new();
        let mut last_mark = 0;
        let read = async {
            while alerts.len() < want || last_mark == 0 {
                let line = self.stdout.next_line().await.unwrap().expect("the stream ended");
                let v: Value = serde_json::from_str(&line).unwrap();
                if let Some(a) = v.get("alert") {
                    alerts.push(a.clone());
                    last_mark = 0;
                } else if let Some(m) = v["mark"].as_u64() {
                    last_mark = m;
                    if ack {
                        self.stdin.write_all(format!("{m}\n").as_bytes()).await.unwrap();
                    }
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(15), read).await.expect("the alerts in time");
        (alerts, last_mark)
    }

    async fn kill(mut self) {
        self.child.kill().await.unwrap();
    }
}

fn ids(alerts: &[Value]) -> Vec<String> {
    alerts.iter().map(|a| a["id"].as_str().unwrap().to_string()).collect()
}

fn data(url: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.json"), json!({"version": 1, "telegram_chat": "1", "markets_url": url}).to_string()).unwrap();
    std::fs::write(dir.path().join("markets_token"), TOKEN).unwrap();
    dir
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

fn saved_last_id(dir: &std::path::Path) -> Option<u64> {
    let s: Value = serde_json::from_slice(&std::fs::read(dir.join("stream.json")).ok()?).ok()?;
    s["last_id"].as_u64()
}

#[tokio::test]
async fn a_restart_neither_misses_nor_repeats_an_event() {
    let bus: Shared = Arc::default();
    let url = serve(bus.clone()).await;
    let dir = data(&url);

    // A first start follows from now.
    let mut w = Watcher::start(dir.path());
    w.alerts(0, true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    stop(&bus, "o1", now_ms());
    let (first, _) = w.alerts(1, true).await;
    assert_eq!(ids(&first), ["sl-hyperliquid-acct-o1"]);
    assert_eq!(first[0]["text"], json!("BTC stop-loss filled on acct: sold 0.5 at 61,240"));
    assert_eq!(first[0]["topic"], json!("risk"), "a stop-loss is routed to the risk topic");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(saved_last_id(dir.path()), Some(2), "saved once acknowledged");
    w.kill().await;

    // Down while a stop fills: on start it is alerted, once.
    stop(&bus, "o2", now_ms());
    let mut w = Watcher::start(dir.path());
    let (second, _) = w.alerts(1, true).await;
    assert_eq!(ids(&second), ["sl-hyperliquid-acct-o2"], "o1 not again, o2 not missed");
    // And a live one after it.
    stop(&bus, "o3", now_ms());
    let (third, _) = w.alerts(1, true).await;
    assert_eq!(ids(&third), ["sl-hyperliquid-acct-o3"]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    w.kill().await;
    assert_eq!(saved_last_id(dir.path()), Some(6));

    // Each alert sent is in the alert history, once.
    let history: Vec<String> = std::fs::read_to_string(dir.path().join("alerts.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(history, ["sl-hyperliquid-acct-o1", "sl-hyperliquid-acct-o2", "sl-hyperliquid-acct-o3"]);

    let asked = bus.lock().unwrap().asked.clone();
    // A first start reads history from its own time, and follows on from
    // the position history read to: nothing between the two is lost.
    assert_eq!(asked.first(), Some(&Some("0".to_string())), "{asked:?}");
    assert!(asked[1..].iter().all(|a| a.as_deref().is_some_and(|id| id.parse::<u64>().unwrap() >= 2)), "{asked:?}");
}

#[tokio::test]
async fn an_alert_printed_but_not_acknowledged_is_printed_again_with_its_id() {
    let bus: Shared = Arc::default();
    let url = serve(bus.clone()).await;
    let dir = data(&url);
    let mut w = Watcher::start(dir.path());
    w.alerts(0, true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    stop(&bus, "o1", now_ms());
    // Printed, then the lane stops before it has emitted the alert.
    let (printed, _) = w.alerts(1, false).await;
    w.kill().await;

    let mut w = Watcher::start(dir.path());
    let (again, _) = w.alerts(1, true).await;
    assert_eq!(ids(&printed), ids(&again), "the same alert id: galata-notify sends it once");
    let history = std::fs::read_to_string(dir.path().join("alerts.jsonl")).unwrap();
    assert_eq!(history.lines().count(), 2, "recorded again under the same id, which GET /alerts shows once");
    w.kill().await;
}

#[tokio::test]
async fn after_the_stream_has_aged_the_stop_made_while_down_is_read_from_history_and_marked_late() {
    let bus: Shared = Arc::default();
    let url = serve(bus.clone()).await;
    let dir = data(&url);
    let mut w = Watcher::start(dir.path());
    w.alerts(0, true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    stop(&bus, "o1", now_ms());
    w.alerts(1, true).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    w.kill().await;

    // Down: a stop fills ten minutes ago by its own time, and the stream
    // moves on past everything the watcher handled.
    stop(&bus, "o2", now_ms() - 10 * 60 * 1000 + 6 * 60 * 1000);
    bus.lock().unwrap().oldest = 100;
    let mut w = Watcher::start(dir.path());
    let (caught, _) = w.alerts(1, true).await;
    assert_eq!(ids(&caught), ["sl-hyperliquid-acct-o2"]);
    assert_eq!(caught[0]["late"], json!(true));
    assert!(caught[0]["text"].as_str().unwrap().starts_with("[late: happened"), "{}", caught[0]["text"]);
    let read: Vec<String> = bus.lock().unwrap().history.iter().map(|(k, _, _)| k.clone()).collect();
    assert!(read.contains(&"fills".to_string()) && read.contains(&"order_updates".to_string()), "{read:?}");
    w.kill().await;
}

#[tokio::test]
async fn an_algo_trade_waits_for_the_algos_topic_and_is_then_posted_into_it() {
    let bus: Shared = Arc::default();
    bus.lock().unwrap().algos = vec![json!({"name": "a1", "alias": "p1", "strategy": "s1", "enabled": true,
        "changed_by": "operator", "changed_at": 1})];
    let url = serve(bus.clone()).await;
    let dir = data(&url);
    let mut w = Watcher::start(dir.path());
    w.alerts(0, true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    // No algos topic: the trade is recorded as unrouted and never printed;
    // a stop on the real account after it still is.
    algo_buy(&bus, "a1-r-1", now_ms());
    tokio::time::sleep(Duration::from_millis(300)).await;
    stop(&bus, "o1", now_ms());
    let (printed, _) = w.alerts(1, true).await;
    assert_eq!(ids(&printed), ["sl-hyperliquid-acct-o1"], "the algo's trade is not printed");
    let history = std::fs::read_to_string(dir.path().join("alerts.jsonl")).unwrap();
    let unrouted: Vec<Value> = history.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).filter(|a| a["unrouted"] == json!(true)).collect();
    assert_eq!(unrouted.len(), 1, "{history}");
    assert_eq!(unrouted[0]["id"], json!("algo-paper-p1-a1-r-1"));

    // The topic configured: the next trade is printed into it.
    let mut config: Value = serde_json::from_slice(&std::fs::read(dir.path().join("config.json")).unwrap()).unwrap();
    config["telegram_topics"] = json!({"algos": 77});
    std::fs::write(dir.path().join("config.json"), config.to_string()).unwrap();
    tokio::time::sleep(Duration::from_secs(11)).await;
    algo_buy(&bus, "a1-r-2", now_ms());
    let (printed, _) = w.alerts(1, true).await;
    assert_eq!(ids(&printed), ["algo-paper-p1-a1-r-2"], "the unrouted one is not sent");
    assert_eq!(printed[0]["topic"], json!("algos"));
    assert_eq!(printed[0]["text"], json!("a1 bought 2 HYPE (hyperliquid) at 64\nposition 2 HYPE"));
    w.kill().await;
}
