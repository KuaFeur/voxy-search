mod article;
mod sources;
mod types;
mod web;

use chrono::Utc;
use feed_rs::parser;
use futures_util::stream::{self, StreamExt};
use moka::future::Cache;
use reqwest::{header, Client};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use tracing::{debug, warn};
pub use article::{ArticleContent, ArticleExtractor};
pub use types::{SearchResponse, SearchResult, SourceStatus};
use sources::{Source, RSS_SOURCES};
use web::WebSearchProvider;

#[derive(Clone)]
pub struct SearchEngine {
    client: Client,
    web: WebSearchProvider,
    article: ArticleExtractor,
    cache: Cache<String, SearchResponse>,
    concurrency: Arc<Semaphore>,
}

impl SearchEngine {
    pub fn new() -> Self {
        let mut default_headers = header::HeaderMap::new();
        default_headers.insert(header::ACCEPT, header::HeaderValue::from_static(
            "application/rss+xml, application/atom+xml, application/xml, text/xml;q=0.9"
        ));
        let client = Client::builder()
            .user_agent("Voxy-search/0.2 (+https://voxy-bot.xyz)")
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(7))
            .pool_idle_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(3)
            .redirect(reqwest::redirect::Policy::none())
            .default_headers(default_headers)
            .build().expect("valid RSS HTTP client");
        Self {
            client,
            web: WebSearchProvider::new(),
            article: ArticleExtractor::new(),
            cache: Cache::builder().max_capacity(512).time_to_live(Duration::from_secs(300)).build(),
            concurrency: Arc::new(Semaphore::new(32)),
        }
    }

    pub fn article_extractor(&self) -> &ArticleExtractor { &self.article }

    pub async fn search(&self, query: &str, limit: usize) -> Result<SearchResponse, SearchError> {
        let key = format!("{}:{}", query.trim().to_lowercase(), limit);
        if let Some(mut hit) = self.cache.get(&key).await { hit.query = query.to_string(); return Ok(hit); }
        let _permit = self.concurrency.acquire().await.map_err(|_| SearchError::ShuttingDown)?;
        let result = self.search_uncached(query, limit).await?;
        self.cache.insert(key, result.clone()).await;
        Ok(result)
    }

    async fn search_uncached(&self, query: &str, limit: usize) -> Result<SearchResponse, SearchError> {
        let normalized = query.to_lowercase();
        let rss_future = async {
            stream::iter(RSS_SOURCES.iter().copied())
                .map(|source| self.fetch_source(source, &normalized))
                .buffer_unordered(4)
                .collect::<Vec<_>>().await
        };
        let (rss_outcomes, frontieres) = tokio::join!(rss_future, self.web.search_frontieres(query, limit));
        let mut results = Vec::new();
        let mut statuses = Vec::new();
        let mut successful_sources = 0usize;

        for outcome in rss_outcomes {
            match outcome {
                Ok((source, mut entries)) => {
                    successful_sources += 1;
                    statuses.push(SourceStatus { source: source.name.into(), status: "ok".into(), count: entries.len(), error: None });
                    results.append(&mut entries);
                }
                Err((name, message)) => {
                    warn!(source = name, error = %message, "RSS source unavailable");
                    statuses.push(SourceStatus { source: name.into(), status: "unavailable".into(), count: 0, error: Some(message) });
                }
            }
        }

        match frontieres {
            Ok(mut entries) => {
                successful_sources += 1;
                let count = entries.len();
                statuses.push(SourceStatus { source: "Frontières (web search)".into(), status: "ok".into(), count, error: None });
                results.append(&mut entries);
            }
            Err(message) => {
                warn!(source = "Frontières", error = %message, "web search source unavailable");
                statuses.push(SourceStatus { source: "Frontières (web search)".into(), status: "unavailable".into(), count: 0, error: Some(message) });
            }
        }

        if successful_sources == 0 { return Err(SearchError::AllSourcesFailed); }
        let mut seen = HashSet::new();
        results.retain(|item| seen.insert(canonical_url(&item.url)));
        results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| b.published_at.cmp(&a.published_at)));
        results.truncate(limit);
        Ok(SearchResponse {
            query: query.to_string(), total: results.len(), results, sources: statuses, generated_at: Utc::now(),
        })
    }

    async fn fetch_source(&self, source: &'static Source, query: &str) -> Result<(&'static Source, Vec<SearchResult>), (&'static str, String)> {
        let mut last_error: Option<String> = None;
        let mut response = None;
        for attempt in 0..2 {
            match self.client.get(source.feed_url).send().await {
                Ok(reply) if reply.status().is_server_error() || reply.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => {
                    last_error = Some(format!("HTTP {}", reply.status()));
                    if attempt == 0 { tokio::time::sleep(Duration::from_millis(200)).await; }
                }
                Ok(reply) => { response = Some(reply); break; }
                Err(error) => {
                    last_error = Some(format!("request failed: {error}"));
                    if attempt == 0 { tokio::time::sleep(Duration::from_millis(200)).await; }
                }
            }
        }
        let response = response.ok_or_else(|| (source.name, last_error.unwrap_or_else(|| "request failed".into())))?;
        if !response.status().is_success() { return Err((source.name, format!("HTTP {}", response.status()))); }
        let ct = response.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
        if !(ct.contains("xml") || ct.contains("rss") || ct.contains("atom")) {
            return Err((source.name, format!("unexpected content type: {ct}")));
        }
        if response.content_length().is_some_and(|n| n > 4 * 1024 * 1024) {
            return Err((source.name, "feed exceeds 4 MiB limit".into()));
        }
        let mut response = response;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| (source.name, format!("body read failed: {e}")))? {
            if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
                return Err((source.name, "feed exceeds 4 MiB limit".into()));
            }
            bytes.extend_from_slice(&chunk);
        }
        let feed = parser::parse(&bytes[..]).map_err(|e| (source.name, format!("invalid feed: {e}")))?;
        let mut results = Vec::new();
        for entry in feed.entries {
            let title = entry.title.map(|v| v.content).unwrap_or_default();
            if title.trim().is_empty() { continue; }
            let summary = entry.summary.map(|v| v.content).unwrap_or_default();
            let score = relevance(&format!("{title} {summary}").to_lowercase(), query);
            if score == 0 { continue; }
            let link = entry.links.iter().find(|l| l.rel.as_deref().unwrap_or("alternate") == "alternate")
                .or_else(|| entry.links.first()).map(|l| l.href.clone());
            let Some(url) = link else { continue };
            let Ok(parsed) = url::Url::parse(&url) else { continue };
            if parsed.scheme() != "https" { continue; }
            let published_at = entry.published.or(entry.updated)
                .map(|date| date.with_timezone(&Utc)).unwrap_or_else(Utc::now);
            results.push(SearchResult {
                title: clean_text(&title, 240), url: parsed.to_string(),
                summary: clean_text(&summary, 600), source: source.name.into(), published_at, score,
            });
        }
        debug!(source = source.name, results = results.len(), "feed processed");
        Ok((source, results))
    }
}

