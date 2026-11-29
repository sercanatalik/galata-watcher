//! `GET /accounts` against a local stand-in for galata-markets: the accounts
//! it serves the watcher, asked with the API's copy of the watcher's token.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use galata_watcher::files::{self, Paths};
use galata_watcher_api::{App, router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "api-token";
const MARKETS_TOKEN: &str = "watcher-markets-token";

/// A stand-in galata-markets, recording the bearer each request carried.
async fn markets(seen: Arc<Mutex<Vec<String>>>) -> String {
    let app = Router::new().route(
        "/v1/accounts",
        get(move |request: Request| {
            let seen = seen.clone();
            async move {
                let bearer = request.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                seen.lock().unwrap().push(bearer.clone());
                if bearer != format!("Bearer {MARKETS_TOKEN}") {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                axum::Json(json!({"accounts": [
                    {"venue": "derive-xyz", "alias": "owner_s3", "name": "hedge book", "kinds": {"margin_state": 1_700_000_000_000_000_i64}},
                    {"venue": "hyperliquid", "alias": "main", "kinds": {"fills": 1_700_000_000_000_000_i64, "positions": null}}
                ], "stream_reached": true}))
                .into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn saved(markets_url: Option<&str>) -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path());
    let mut doc = json!({"telegram_chat": "777", "version": 3});
    if let Some(u) = markets_url {
        doc["markets_url"] = json!(u);
    }
    let c = galata_watcher::config::check(&doc).unwrap().config;
    files::write_json(&paths.config(), &c).unwrap();
    (dir, paths)
}

async fn get_accounts(app: App) -> (StatusCode, Value) {
    let req = Request::builder()
        .uri("/accounts")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let res = router(app).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn the_accounts_galata_markets_serves_are_listed_by_venue_and_alias() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let url = markets(seen.clone()).await;
    let (_dir, paths) = saved(Some(&url));
    let (status, body) = get_accounts(App::new(paths, TOKEN.into()).with_markets_token(MARKETS_TOKEN.into())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<(&str, &str)> = body["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["venue"].as_str().unwrap(), a["alias"].as_str().unwrap()))
        .collect();
    assert_eq!(names, [("derive-xyz", "owner_s3"), ("hyperliquid", "main")]);
    assert_eq!(body["stream_reached"], json!(true));
    // Each with the name galata-markets serves (`show-venue-account-labels`).
    assert_eq!(body["accounts"][0]["name"], json!("hedge book"));
    assert_eq!(body["accounts"][1]["name"], Value::Null);
    assert_eq!(body["watching"], json!("all"));
    assert!(body["accounts"].as_array().unwrap().iter().all(|a| a["watched"] == json!(true)), "none named: every one watched");
    assert_eq!(*seen.lock().unwrap(), [format!("Bearer {MARKETS_TOKEN}")], "the markets token, never the API's");
    assert!(!body.to_string().contains("0x0"), "no address: {body}");
}

#[tokio::test]
async fn without_the_token_the_address_or_an_answer_it_says_which() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let url = markets(seen.clone()).await;

    let (_d, paths) = saved(Some(&url));
    let (status, body) = get_accounts(App::new(paths, TOKEN.into())).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body["error"].as_str().unwrap().contains("markets_token"), "{body}");

    let (_d, paths) = saved(None);
    let (status, body) = get_accounts(App::new(paths, TOKEN.into()).with_markets_token(MARKETS_TOKEN.into())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("`markets_url`"), "{body}");

    let (_d, paths) = saved(Some(&url));
    let (status, body) = get_accounts(App::new(paths, TOKEN.into()).with_markets_token("stale".into())).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap().contains("refused the watcher's token"), "{body}");
    assert!(!body.to_string().contains("stale"), "the token is never echoed");

    let (_d, paths) = saved(Some("http://127.0.0.1:9"));
    let (status, body) = get_accounts(App::new(paths, TOKEN.into()).with_markets_token(MARKETS_TOKEN.into())).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap().contains("could not be reached"), "{body}");

    let dir = tempfile::tempdir().unwrap();
    let (status, _) = get_accounts(App::new(Paths::new(dir.path()), TOKEN.into()).with_markets_token(MARKETS_TOKEN.into())).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no configuration yet");
}

#[tokio::test]
async fn without_the_api_token_it_is_401() {
    let (_d, paths) = saved(None);
    let req = Request::builder().uri("/accounts").body(Body::empty()).unwrap();
    let res = router(App::new(paths, TOKEN.into())).oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

async fn put(paths: &Paths, app: App, body: Value) -> (StatusCode, Value) {
    let version = galata_watcher::files::read_json::<Value>(&paths.config()).unwrap().map_or(0, |c| c["version"].as_u64().unwrap());
    let req = Request::builder()
        .method("PUT")
        .uri("/config")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::IF_MATCH, format!("\"{version}\""))
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = router(app).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn named_accounts_are_checked_against_galata_markets_and_one_it_does_not_serve_is_refused() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let url = markets(seen.clone()).await;
    let (_d, paths) = saved(Some(&url));
    let app = || App::new(paths.clone(), TOKEN.into()).with_markets_token(MARKETS_TOKEN.into());

    let both = json!({"telegram_chat": "777", "markets_url": url, "accounts": [
        {"venue": "hyperliquid", "alias": "main"}, {"venue": "derive-xyz", "alias": "owner_s3"}]});
    let (status, body) = put(&paths, app(), both).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accounts"], json!([{"venue": "hyperliquid", "alias": "main"}, {"venue": "derive-xyz", "alias": "owner_s3"}]));

    let saved_before = std::fs::read(paths.config()).unwrap();
    let unknown = json!({"telegram_chat": "777", "markets_url": url, "accounts": [{"venue": "derive-xyz", "alias": "owner_s9"}]});
    let (status, body) = put(&paths, app(), unknown).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["problems"], json!(["`accounts[0]`: galata-markets serves the watcher no account derive-xyz owner_s9"]));

    let by_address = json!({"telegram_chat": "777", "markets_url": url, "accounts": [{"venue": "hyperliquid", "alias": "0x00000000000000000000000000000000000000aa"}]});
    let (status, body) = put(&paths, app(), by_address).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["problems"][0].as_str().unwrap().starts_with("`accounts[0].alias`"), "{body}");

    let old = json!({"telegram_chat": "777", "address": "0x00000000000000000000000000000000000000aa"});
    let (status, body) = put(&paths, app(), old).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["problems"][0].as_str().unwrap().contains("`accounts`"), "{body}");
    assert_eq!(std::fs::read(paths.config()).unwrap(), saved_before, "nothing refused was saved");

    // Watching two of them, the listing says which.
    let one = json!({"telegram_chat": "777", "markets_url": url, "accounts": [{"venue": "hyperliquid", "alias": "main"}]});
    assert_eq!(put(&paths, app(), one).await.0, StatusCode::OK);
    let (_, listing) = get_accounts(app()).await;
    let watched: Vec<_> = listing["accounts"].as_array().unwrap().iter().map(|a| (a["alias"].as_str().unwrap(), a["watched"].as_bool().unwrap())).collect();
    assert_eq!(watched, [("owner_s3", false), ("main", true)]);
    assert_eq!(listing["watching"], json!("named"));
}

#[tokio::test]
async fn a_saved_configuration_holding_an_address_reads_with_its_problem() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path());
    std::fs::write(paths.config(), json!({"version": 4, "address": "0x00000000000000000000000000000000000000aa", "telegram_chat": "777", "near_liquidation_pct": "15"}).to_string()).unwrap();
    let req = Request::builder().uri("/config").header(header::AUTHORIZATION, format!("Bearer {TOKEN}")).body(Body::empty()).unwrap();
    let res = router(App::new(paths, TOKEN.into())).oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(body.get("address").is_none(), "the address is not shown back: {body}");
    assert!(body["problems"][0].as_str().unwrap().contains("`accounts`"), "{body}");
}
