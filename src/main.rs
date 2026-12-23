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
use subtle::ConstantTimeEq;
use tower_http::{limit::RequestBodyLimitLayer, timeout::TimeoutLayer, trace::TraceLayer};
use tracing::{error, info};
use search::{ArticleContent, SearchEngine, SearchResponse};

#[derive(Clone)]
struct AppState {
    engine: SearchEngine,
    api_key: String,
}

#[derive(Deserialize)]
struct SearchParams {
    q: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Deserialize)]
struct ArticleParams {
    url: String,
}

fn default_limit() -> usize {
    8
}

fn authorized(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|provided| {
            expected.as_bytes().ct_eq(provided.as_bytes()).into()
        })
}

async fn health() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "ok",
            "service": "voxy-search",
            "version": env!("CARGO_PKG_VERSION")
        })),
    )
}

async fn search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<SearchParams>,
) -> Result<Json<SearchResponse>, (StatusCode, Json<serde_json::Value>)> {
    if !authorized(&headers, &state.api_key) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        ));
    }

    let query = params.q.trim();
    if query.is_empty() || query.len() > 300 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "q must contain between 1 and 300 characters"
            })),
        ));
    }

    let limit = params.limit.clamp(1, 20);
    match state.engine.search(query, limit).await {
        Ok(response) => Ok(Json(response)),
        Err(error) => {
            error!(error = %error, "search failed");
            Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "error": "all search providers are unavailable"
                })),
            ))
        }
    }
}

async fn article(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ArticleParams>,
) -> Result<Json<ArticleContent>, (StatusCode, Json<serde_json::Value>)> {
    if !authorized(&headers, &state.api_key) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        ));
    }

    if params.url.len() > 2048 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "url is too long"})),
        ));
    }

    match state.engine.article_extractor().extract(&params.url).await {
        Ok(content) => Ok(Json(content)),
        Err(message) => Err((
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"error": message})),
        )),
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate = tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::terminate(),
        )
        .expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();

    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG")
                .unwrap_or_else(|_| "voxy_search=info,tower_http=info".into()),
        )
        .json()
        .init();

    let bind: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8080".into())
        .parse()
        .expect("BIND_ADDR must be a valid socket address");

    let api_key = std::env::var("API_KEY")
        .expect("API_KEY is required; set a random secret of at least 32 characters");
    if api_key.len() < 32 || api_key.starts_with("replace-with-") {
        panic!("API_KEY must be a non-placeholder secret of at least 32 characters");
    }

    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/search", get(search))
        .route("/v1/article", get(article))
        .layer(RequestBodyLimitLayer::new(16 * 1024))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(12),
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(AppState {
            engine: SearchEngine::new(),
            api_key,
        });

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .expect("failed to bind");
    info!(%bind, "Voxy-search listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("server error");
}
