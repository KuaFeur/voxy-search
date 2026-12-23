use reqwest::{redirect::Policy, Client};
use scraper::{Html, Selector};
use serde::Serialize;
use std::time::Duration;
use url::Url;

const ALLOWED_HOSTS: &[&str] = &[
    "cnews.fr", "www.cnews.fr", "numerama.com", "www.numerama.com",
    "frandroid.com", "www.frandroid.com", "presse-citron.net", "www.presse-citron.net",
    "frontieresmedia.fr", "www.frontieresmedia.fr",
];

#[derive(Debug, Serialize)]
pub struct ArticleContent { pub url: String, pub title: String, pub description: String, pub content: String }

#[derive(Clone)]
pub struct ArticleExtractor { client: Client }

impl ArticleExtractor {
    pub fn new() -> Self {
        let client = Client::builder().user_agent("Voxy-search/0.2 (+https://voxy-bot.xyz)")
            .connect_timeout(Duration::from_secs(3)).timeout(Duration::from_secs(7))
            .redirect(Policy::none()).build().expect("valid article HTTP client");
        Self { client }
    }

    pub async fn extract(&self, raw_url: &str) -> Result<ArticleContent, String> {
        let url = Url::parse(raw_url).map_err(|_| "invalid URL".to_string())?;
        if url.scheme() != "https" || url.port_or_known_default() != Some(443) || !url.username().is_empty() || url.password().is_some() || !ALLOWED_HOSTS.contains(&url.host_str().unwrap_or_default()) {
            return Err("URL host is not an allowed publisher".into());
        }
        let mut response = self.client.get(url.clone()).send().await.map_err(|e| format!("request failed: {e}"))?;
        if !response.status().is_success() { return Err(format!("publisher returned HTTP {}", response.status())); }
        let ct = response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
        if !ct.contains("text/html") { return Err("publisher response is not HTML".into()); }
        if response.content_length().is_some_and(|n| n > 3 * 1024 * 1024) { return Err("article exceeds 3 MiB".into()); }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| format!("body read failed: {e}"))? {
            if body.len() + chunk.len() > 3 * 1024 * 1024 { return Err("article exceeds 3 MiB".into()); }
            body.extend_from_slice(&chunk);
        }
        let document = Html::parse_document(&String::from_utf8_lossy(&body));
        let title_sel = Selector::parse("meta[property='og:title'], title").unwrap();
        let desc_sel = Selector::parse("meta[name='description'], meta[property='og:description']").unwrap();
        let article_sel = Selector::parse("article").unwrap();
        let p_sel = Selector::parse("p").unwrap();
        let title = document.select(&title_sel).find_map(|e| e.value().attr("content").map(str::to_owned)
            .or_else(|| { let t=e.text().collect::<String>(); if t.is_empty(){None}else{Some(t)} })).unwrap_or_default();
        let description = document.select(&desc_sel).find_map(|e| e.value().attr("content").map(str::to_owned)).unwrap_or_default();
        let content = document.select(&article_sel).next()
            .map(|node| node.select(&p_sel).map(|p| p.text().collect::<String>()).collect::<Vec<_>>().join("\n"))
            .unwrap_or_else(|| description.clone());
        Ok(ArticleContent {
            url: url.to_string(), title: title.chars().take(240).collect(),
            description: description.chars().take(600).collect(), content: content.chars().take(20_000).collect(),
        })
    }
}

impl Default for ArticleExtractor {
    fn default() -> Self { Self::new() }
}
