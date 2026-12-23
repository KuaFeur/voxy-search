mod article;
mod sources;
mod types;

use chrono::{DateTime, Utc};
use feed_rs::parser;
use futures_util::stream::{self, StreamExt};
use moka::future::Cache;
use reqwest::{
    header::{self, HeaderMap, HeaderValue},
    redirect::Policy,
    Client,
};
use scraper::Html;
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use tracing::{debug, warn};
use url::Url;

pub use article::{ArticleContent, ArticleExtractor};
pub use types::{SearchResponse, SearchResult, SourceStatus};
use sources::{Source, FRONTIERES_GOOGLE_NEWS_RSS, RSS_SOURCES};

const MAX_FEED_BYTES: usize = 4 * 1024 * 1024;
const MAX_GOOGLE_REDIRECTS: usize = 5;

#[derive(Clone)]
pub struct SearchEngine {
    client: Client,
    frontieres_client: Client,
    article: ArticleExtractor,
    cache: Cache<String, SearchResponse>,
    concurrency: Arc<Semaphore>,
}

impl SearchEngine {
    pub fn new() -> Self {
        let mut default_headers = HeaderMap::new();
        default_headers.insert(
            header::ACCEPT,
            HeaderValue::from_static(
                "application/rss+xml, application/atom+xml, application/xml, text/xml;q=0.9",
            ),
        );

        let client = Client::builder()
            .user_agent("Voxy-search/0.3 (+https://voxy-bot.xyz)")
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(8))
            .pool_idle_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(3)
            .redirect(Policy::custom(|attempt| {
                let host = attempt.url().host_str().unwrap_or_default();
                if attempt.previous().len() >= MAX_GOOGLE_REDIRECTS
                    || !is_allowed_feed_host(host)
                    || attempt.url().scheme() != "https"
                {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .default_headers(default_headers)
            .build()
            .expect("valid RSS HTTP client");

        let frontieres_client = Client::builder()
            .user_agent("Voxy-search/0.3 (+https://voxy-bot.xyz)")
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(7))
            .redirect(Policy::custom(|attempt| {
                let host = attempt.url().host_str().unwrap_or_default();
                let allowed = host == "news.google.com"
                    || host == "google.com"
                    || host.ends_with(".google.com")
                    || is_frontieres_host(host);
                if attempt.previous().len() >= MAX_GOOGLE_REDIRECTS
                    || attempt.url().scheme() != "https"
                    || !allowed
                {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .expect("valid Google News redirect client");

        Self {
            client,
            frontieres_client,
            article: ArticleExtractor::new(),
            cache: Cache::builder()
                .max_capacity(512)
                .time_to_live(Duration::from_secs(300))
                .build(),
            concurrency: Arc::new(Semaphore::new(4)),
        }
    }

    pub fn article_extractor(&self) -> &ArticleExtractor {
        &self.article
    }

    pub async fn search(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<SearchResponse, SearchError> {
        let key = format!("{}:{}", query.trim().to_lowercase(), limit);
        if let Some(mut hit) = self.cache.get(&key).await {
            hit.query = query.to_string();
            return Ok(hit);
        }

        let _permit = self
            .concurrency
            .acquire()
            .await
            .map_err(|_| SearchError::ShuttingDown)?;
        let result = self.search_uncached(query, limit).await?;
        self.cache.insert(key, result.clone()).await;
        Ok(result)
    }

    async fn search_uncached(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<SearchResponse, SearchError> {
        let normalized = query.to_lowercase();
        let rss_future = async {
            stream::iter(RSS_SOURCES.iter().copied())
                .map(|source| {
                    let source_query = normalized.clone();
                    async move { self.fetch_source(source, &source_query).await }
                })
                .buffer_unordered(4)
                .collect::<Vec<_>>()
                .await
        };
        let (rss_outcomes, frontieres) = tokio::join!(
            rss_future,
            self.fetch_frontieres(query, &normalized, limit)
        );

        let mut results = Vec::new();
        let mut statuses = Vec::new();
        let mut successful_sources = 0usize;

        for outcome in rss_outcomes {
            match outcome {
                Ok((source, mut entries)) => {
                    successful_sources += 1;
                    statuses.push(SourceStatus {
                        source: source.name.into(),
                        status: "ok".into(),
                        count: entries.len(),
                        error: None,
                    });
                    results.append(&mut entries);
                }
                Err((name, message)) => {
                    warn!(source = name, error = %message, "RSS source unavailable");
                    statuses.push(SourceStatus {
                        source: name,
                        status: "unavailable".into(),
                        count: 0,
                        error: Some(message),
                    });
                }
            }
        }

        match frontieres {
            Ok(mut entries) => {
                successful_sources += 1;
                let count = entries.len();
                statuses.push(SourceStatus {
                    source: "Frontières (Google Actualités RSS)".into(),
                    status: "ok".into(),
                    count,
                    error: None,
                });
                results.append(&mut entries);
            }
            Err(message) => {
                warn!(source = "Frontières", error = %message, "Google News RSS source unavailable");
                statuses.push(SourceStatus {
                    source: "Frontières (Google Actualités RSS)".into(),
                    status: "unavailable".into(),
                    count: 0,
                    error: Some(message),
                });
            }
        }

        if successful_sources == 0 {
            return Err(SearchError::AllSourcesFailed);
        }

        let mut seen = HashSet::new();
        results.retain(|item| seen.insert(canonical_url(&item.url)));
        results.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| b.published_at.cmp(&a.published_at))
        });
        results.truncate(limit);

        Ok(SearchResponse {
            query: query.to_string(),
            total: results.len(),
            results,
            sources: statuses,
            generated_at: Utc::now(),
        })
    }

    async fn fetch_source(
        &self,
        source: Source,
        query: &str,
    ) -> Result<(Source, Vec<SearchResult>), (String, String)> {
        let url = Url::parse(source.feed_url)
            .map_err(|error| (source.name.into(), format!("invalid feed URL: {error}")))?;
        let bytes = self
            .fetch_feed_bytes(&url, source.name)
            .await
            .map_err(|message| (source.name.into(), message))?;
        let feed = parser::parse(&bytes[..])
            .map_err(|error| (source.name.into(), format!("invalid feed: {error}")))?;

        let mut results = Vec::new();
        for entry in feed.entries {
            let title = entry.title.map(|value| value.content).unwrap_or_default();
            if title.trim().is_empty() {
                continue;
            }

            let summary = entry
                .summary
                .map(|value| clean_html_text(&value.content, 600))
                .unwrap_or_default();
            let score = relevance(&format!("{title} {summary}").to_lowercase(), query);
            if score == 0 {
                continue;
            }

            let link = entry
                .links
                .iter()
                .find(|link| link.rel.as_deref().unwrap_or("alternate") == "alternate")
                .or_else(|| entry.links.first())
                .map(|link| link.href.clone());
            let Some(raw_url) = link else {
                continue;
            };
            let Ok(parsed) = Url::parse(&raw_url) else {
                continue;
            };
            if parsed.scheme() != "https"
                || !is_allowed_publisher_host(parsed.host_str().unwrap_or_default())
            {
                continue;
            }

            let published_at = entry
                .published
                .or(entry.updated)
                .map(|date| date.with_timezone(&Utc))
                .unwrap_or_else(epoch);
            results.push(SearchResult {
                title: clean_text(&title, 240),
                url: parsed.to_string(),
                summary,
                source: source.name.into(),
                published_at,
                score,
            });
        }

        debug!(source = source.name, results = results.len(), "feed processed");
        Ok((source, results))
    }

    async fn fetch_frontieres(
        &self,
        query: &str,
        normalized_query: &str,
        limit: usize,
    ) -> Result<Vec<SearchResult>, String> {
        let mut url = Url::parse(FRONTIERES_GOOGLE_NEWS_RSS)
            .map_err(|error| format!("invalid Google News RSS URL: {error}"))?;
        url.query_pairs_mut()
            .append_pair("q", &format!("site:frontieresmedia.fr {query}"))
            .append_pair("hl", "fr")
            .append_pair("gl", "FR")
            .append_pair("ceid", "FR:fr");

        let bytes = self
            .fetch_feed_bytes(&url, "Google Actualités / Frontières")
            .await?;
        let feed = parser::parse(&bytes[..])
            .map_err(|error| format!("invalid Google News RSS feed: {error}"))?;

        let candidates = feed.entries.into_iter().take(limit.saturating_mul(4).max(8));
        let resolved = stream::iter(candidates)
            .map(|entry| async move {
                let title = entry.title.map(|value| value.content).unwrap_or_default();
                if title.trim().is_empty() {
                    return None;
                }

                let link = entry
                    .links
                    .iter()
                    .find(|link| link.rel.as_deref().unwrap_or("alternate") == "alternate")
                    .or_else(|| entry.links.first())
                    .map(|link| link.href.clone())?;

                let resolved_url = match self.resolve_frontieres_url(&link).await {
                    Ok(url) => url,
                    Err(error) => {
                        warn!(error = %error, "skipping unresolved Frontières article URL");
                        return None;
                    }
                };
                let summary = entry
                    .summary
                    .map(|value| clean_html_text(&value.content, 600))
                    .unwrap_or_default();
                let score = relevance(&format!("{title} {summary}").to_lowercase(), normalized_query);
                if score == 0 {
                    return None;
                }

                let published_at = entry
                    .published
                    .or(entry.updated)
                    .map(|date| date.with_timezone(&Utc))
                    .unwrap_or_else(epoch);

                Some(SearchResult {
                    title: clean_text(&title, 240),
                    url: resolved_url,
                    summary,
                    source: "Frontières".into(),
                    published_at,
                    score,
                })
            })
            .buffer_unordered(5)
            .collect::<Vec<_>>()
            .await;

        Ok(resolved.into_iter().flatten().collect())
    }

    async fn resolve_frontieres_url(&self, raw_url: &str) -> Result<String, String> {
        let url = Url::parse(raw_url).map_err(|_| "invalid Google News article URL".to_string())?;
        if !is_google_news_article_url(&url) {
            return Err("result is not a Google News RSS article link".into());
        }

        let response = self
            .frontieres_client
            .get(url)
            .send()
            .await
            .map_err(|error| format!("Google News link resolution failed: {error}"))?;
        let resolved = response.url();
        if resolved.scheme() != "https"
            || resolved.port_or_known_default() != Some(443)
            || !is_frontieres_host(resolved.host_str().unwrap_or_default())
            || !resolved.username().is_empty()
            || resolved.password().is_some()
        {
            return Err("Google News result did not resolve to the official Frontières domain".into());
        }

        Ok(resolved.to_string())
    }

    async fn fetch_feed_bytes(&self, url: &Url, label: &str) -> Result<Vec<u8>, String> {
        let mut last_error = "request failed".to_string();

        for attempt in 0..2 {
            match self.client.get(url.clone()).send().await {
                Ok(response)
                    if response.status().is_server_error()
                        || response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS =>
                {
                    last_error = format!("HTTP {}", response.status());
                }
                Ok(response) => {
                    if !response.status().is_success() {
                        return Err(format!("HTTP {}", response.status()));
                    }

                    let content_type = response
                        .headers()
                        .get(header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("");
                    if !(content_type.contains("xml")
                        || content_type.contains("rss")
                        || content_type.contains("atom"))
                    {
                        return Err(format!("unexpected content type: {content_type}"));
                    }
                    if response
                        .content_length()
                        .is_some_and(|length| length > MAX_FEED_BYTES as u64)
                    {
                        return Err("feed exceeds 4 MiB limit".into());
                    }

                    let mut response = response;
                    let mut bytes = Vec::new();
                    while let Some(chunk) = response
                        .chunk()
                        .await
                        .map_err(|error| format!("body read failed: {error}"))?
                    {
                        if bytes.len() + chunk.len() > MAX_FEED_BYTES {
                            return Err("feed exceeds 4 MiB limit".into());
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    return Ok(bytes);
                }
                Err(error) => {
                    last_error = format!("request failed: {error}");
                }
            }

            if attempt == 0 {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }

        Err(format!("{label}: {last_error}"))
    }
}

fn is_allowed_feed_host(host: &str) -> bool {
    is_allowed_publisher_host(host) || host == "news.google.com"
}

fn is_allowed_publisher_host(host: &str) -> bool {
    matches!(
        host,
        "cnews.fr"
            | "www.cnews.fr"
            | "numerama.com"
            | "www.numerama.com"
            | "frandroid.com"
            | "www.frandroid.com"
            | "presse-citron.net"
            | "www.presse-citron.net"
            | "frontieresmedia.fr"
            | "www.frontieresmedia.fr"
    )
}

fn is_frontieres_host(host: &str) -> bool {
    matches!(host, "frontieresmedia.fr" | "www.frontieresmedia.fr")
}

fn is_google_news_article_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("news.google.com")
        && url.path().starts_with("/rss/articles/")
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
}

fn epoch() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(0, 0).unwrap_or_else(Utc::now)
}

pub fn relevance(text: &str, query: &str) -> u16 {
    let terms: Vec<&str> = query
        .split_whitespace()
        .filter(|term| term.chars().count() > 1)
        .collect();
    if terms.is_empty() {
        return 1;
    }
    let matched = terms.iter().filter(|term| text.contains(**term)).count();
    if matched == 0 {
        0
    } else {
        ((matched * 100) / terms.len()) as u16
    }
}

pub fn clean_text(input: &str, max: usize) -> String {
    input
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

fn clean_html_text(input: &str, max: usize) -> String {
    let fragment = Html::parse_fragment(input);
    let text = fragment.root_element().text().collect::<String>();
    clean_text(&text, max)
}

fn canonical_url(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return raw.to_lowercase();
    };
    url.set_fragment(None);
    if url.path().len() > 1 {
        let path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&path);
    }
    let retained = url
        .query_pairs()
        .filter(|(key, _)| {
            let key = key.to_ascii_lowercase();
            !key.starts_with("utm_")
                && key != "fbclid"
                && key != "gclid"
                && key != "ref"
                && key != "ref_src"
        })
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    url.set_query(None);
    if !retained.is_empty() {
        url.query_pairs_mut().extend_pairs(retained);
    }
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
    use super::{
        canonical_url, clean_html_text, clean_text, is_frontieres_host,
        is_google_news_article_url, relevance,
    };
    use url::Url;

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
    fn html_summaries_are_converted_to_plain_text() {
        assert_eq!(
            clean_html_text("<p>Test &amp; <strong>news</strong></p>", 100),
            "Test & news"
        );
    }

    #[test]
    fn canonical_url_removes_tracking_but_keeps_content_parameters() {
        assert_eq!(
            canonical_url("https://example.com/a/?utm_source=x&id=42#top"),
            "https://example.com/a?id=42"
        );
    }

    #[test]
    fn frontieres_domain_is_exactly_allowlisted() {
        assert!(is_frontieres_host("frontieresmedia.fr"));
        assert!(is_frontieres_host("www.frontieresmedia.fr"));
        assert!(!is_frontieres_host("frontieresmedia.fr.attacker.example"));
    }

    #[test]
    fn google_news_article_links_are_validated() {
        let valid = Url::parse("https://news.google.com/rss/articles/abc123").unwrap();
        let invalid = Url::parse("https://attacker.example/rss/articles/abc123").unwrap();
        assert!(is_google_news_article_url(&valid));
        assert!(!is_google_news_article_url(&invalid));
    }
}

impl Default for SearchEngine {
    fn default() -> Self {
        Self::new()
    }
}