pub fn relevance(text: &str, query: &str) -> u16 {
    let terms: Vec<&str> = query.split_whitespace().filter(|s| s.chars().count() > 1).collect();
    if terms.is_empty() { return 1; }
    let matched = terms.iter().filter(|term| text.contains(**term)).count();
    if matched == 0 { 0 } else { ((matched * 100) / terms.len()) as u16 }
}

pub fn clean_text(input: &str, max: usize) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect()
}

fn canonical_url(raw: &str) -> String {
    let Ok(mut url) = url::Url::parse(raw) else { return raw.to_lowercase() };
    url.set_fragment(None);
    url.set_query(None);
    url.to_string().trim_end_matches('/').to_lowercase()
}

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("all sources failed")]
    AllSourcesFailed,
    #[error("search service is shutting down")]
    ShuttingDown,
}

#[cfg(test)]
mod tests {
    use super::{canonical_url, clean_text, relevance};

    #[test]
    fn relevance_scores_matching_terms() {
        assert_eq!(relevance("android security update", "android update"), 100);
        assert_eq!(relevance("android security update", "android iphone"), 50);
        assert_eq!(relevance("android security update", "windows"), 0);
    }

    #[test]
    fn text_is_compacted_and_bounded() {
        assert_eq!(clean_text("  first\n\tsecond   third ", 12), "first second");
        assert_eq!(clean_text("abcdef", 3), "abc");
    }

    #[test]
    fn canonical_url_removes_tracking_query_and_fragment() {
        assert_eq!(canonical_url("https://example.com/a/?utm_source=x#top"), "https://example.com/a");
    }
}

impl Default for SearchEngine {
    fn default() -> Self { Self::new() }
}
