mod search;

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use std::{net::SocketAddr, time::Duration};
use tower_http::{limit::RequestBodyLimitLayer, timeout::TimeoutLayer, trace::TraceLayer};
use tracing::{error, info, warn};
use search::{ArticleContent, SearchEngine, SearchResponse};

#[derive(Clone)]
struct AppState { engine: SearchEngine, api_key: Option<String> }

#[derive(Deserialize)]
struct SearchParams { q: String, #[serde(default = "default_limit")] limit: usize }
#[derive(Deserialize)]
struct ArticleParams { url: String }
fn default_limit() -> usize { 8 }

fn authorized(headers: &HeaderMap, expected: &Option<String>) -> bool {
    let Some(expected) = expected else { return true };
    headers.get("x-api-key").and_then(|v| v.to_str().ok())
        .is_some_and(|provided| provided.as_bytes() == expected.as_bytes())
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({"status":"ok","service":"voxy-search","version":env!("CARGO_PKG_VERSION")})))
}

async fn search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<SearchParams>,
) -> Result<Json<SearchResponse>, (StatusCode, Json<serde_json::Value>)> {
    if !authorized(&headers, &state.api_key) {
        return Err((StatusCode::UNAUTHORIZED, Json(serde_json::json!({"error":"unauthorized"}))));
    }
    let query = params.q.trim();
    if query.is_empty() || query.len() > 300 {
        return Err((StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"q must contain between 1 and 300 characters"}))));
    }
    let limit = params.limit.clamp(1, 20);
    match state.engine.search(query, limit).await {
        Ok(response) => Ok(Json(response)),
        Err(err) => {
            error!(error = %err, "search failed");
            Err((StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({"error":"all search providers are unavailable"}))))
        }
    }
}

async fn article(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ArticleParams>,
) -> Result<Json<ArticleContent>, (StatusCode, Json<serde_json::Value>)> {
    if !authorized(&headers, &state.api_key) {
        return Err((StatusCode::UNAUTHORIZED, Json(serde_json::json!({"error":"unauthorized"}))));
    }
    if params.url.len() > 2048 {
        return Err((StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"url is too long"}))));
    }
    match state.engine.article_extractor().extract(&params.url).await {
        Ok(content) => Ok(Json(content)),
        Err(message) => Err((StatusCode::BAD_GATEWAY, Json(serde_json::json!({"error":message})))),
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "voxy_search=info,tower_http=info".into()))
        .json().init();

    let bind: SocketAddr = std::env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into())
        .parse().expect("BIND_ADDR must be a valid socket address");
    let api_key = std::env::var("API_KEY").ok().filter(|v| !v.trim().is_empty());
    if api_key.is_none() { warn!("API_KEY is unset; API endpoints are unauthenticated"); }
    if std::env::var("BRAVE_SEARCH_API_KEY").is_err() {
        warn!("BRAVE_SEARCH_API_KEY is unset; Frontières web search will be unavailable");
    }

    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/search", get(search))
        .route("/v1/article", get(article))
        .layer(RequestBodyLimitLayer::new(16 * 1024))
        .layer(TimeoutLayer::with_status_code(StatusCode::REQUEST_TIMEOUT, Duration::from_secs(12)))
        .layer(TraceLayer::new_for_http())
        .with_state(AppState { engine: SearchEngine::new(), api_key });

    let listener = tokio::net::TcpListener::bind(bind).await.expect("failed to bind");
    info!(%bind, "Voxy-search listening");
    axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    }).await.expect("server error");
}
