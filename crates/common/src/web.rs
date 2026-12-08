//! The contract of the web component: pages and search for agents (D114).
//!
//! Only the control plane goes out to the network, and only to public addresses. What
//! comes back is text from outside: agents get it fenced as external, like an
//! adapter's (D110).

use crate::{Caller, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Characters of a page one call returns; the rest is read with `offset`.
pub const PAGE_CHARS: usize = 20_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchRequest {
    /// `http://` or `https://`, to a public address.
    pub url: String,
    /// Where to continue reading, in characters. Past zero, the slice comes from the
    /// page as the caller's Run read it last, so the parts fit together.
    #[serde(default)]
    pub offset: usize,
    /// Run the page's JavaScript first, in a headless browser, for pages empty without it.
    #[serde(default)]
    pub render: bool,
}

/// A page as text: its main content in Markdown, a slice of it per call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    /// Where it ended up after redirects; for a rendered page, the address asked for.
    pub url: String,
    pub title: Option<String>,
    pub content: String,
    /// Characters in the whole page; `content` starts at `offset`.
    pub total_chars: usize,
    pub offset: usize,
    /// Where the next slice starts, if there is more.
    pub next_offset: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[async_trait]
pub trait Web: Send + Sync {
    /// Agents granted the web group, and the operator.
    async fn fetch(&self, caller: &Caller, request: FetchRequest) -> Result<Page>;

    /// At most ten results.
    async fn search(&self, caller: &Caller, query: &str) -> Result<Vec<SearchResult>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    // Components hold each other as trait objects (D67).
    #[allow(dead_code)]
    struct DynCompatible(Arc<dyn Web>);
}
