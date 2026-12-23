mod sources;
mod types;

use chrono::{DateTime, Utc};
use feed_rs::parser;
use futures_util::stream::{self, StreamExt};
use reqwest::{header, Client};
use std::{collections::HashSet, time::Duration};
use tracing::{debug, warn};
pub use types::{SearchResponse, SearchResult, SourceStatus};

use sources::{Source, SOURCES};

#[derive(Clone)]
pub struct SearchEngine { client: Client }

impl SearchEngine {
    pub fn new() -> Self {
        let client = Client::builder()
            .user_agent("Voxy-search/0.1 (+https://voxy-bot.xyz)")
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(7))
            .pool_idle_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(2)
            .redirect(reqwest::redirect::Policy::limited(3))
            .default_headers([(header::ACCEPT, header::HeaderValue::from_static("application/rss+xml, application/atom+xml, application/xml, text/xml;q=0.9, text/html;q=0.8"))])
            .build().expect("valid HTTP client configuration");
        Self { client }
    }

    pub async fn search(&self, query: &str, limit: usize) -> Result<SearchResponse, SearchError> {
        let normalized = query.to_lowercase();
        let outcomes = stream::iter(SOURCES.iter().copied())
            .map(|source| self.fetch_source(source, &normalized))
            .buffer_unordered(5)
            .collect::<Vec<_>>().await;

        let mut results = Vec::new();
        let mut statuses = Vec::new();
        let mut successful_sources = 0usize;
        for outcome in outcomes {
            match outcome {
                Ok((source, mut entries)) => {
                    successful_sources += 1;
                    statuses.push(SourceStatus { source: source.name.into(), status: "ok".into(), count: entries.len(), error: None });
                    results.append(&mut entries);
                }
                Err((name, message)) => {
                    warn!(source = name, error = %message, "source unavailable");
                    statuses.push(SourceStatus { source: name.into(), status: "unavailable".into(), count: 0, error: Some(message) });
                }
            }
        }

        if successful_sources == 0 { return Err(SearchError::AllSourcesFailed); }

        let mut seen = HashSet::new();
        results.retain(|item| seen.insert(item.url.to_lowercase()));
        results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| b.published_at.cmp(&a.published_at)));
        results.truncate(limit);

        Ok(SearchResponse {
            query: query.to_string(),
            total: results.len(),
            results,
            sources: statuses,
            generated_at: Utc::now(),
        })
    }

    async fn fetch_source(&self, source: &'static Source, query: &str) -> Result<(&'static Source, Vec<SearchResult>), (&'static str, String)> {
        let response = self.client.get(source.feed_url).send().await
            .map_err(|e| (source.name, format!("request failed: {e}")))?;
        if !response.status().is_success() {
            return Err((source.name, format!("HTTP {}", response.status())));
        }
        let bytes = response.bytes().await.map_err(|e| (source.name, format!("body read failed: {e}")))?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err((source.name, "feed exceeds 4 MiB limit".into()));
        }
        let feed = parser::parse(&bytes[..]).map_err(|e| (source.name, format!("invalid feed: {e}")))?;
        let mut results = Vec::new();
        for entry in feed.entries {
            let title = entry.title.map(|v| v.content).unwrap_or_default();
            if title.is_empty() { continue; }
            let summary = entry.summary.map(|v| v.content).unwrap_or_default();
            let haystack = format!("{title} {summary}").to_lowercase();
            let score = relevance(&haystack, query);
            if score == 0 { continue; }
            let link = entry.links.iter().find(|l| l.rel.as_deref().unwrap_or("alternate") == "alternate")
                .or_else(|| entry.links.first()).map(|l| l.href.clone());
            let Some(url) = link else { continue };
            let published_at = entry.published.or(entry.updated)
                .map(|date| date.with_timezone(&Utc)).unwrap_or_else(Utc::now);
            results.push(SearchResult {
                title, url, summary: clean_text(&summary, 600), source: source.name.into(),
                published_at, score,
            });
        }
        debug!(source = source.name, results = results.len(), "feed processed");
        Ok((source, results))
    }
}

fn relevance(text: &str, query: &str) -> u16 {
    let terms: Vec<&str> = query.split_whitespace().filter(|s| s.len() > 1).collect();
    if terms.is_empty() { return 1; }
    let matched = terms.iter().filter(|term| text.contains(**term)).count();
    if matched == 0 { 0 } else { ((matched * 100) / terms.len()) as u16 }
}

fn clean_text(input: &str, max: usize) -> String {
    let compact = input.split_whitespace().collect::<Vec<_>>().join(" ");
    compact.chars().take(max).collect()
}

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("all sources failed")]
    AllSourcesFailed,
}


#[cfg(test)]
mod tests {
    use super::{clean_text, relevance};

    #[test]
    fn relevance_requires_at_least_one_matching_term() {
        assert_eq!(relevance("android security update", "android update"), 100);
        assert_eq!(relevance("android security update", "android iphone"), 50);
        assert_eq!(relevance("android security update", "windows"), 0);
    }

    #[test]
    fn clean_text_collapses_whitespace_and_limits_characters() {
        assert_eq!(clean_text("  first\\n\\tsecond   third ", 12), "first second");
        assert_eq!(clean_text("abcdef", 3), "abc");
    }
}
