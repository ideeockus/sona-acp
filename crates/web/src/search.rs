//! Search providers behind `web_search` (D114): SearXNG the operator runs, by default,
//! or Brave with a key. The provider's address is the operator's, not an agent's, so it
//! may be local and is not held to the public-only rule.

use async_trait::async_trait;
use control_plane_common::web::SearchResult;
use control_plane_common::{Error, Result};
use serde_json::Value;
use std::time::Duration;

/// Results one search returns.
pub const MAX_RESULTS: usize = 10;

#[async_trait]
pub trait SearchProvider: Send + Sync {
    async fn search(&self, query: &str) -> Result<Vec<SearchResult>>;
}

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .no_proxy()
        .build()
        .map_err(|e| Error::Internal(format!("search client: {e}")))
}

/// A SearXNG instance with the JSON format enabled (deploy/searxng/settings.yml).
pub struct SearXng {
    client: reqwest::Client,
    endpoint: String,
}

impl SearXng {
    pub fn new(endpoint: &str) -> Result<Self> {
        Ok(Self {
            client: client()?,
            endpoint: endpoint.trim_end_matches('/').to_owned(),
        })
    }
}

#[async_trait]
impl SearchProvider for SearXng {
    async fn search(&self, query: &str) -> Result<Vec<SearchResult>> {
        let reply: Value = self
            .client
            .get(format!("{}/search", self.endpoint))
            .query(&[("q", query), ("format", "json")])
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| Error::Internal(format!("SearXNG: {e}")))?
            .json()
            .await
            .map_err(|e| Error::Internal(format!("SearXNG: {e}")))?;
        Ok(results(&reply["results"], "content"))
    }
}

/// The Brave Search API, paid per query.
pub struct Brave {
    client: reqwest::Client,
    key: String,
}

impl Brave {
    pub fn new(key: String) -> Result<Self> {
        Ok(Self {
            client: client()?,
            key,
        })
    }
}

#[async_trait]
impl SearchProvider for Brave {
    async fn search(&self, query: &str) -> Result<Vec<SearchResult>> {
        let reply: Value = self
            .client
            .get("https://api.search.brave.com/res/v1/web/search")
            .query(&[("q", query), ("count", &MAX_RESULTS.to_string())])
            .header("X-Subscription-Token", &self.key)
            .header("Accept", "application/json")
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| Error::Internal(format!("Brave: {}", e.without_url())))?
            .json()
            .await
            .map_err(|e| Error::Internal(format!("Brave: {e}")))?;
        Ok(results(&reply["web"]["results"], "description"))
    }
}

/// Title, URL and snippet of each result, at most ten, without HTML in the snippet.
fn results(list: &Value, snippet: &str) -> Vec<SearchResult> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let url = r["url"].as_str()?;
            // Some engines hand back their own redirect links without a host, which a URL
            // parser would quietly turn into one: judge the text as given.
            let host = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))?;
            if host.is_empty() || host.starts_with('/') {
                return None;
            }
            Some(SearchResult {
                title: r["title"].as_str()?.to_owned(),
                url: url.to_owned(),
                snippet: strip_tags(r[snippet].as_str().unwrap_or_default()),
            })
        })
        .take(MAX_RESULTS)
        .collect()
}

fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut inside = false;
    for c in text.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            c if !inside => out.push(c),
            _ => {}
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn results_keep_title_url_and_a_plain_snippet() {
        let searxng = json!([
            { "title": "serde", "url": "https://docs.rs/serde", "content": "A <b>serialization</b> framework" },
            { "title": "no url" },
            { "title": "a redirect", "url": "http:///go/v1/abc" },
        ]);
        assert_eq!(
            results(&searxng, "content"),
            [SearchResult {
                title: "serde".to_owned(),
                url: "https://docs.rs/serde".to_owned(),
                snippet: "A serialization framework".to_owned(),
            }]
        );
        let many: Vec<Value> = (0..15)
            .map(|i| json!({ "title": i.to_string(), "url": format!("https://e.com/{i}"), "description": "" }))
            .collect();
        assert_eq!(
            results(&Value::Array(many), "description").len(),
            MAX_RESULTS
        );
    }
}
