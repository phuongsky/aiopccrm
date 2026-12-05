use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::IntegrationError;

/// A single search result item returned by a web search provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SearchResultItem {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Aggregated web search response including provider metadata and result items.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebSearchResponse {
    pub query: String,
    pub provider: String,
    pub count: usize,
    pub results: Vec<SearchResultItem>,
}

/// Extract search result items from DuckDuckGo HTML search markup.
pub fn parse_duckduckgo_html(html: &str, max_items: usize) -> Vec<SearchResultItem> {
    let mut items = Vec::new();
    let marker = "class=\"result__a\"";
    let mut rest = html;

    while items.len() < max_items {
        let Some(pos) = rest.find(marker) else {
            break;
        };
        let after_marker = &rest[pos + marker.len()..];
        let (tag_attrs, after_open_tag) = after_marker.split_once('>').unwrap_or((after_marker, ""));
        let href = tag_attrs
            .split("href=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap_or("")
            .trim()
            .to_string();

        let title_raw = after_open_tag
            .split("</a>")
            .next()
            .unwrap_or("")
            .trim();
        let title = strip_html_tags(title_raw);

        if !title.is_empty() && !href.is_empty() {
            items.push(SearchResultItem {
                title,
                url: href,
                snippet: String::new(),
            });
        }
        rest = after_marker;
    }

    items
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn search_tavily(
    client: &Client,
    query: &str,
    api_key: &str,
) -> Result<Vec<SearchResultItem>, IntegrationError> {
    let resp = client
        .post("https://api.tavily.com/search")
        .json(&serde_json::json!({
            "api_key": api_key,
            "query": query,
            "max_results": 5
        }))
        .send()
        .await?
        .error_for_status()?;

    let val: serde_json::Value = resp.json().await?;
    let items = val["results"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|r| SearchResultItem {
                    title: r["title"].as_str().unwrap_or("").to_string(),
                    url: r["url"].as_str().unwrap_or("").to_string(),
                    snippet: r["content"].as_str().unwrap_or("").to_string(),
                })
                .filter(|item| !item.url.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Ok(items)
}

async fn search_serper(
    client: &Client,
    query: &str,
    api_key: &str,
) -> Result<Vec<SearchResultItem>, IntegrationError> {
    let resp = client
        .post("https://google.serper.dev/search")
        .header("X-API-KEY", api_key)
        .json(&serde_json::json!({ "q": query, "num": 5 }))
        .send()
        .await?
        .error_for_status()?;

    let val: serde_json::Value = resp.json().await?;
    let items = val["organic"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|r| SearchResultItem {
                    title: r["title"].as_str().unwrap_or("").to_string(),
                    url: r["link"].as_str().unwrap_or("").to_string(),
                    snippet: r["snippet"].as_str().unwrap_or("").to_string(),
                })
                .filter(|item| !item.url.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Ok(items)
}

/// Search the web using Tavily, falling back to Serper and then DuckDuckGo HTML.
pub async fn web_search(
    query: &str,
    tavily_key: Option<&str>,
    serper_key: Option<&str>,
) -> Result<WebSearchResponse, IntegrationError> {
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;

    let mut results = Vec::new();
    let mut provider = "duckduckgo_fallback".to_string();

    if let Some(key) = tavily_key.map(str::trim).filter(|k| !k.is_empty()) {
        if let Ok(items) = search_tavily(&client, query, key).await {
            if !items.is_empty() {
                results = items;
                provider = "tavily".to_string();
            }
        }
    }

    if results.is_empty() {
        if let Some(key) = serper_key.map(str::trim).filter(|k| !k.is_empty()) {
            if let Ok(items) = search_serper(&client, query, key).await {
                if !items.is_empty() {
                    results = items;
                    provider = "serper".to_string();
                }
            }
        }
    }

    if results.is_empty() {
        let resp = client
            .get("https://html.duckduckgo.com/html/")
            .query(&[("q", query)])
            .header("User-Agent", "Mozilla/5.0 (compatible; AI-OPC/1.0)")
            .send()
            .await?
            .error_for_status()?;
        let html = resp.text().await?;
        results = parse_duckduckgo_html(&html, 5);
    }

    Ok(WebSearchResponse {
        query: query.to_string(),
        provider,
        count: results.len(),
        results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duckduckgo_html_extracts_items() {
        let html = r#"
            <a rel="nofollow" class="result__a" href="https://example.com/a">Hello <b>Rust</b></a>
            <a rel="nofollow" class="result__a" href="https://example.com/b">Second Result</a>
        "#;
        let items = parse_duckduckgo_html(html, 5);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Hello Rust");
        assert_eq!(items[0].url, "https://example.com/a");
        assert_eq!(items[1].title, "Second Result");
    }
}
