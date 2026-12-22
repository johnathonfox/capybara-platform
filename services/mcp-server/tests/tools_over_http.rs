//! The tools as a client meets them: JSON-RPC over Streamable-HTTP, against a
//! stub core-api that echoes the request it got.

use std::sync::Arc;

use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use mcp_server::core_client::CoreApiClient;
use mcp_server::server::Server;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{json, Value};

/// Lists where core-api answers with a bare list, refusals where it refuses,
/// and otherwise the path and query it was asked for.
async fn stub(req: Request) -> Response {
    let asked = req.uri().path_and_query().unwrap().to_string();
    assert_eq!(req.method(), "GET", "{asked}");
    match req.uri().path() {
        "/positions" | "/strategies" => Json(json!([{ "asked": asked }])).into_response(),
        "/watch/board" => StatusCode::FORBIDDEN.into_response(),
        "/scanner/regular" => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "cache" })),
        )
            .into_response(),
        _ => Json(json!({ "asked": asked })).into_response(),
    }
}

async fn serve(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

async fn mcp() -> String {
    let core = CoreApiClient::new(serve(Router::new().fallback(stub)).await, "t".into());
    let mut cfg = StreamableHttpServerConfig::default();
    cfg.stateful_mode = false;
    cfg.json_response = true;
    let svc = StreamableHttpService::new(
        move || Ok(Server::new(core.clone(), None, false)),
        Arc::new(LocalSessionManager::default()),
        cfg,
    );
    serve(Router::new().nest_service("/mcp", svc)).await + "/mcp"
}

async fn rpc(url: &str, method: &str, params: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let resp = reqwest::Client::new()
        .post(url)
        .header("accept", "application/json, text/event-stream")
        .json(&body)
        .send()
        .await
        .unwrap();
    let text = resp.text().await.unwrap();
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("not JSON: {text}"))
}

async fn call(url: &str, name: &str, args: Value) -> Value {
    rpc(
        url,
        "tools/call",
        json!({ "name": name, "arguments": args }),
    )
    .await
}

#[tokio::test]
async fn each_research_tool_asks_core_api_for_its_route() {
    let url = mcp().await;
    let id = format!("idea_{}", "0a".repeat(16));
    for (tool, args, asked) in [
        ("list_ideas", json!({}), "/ideas?limit=20".to_string()),
        (
            "list_ideas",
            json!({ "status": "proposed", "limit": 5 }),
            "/ideas?limit=5&status=proposed".into(),
        ),
        ("get_idea", json!({ "id": id }), format!("/ideas/{id}")),
        (
            "get_latest_idea_scan",
            json!({}),
            "/ideas/scans/latest".into(),
        ),
        ("get_watch_scores", json!({}), "/watch/scores/latest".into()),
        (
            "list_watch_events",
            json!({ "symbol": "NVDA", "notified_only": true }),
            "/watch/events?limit=20&symbol=NVDA&notify=true".into(),
        ),
        (
            "list_watch_news",
            json!({ "symbol": "NVDA&limit=500" }),
            "/watch/news?limit=20&symbol=NVDA%26limit%3D500".into(),
        ),
        (
            "list_recommendations",
            json!({ "source": "sweep" }),
            "/watch/recommendations?limit=20&source=sweep".into(),
        ),
        (
            "get_track_record",
            json!({}),
            "/watch/recommendations/record".into(),
        ),
        ("list_sweeps", json!({}), "/watch/sweeps?limit=20".into()),
        (
            "list_daily_briefs",
            json!({}),
            "/watch/morning?limit=1".into(),
        ),
        (
            "get_watch_earnings",
            json!({ "symbol": "AMD" }),
            "/watch/earnings?symbol=AMD".into(),
        ),
        ("list_scans", json!({}), "/scanner/specs".into()),
        (
            "get_scan",
            json!({ "window": "premarket", "scan": "top-movers" }),
            "/scanner/premarket/top-movers".into(),
        ),
        (
            "list_factory_runs",
            json!({ "strategy_id": "spy-us-1a2b" }),
            "/factory/runs?limit=20&strategy_id=spy-us-1a2b".into(),
        ),
        ("get_market_session", json!({}), "/market/session".into()),
    ] {
        let r = call(&url, tool, args).await;
        assert_eq!(
            r["result"]["structuredContent"]["asked"], asked,
            "{tool}: {r}"
        );
        assert_ne!(r["result"]["isError"], true, "{tool}");
    }
}

/// Every declared output schema is an object, so a list has to be wrapped.
#[tokio::test]
async fn a_list_is_sent_as_an_object() {
    let url = mcp().await;
    for tool in ["list_positions", "list_strategies"] {
        let r = call(&url, tool, json!({})).await;
        assert!(r["result"]["structuredContent"]["items"].is_array(), "{r}");
    }
}

#[tokio::test]
async fn a_refusal_is_an_error_that_carries_core_apis_answer() {
    let url = mcp().await;
    let r = call(&url, "get_watch_board", json!({})).await;
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert_eq!(r["result"]["structuredContent"]["status"], 403);
    let r = call(&url, "get_scan", json!({ "window": "regular" })).await;
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert_eq!(r["result"]["structuredContent"]["body"]["error"], "cache");
}

/// Nothing a client sends can steer the path to another route.
#[tokio::test]
async fn a_bad_path_segment_never_reaches_core_api() {
    let url = mcp().await;
    for (tool, args) in [
        ("get_idea", json!({ "id": "../admin" })),
        ("get_idea", json!({ "id": "budget" })),
        (
            "get_scan",
            json!({ "window": "regular", "scan": "a/../../orders" }),
        ),
        ("get_scan", json!({ "window": "../orders" })),
        ("get_scan", json!({ "window": "regular", "scan": ".." })),
    ] {
        let r = call(&url, tool, args.clone()).await;
        // A bad id is a protocol error; a value outside an enum is an error
        // result with no structured body, which an answer from core-api has.
        let refused = r["error"].is_object()
            || (r["result"]["isError"] == true && r["result"]["structuredContent"].is_null());
        assert!(refused, "{tool} {args}: {r}");
    }
}

#[tokio::test]
async fn a_disarmed_server_lists_only_read_only_object_tools() {
    let r = rpc(&mcp().await, "tools/list", json!({})).await;
    let tools = r["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 25, "{r}");
    for t in tools {
        assert_eq!(t["annotations"]["readOnlyHint"], true, "{t}");
        assert_eq!(t["outputSchema"]["type"], "object", "{t}");
    }
    let r = call(&mcp().await, "flatten_all", json!({})).await;
    assert!(r["error"].is_object(), "{r}");
}
