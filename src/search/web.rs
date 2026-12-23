use chrono::{DateTime, Utc};
use reqwest::{header, Client};
use serde::Deserialize;
use std::time::Duration;
use super::{clean_text, relevance};
use super::types::SearchResult;

#[derive(Clone)]
pub struct WebSearchProvider { client: Client, api_key: Option<String> }

#[derive(Deserialize)]
struct BraveResponse { web: Option<BraveWeb> }
#[derive(Deserialize)]
struct BraveWeb { results: Option<Vec<BraveResult>> }
#[derive(Deserialize)]
struct BraveResult {
    title: Option<String>, url: Option<String>, description: Option<String>, page_age: Option<String>,
}

impl WebSearchProvider {
    pub fn new() -> Self {
        let client = Client::builder()
            .user_agent("Voxy-search/0.2 (+https://voxy-bot.xyz)")
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(6))
            .redirect(reqwest::redirect::Policy::none())
            .build().expect("valid web search HTTP client");
        Self { client, api_key: std::env::var("BRAVE_SEARCH_API_KEY").ok().filter(|v| !v.trim().is_empty()) }
    }

    pub async fn search_frontieres(&self, query: &str, limit: usize) -> Result<Vec<SearchResult>, String> {
        let key = self.api_key.as_ref().ok_or_else(|| "BRAVE_SEARCH_API_KEY is not configured".to_string())?;
        let q = format!("site:frontieresmedia.fr {}", query);
        let count = limit.to_string();
        let response = self.client.get("https://api.search.brave.com/res/v1/web/search")
            .query(&[("q", q.as_str()), ("count", count.as_str()), ("search_lang", "fr"), ("country", "FR")])
            .header("X-Subscription-Token", key).header(header::ACCEPT, "application/json")
            .send().await.map_err(|e| format!("Brave request failed: {e}"))?;
        if !response.status().is_success() { return Err(format!("Brave Search HTTP {}", response.status())); }
        let bytes = response.bytes().await.map_err(|e| format!("Brave response failed: {e}"))?;
        if bytes.len() > 2 * 1024 * 1024 { return Err("Brave response exceeds 2 MiB".into()); }
        let payload: BraveResponse = serde_json::from_slice(&bytes).map_err(|e| format!("invalid Brave response: {e}"))?;
        let mut results = Vec::new();
        for item in payload.web.and_then(|w| w.results).unwrap_or_default() {
            let (Some(title), Some(raw_url)) = (item.title, item.url) else { continue };
            let Ok(parsed) = url::Url::parse(&raw_url) else { continue };
            if parsed.scheme() != "https" || !matches!(parsed.host_str(), Some("frontieresmedia.fr" | "www.frontieresmedia.fr")) { continue; }
            let summary = item.description.unwrap_or_default();
            let score = relevance(&format!("{title} {summary}").to_lowercase(), &query.to_lowercase()).max(1);
            let published_at = item.page_age.and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                .map(|d| d.with_timezone(&Utc)).unwrap_or_else(Utc::now);
            results.push(SearchResult {
                title: clean_text(&title, 240), url: parsed.to_string(),
                summary: clean_text(&summary, 600), source: "Frontières".into(), published_at, score,
            });
        }
        Ok(results)
    }
}

impl Default for WebSearchProvider {
    fn default() -> Self { Self::new() }
}
