mod search;

use axum::{extract::{Query, State}, http::StatusCode, response::IntoResponse, routing::get, Json, Router};
use serde::Deserialize;
use std::{net::SocketAddr, time::Duration};
use tower_http::{limit::RequestBodyLimitLayer, timeout::TimeoutLayer, trace::TraceLayer};
use tracing::{error, info};
use search::{SearchEngine, SearchResponse};

#[derive(Clone)]
struct AppState { engine: SearchEngine }

#[derive(Deserialize)]
struct SearchParams {
    q: String,
    #[serde(default = "default_limit")]
    limit: usize,
}
fn default_limit() -> usize { 8 }

async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({"status":"ok","service":"voxy-search"})))
}

async fn search(
    State(state): State<AppState>,
    Query(params): Query<SearchParams>,
) -> Result<Json<SearchResponse>, (StatusCode, Json<serde_json::Value>)> {
    let query = params.q.trim();
    if query.is_empty() || query.len() > 300 {
        return Err((StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"q must contain between 1 and 300 characters"}))));
    }
    let limit = params.limit.clamp(1, 20);
    match state.engine.search(query, limit).await {
        Ok(response) => Ok(Json(response)),
        Err(err) => {
            error!(error = %err, "search failed");
            Err((StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({"error":"search temporarily unavailable"}))))
        }
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "voxy_search=info,tower_http=info".into()))
        .json()
        .init();

    let bind: SocketAddr = std::env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into())
        .parse().expect("BIND_ADDR must be a valid socket address");
    let engine = SearchEngine::new();
    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/search", get(search))
        .layer(RequestBodyLimitLayer::new(16 * 1024))
        .layer(TimeoutLayer::new(Duration::from_secs(12)))
        .layer(TraceLayer::new_for_http())
        .with_state(AppState { engine });

    let listener = tokio::net::TcpListener::bind(bind).await.expect("failed to bind");
    info!(%bind, "Voxy-search listening");
    axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    }).await.expect("server error");
}
