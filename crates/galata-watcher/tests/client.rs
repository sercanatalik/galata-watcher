//! The galata-markets client against a local stand-in for galata-markets:
//! its token, each route's answer, and a live stream that drops and is
//! resumed from the last event it returned.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, Query, Request};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use galata_watcher::client::{self, AccountRef, Client, ClientError};
use serde_json::{Value, json};

const TOKEN: &str = "watcher-token";

/// What the stand-in was asked: each live connection's `Last-Event-ID` and
/// query.
#[derive(Default)]
struct Seen {
    live: Vec<(Option<String>, String)>,
    history: Vec<String>,
}

fn fill(id: u64, tid: &str) -> String {
    let e = json!({"address":{"Account":{"venue":"hyperliquid","account":"acct"}},"seq":0,"at_micros":1_000_000 * id as i64,"recv_micros":1_000_000 * id as i64 + 5,
        "event":{"Fill":{"dex":null,"market":"BTC","side":"ask","price":"61240","size":"0.5","order_id":"77","trade_id":tid}}});
    format!("id: {id}\ndata: {e}\n\n")
}

fn authorised(headers: &HeaderMap) -> bool {
    headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"))
}

async fn serve(seen: Arc<Mutex<Seen>>) -> String {
    let live_seen = seen.clone();
    let history_seen = seen.clone();
    let app = Router::new()
        .route(
            "/v1/accounts",
            get(|| async {
                axum::Json(json!({"accounts": [
                    {"venue": "derive-xyz", "alias": "purse_s3", "kinds": {"margin_state": 5}},
                    {"venue": "hyperliquid", "alias": "acct", "kinds": {"fills": 9, "positions": null}}
                ], "stream_reached": true}))
            }),
        )
        .route(
            "/v1/accounts/{venue}/{alias}/now",
            get(|Path((venue, alias)): Path<(String, String)>| async move {
                if alias != "acct" {
                    return (StatusCode::NOT_FOUND, format!("no account {venue}/{alias} is held\n")).into_response();
                }
                axum::Json(json!({"venue": venue, "alias": alias, "stream_reached": true,
                    "kinds": {"positions": {"read_micros": 7, "source": "stream", "position": 3,
                        "rows": [{"venue": "hyperliquid", "account": "acct", "dex": null, "ticker": "ETH", "size": "2", "mark": "3000", "liquidation_price": "2600"}]}},
                    "absent": ["margin"]}))
                .into_response()
            }),
        )
        .route(
            "/v1/accounts/{venue}/{alias}/{kind}",
            get(move |Path((_, _, kind)): Path<(String, String, String)>, Query(q): Query<Vec<(String, String)>>| {
                let seen = history_seen.clone();
                async move {
                    seen.lock().unwrap().history.push(format!("{kind}?{}", q.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")));
                    axum::Json(json!({"kind": kind, "bound_micros": 100, "position": 42,
                        "rows": [{"ticker": "BTC", "trade_id": "1", "price": "1.10", "at_micros": 50}]}))
                }
            }),
        )
        .route(
            "/v1/accounts/live",
            get(move |headers: HeaderMap, request: Request| {
                let seen = live_seen.clone();
                async move {
                    let last = headers.get("last-event-id").and_then(|v| v.to_str().ok()).map(str::to_string);
                    let query = request.uri().query().unwrap_or("").to_string();
                    let n = {
                        let mut s = seen.lock().unwrap();
                        s.live.push((last.clone(), query));
                        s.live.len()
                    };
                    let body = match (n, last.as_deref()) {
                        // The first connection: two events, a keep-alive and
                        // an event that is not the stream's own, then a drop.
                        (1, None) => format!("{}:\n\nevent: other\ndata: {{}}\n\n{}", fill(1, "a"), fill(2, "b")),
                        // Resumed after 2: event 3, then the "behind" comment.
                        (2, Some("2")) => format!("{}: behind: this client fell behind the stream; reconnect with Last-Event-ID\n\n", fill(3, "c")),
                        (3, Some("3")) => fill(4, "d"),
                        // A resume point the stream no longer holds.
                        (_, Some("99")) => return (StatusCode::GONE, "position 99 has left the account stream; the oldest it holds is 200\n").into_response(),
                        _ => return (StatusCode::BAD_REQUEST, "unexpected").into_response(),
                    };
                    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
                }
            }),
        )
        .layer(axum::middleware::from_fn(|request: Request, next: axum::middleware::Next| async move {
            if !authorised(request.headers()) {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            next.run(request).await
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn acct_account() -> AccountRef {
    AccountRef::new("hyperliquid", "acct")
}

#[tokio::test]
async fn the_accounts_now_and_history_answer_with_the_token() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let base = serve(seen.clone()).await;
    let c = Client::new(&format!("{base}/"), TOKEN);

    let listed = c.accounts().await.unwrap();
    let names: Vec<_> = listed.accounts.iter().map(|a| a.account().path()).collect();
    assert_eq!(names, ["derive-xyz/purse_s3", "hyperliquid/acct"]);
    assert_eq!(listed.accounts[1].kinds["positions"], None);

    let now = c.now(&acct_account()).await.unwrap();
    let pos = &now.kinds["positions"].rows[0];
    assert_eq!(client::dec(pos, "liquidation_price"), Some("2600".parse().unwrap()));
    assert_eq!(now.absent, ["margin"]);
    let missing = c.now(&AccountRef::new("hyperliquid", "nobody")).await.unwrap_err();
    assert!(matches!(missing, ClientError::Refused { status: 404, .. }), "{missing}");

    let h = c.history(&acct_account(), "fills", 10, 20).await.unwrap();
    assert_eq!((h.bound_micros, h.position), (Some(100), 42));
    assert_eq!(client::dec(&h.rows[0], "price").unwrap().to_string(), "1.10", "the decimal kept exactly");
    assert_eq!(seen.lock().unwrap().history, ["fills?from=10&to=20"]);
}

#[tokio::test]
async fn a_wrong_token_is_named_and_never_shown() {
    let base = serve(Arc::new(Mutex::new(Seen::default()))).await;
    let c = Client::new(&base, "wrong");
    assert!(matches!(c.accounts().await.unwrap_err(), ClientError::Unauthorised(401)));
    assert!(!format!("{c:?}").contains("wrong"));
}

#[tokio::test]
async fn the_live_stream_resumes_after_its_last_event_on_every_reconnection() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let base = serve(seen.clone()).await;
    let c = Client::new(&base, TOKEN);
    let mut live = c.live(&[acct_account(), AccountRef::new("derive-xyz", "purse_s3")], &["fills", "order_updates"], None);

    let mut tids = Vec::new();
    let mut drops = 0;
    while tids.len() < 4 {
        match live.next().await {
            Ok(ev) => {
                assert_eq!((ev.kind.as_str(), ev.account.path()), ("fills", "hyperliquid/acct".to_string()));
                tids.push((ev.id, client::text(&ev.rows[0], "trade_id").unwrap().to_string()));
            }
            Err(ClientError::Unreachable(_)) => drops += 1,
            Err(e) => panic!("{e}"),
        }
        assert!(drops < 5, "the stream kept dropping");
    }
    assert_eq!(tids, [(1, "a".into()), (2, "b".into()), (3, "c".into()), (4, "d".into())], "none missed, none twice");
    assert_eq!(drops, 2, "one close, one 'behind'");
    assert_eq!(live.last_id(), Some(4));
    assert_eq!(live.reconnects(), 2);

    let asked = &seen.lock().unwrap().live;
    let ids: Vec<_> = asked.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(ids, [None, Some("2".into()), Some("3".into())]);
    assert!(asked[0].1.contains("accounts=hyperliquid%2Facct%2Cderive-xyz%2Fpurse_s3"), "{}", asked[0].1);
    assert!(asked[0].1.contains("kinds=fills%2Corder_updates"), "{}", asked[0].1);
}

#[tokio::test]
async fn a_resume_point_the_stream_no_longer_holds_is_aged() {
    let base = serve(Arc::new(Mutex::new(Seen::default()))).await;
    let c = Client::new(&base, TOKEN);
    let mut live = c.live(&[acct_account()], &["fills"], Some(99));
    match live.next().await {
        Err(ClientError::Aged(why)) => assert!(why.contains("oldest it holds is 200"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn rows_from_history_and_the_stream_read_alike() {
    let streamed = client::envelope_rows(
        1,
        &serde_json::from_str::<Value>(fill(1, "a").lines().nth(1).unwrap().strip_prefix("data: ").unwrap()).unwrap(),
    )
    .unwrap();
    let historical = json!({"venue": "hyperliquid", "account": "acct", "dex": null, "ticker": "BTC", "at_micros": 1_000_000, "recv_micros": 1_000_005,
        "side": "ask", "price": "61240", "size": "0.5", "order_id": "77", "trade_id": "a"});
    let row = &streamed.rows[0];
    for column in ["venue", "account", "dex", "ticker", "at_micros", "recv_micros", "side", "price", "size", "order_id", "trade_id"] {
        assert_eq!(row.get(column), historical.get(column), "{column}");
    }
}

/// **A stream event of a kind the watcher does not know is passed over**
/// (`capture-liquidations-and-transfers`, task 7.1): galata-markets may send
/// a variant a watcher built before it has no name for, and a state set of a
/// kind it reads nothing of. Neither stops the stream, raises an alert or
/// loses the events around it.
#[tokio::test]
async fn an_event_of_a_kind_the_watcher_does_not_know_is_passed_over() {
    use galata_watcher::stream::StreamState;
    let envelope = |event: Value| json!({"address":{"Account":{"venue":"hyperliquid","account":"acct"}},"seq":0,"at_micros":2_000_000,"recv_micros":2_000_005,"event":event});
    let body = format!(
        "{}id: 2\ndata: {}\n\nid: 3\ndata: {}\n\n{}",
        fill(1, "a"),
        envelope(json!({"Unheard": {"phase": "taken", "id": "x", "positions": [{"market": "BTC", "amount": "-1"}]}})),
        envelope(json!({"StateSet": {"kind": "unheard_state", "rows": [{"Unheard": {"value": "1"}}]}})),
        fill(4, "d"),
    );
    let app = Router::new().route(
        "/v1/accounts/live",
        get(move || {
            let body = body.clone();
            async move { ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response() }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let c = Client::new(&format!("http://{addr}"), TOKEN);
    let mut live = c.live(&[acct_account()], &["fills"], None);
    let config = galata_watcher::config::check(&json!({"telegram_chat": "1"})).unwrap().config;
    let mut state = StreamState::default();
    let mut read = Vec::new();
    while live.last_id() != Some(4) {
        let event = live.next().await.expect("the stream goes on past what it does not know");
        assert!(state.handle_event(&event, &config, 2_000).is_empty());
        read.push((event.id, event.kind));
    }
    // The unknown variant is never an event; the unknown state set is one
    // the rules read nothing of.
    assert_eq!(read, [(1, "fills".to_string()), (3, "unheard_state".to_string()), (4, "fills".to_string())]);
    assert_eq!(state.last_id, Some(4));
    assert_eq!(state.fills.len(), 2, "both fills held, nothing else kept");
    assert!(state.liquidations.is_empty() && state.under_liquidation.is_empty());
}
