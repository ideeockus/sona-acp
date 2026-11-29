//! Pages and search for agents, through the control plane and to public addresses only
//! (D114). The control plane resolves every name itself and refuses any address that is
//! not public, at every redirect too, so a page cannot lead to the host, its network or
//! the cloud's metadata.

mod guard;
mod render;
mod search;
mod text;

pub use guard::is_public;
pub use render::{RenderConfig, Renderer};
pub use search::{Brave, SearXng, SearchProvider};

use async_trait::async_trait;
use control_plane_common::journal::{Component, Decision, Event, JournalWriter};
use control_plane_common::registry::AgentDirectory;
use control_plane_common::web::{FetchRequest, PAGE_CHARS, Page, SearchResult, Web};
use control_plane_common::{Caller, Error, Result};
use guard::{PublicOnly, check_url};
use reqwest::header::CONTENT_TYPE;
use reqwest::{Url, redirect};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The most a page may weigh before it is cut.
const MAX_BYTES: usize = 5 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REDIRECTS: usize = 5;
/// Pages kept for reading on with `offset`, and for how long.
const CACHED_PAGES: usize = 8;
const CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// A page as a caller read it, whole: the slices past the first come from here.
struct Cached {
    /// The caller's Run, or its alias without one.
    reader: String,
    url: String,
    render: bool,
    at: Instant,
    page: Arc<Text>,
}

/// A page's text before it is sliced.
struct Text {
    url: String,
    title: Option<String>,
    content: String,
}

pub struct HttpWeb {
    client: reqwest::Client,
    directory: Arc<dyn AgentDirectory>,
    journal: Arc<dyn JournalWriter>,
    /// Without one, `web_search` says it is not configured.
    search: Option<Arc<dyn SearchProvider>>,
    /// Without one, `render` says it is off.
    renderer: Option<Renderer>,
    /// Newest first.
    cache: Mutex<VecDeque<Cached>>,
}

impl HttpWeb {
    pub fn new(
        directory: Arc<dyn AgentDirectory>,
        journal: Arc<dyn JournalWriter>,
        search: Option<Arc<dyn SearchProvider>>,
        renderer: Option<Renderer>,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("sona-agents-plane/", env!("CARGO_PKG_VERSION")))
            .timeout(TIMEOUT)
            .connect_timeout(Duration::from_secs(10))
            // A proxy from the environment would see every address before our check.
            .no_proxy()
            .dns_resolver(Arc::new(PublicOnly))
            .redirect(redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= MAX_REDIRECTS {
                    return attempt.error(format!("more than {MAX_REDIRECTS} redirects"));
                }
                match check_url(attempt.url()) {
                    Ok(()) => attempt.follow(),
                    Err(reason) => attempt.error(reason),
                }
            }))
            .build()
            .map_err(|e| Error::Internal(format!("web client: {e}")))?;
        Ok(Self {
            client,
            directory,
            journal,
            search,
            renderer,
            cache: Mutex::new(VecDeque::new()),
        })
    }

    fn cached(&self, reader: &str, request: &FetchRequest) -> Option<Arc<Text>> {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.retain(|c| c.at.elapsed() < CACHE_TTL);
        cache
            .iter()
            .find(|c| c.reader == reader && c.url == request.url && c.render == request.render)
            .map(|c| c.page.clone())
    }

    fn keep(&self, reader: String, request: &FetchRequest, page: Arc<Text>) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.retain(|c| {
            !(c.reader == reader && c.url == request.url && c.render == request.render)
        });
        cache.push_front(Cached {
            reader,
            url: request.url.clone(),
            render: request.render,
            at: Instant::now(),
            page,
        });
        cache.truncate(CACHED_PAGES);
    }

    /// The page's text, downloaded or rendered now.
    async fn read(&self, caller: &Caller, request: &FetchRequest) -> Result<Text> {
        let url = Url::parse(request.url.trim())
            .map_err(|e| Error::InvalidInput(format!("{:?} is not a URL: {e}", request.url)))?;
        if let Err(reason) = check_url(&url) {
            self.deny(caller, url.as_str(), &reason).await?;
            return Err(Error::Forbidden(reason));
        }
        if request.render {
            let renderer = self.renderer.as_ref().ok_or_else(|| {
                Error::InvalidInput(
                    "rendering is off: see [web] render_image in the config".to_owned(),
                )
            })?;
            let html = renderer
                .render(url.as_str())
                .await
                .map_err(Error::InvalidInput)?;
            let (title, content) = text::markdown(&html, url.as_str());
            return Ok(Text {
                url: url.to_string(),
                title,
                content,
            });
        }
        let (final_url, body, html) = match self.download(url.clone()).await {
            Ok(downloaded) => downloaded,
            Err(reason) => {
                // A refused address shows in Journal; an unreachable page is just an error.
                if reason.contains("public address") {
                    self.deny(caller, url.as_str(), &reason).await?;
                    return Err(Error::Forbidden(reason));
                }
                return Err(Error::InvalidInput(reason));
            }
        };
        let (title, content) = if html {
            text::markdown(&body, final_url.as_str())
        } else {
            (None, body)
        };
        Ok(Text {
            url: final_url.to_string(),
            title,
            content,
        })
    }

    /// The operator, or an agent granted the web group: Gateway checks the tool call,
    /// and this checks a direct call with the Run token too.
    async fn authorize(&self, caller: &Caller, tool: &str) -> Result<()> {
        match caller {
            Caller::Operator { .. } => Ok(()),
            Caller::Agent { alias, .. } if self.directory.agent(alias).await?.may_use(tool) => {
                Ok(())
            }
            other => Err(Error::Forbidden(format!(
                "{} is not granted {tool}",
                other.alias()
            ))),
        }
    }

    async fn deny(&self, caller: &Caller, url: &str, reason: &str) -> Result<()> {
        self.journal
            .record(Event {
                decision: Some(Decision::Deny),
                reason: Some(reason.to_owned()),
                target: Some(url.to_owned()),
                ..Event::new(caller, Component::Web, "web_fetch")
            })
            .await
    }

    /// The page's body as text, and the URL it came from after redirects.
    async fn download(&self, url: Url) -> std::result::Result<(Url, String, bool), String> {
        let mut response = self.client.get(url).send().await.map_err(describe)?;
        let status = response.status();
        let final_url = response.url().clone();
        if !status.is_success() {
            return Err(format!("{final_url} answered {status}"));
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let html = content_type.contains("html") || content_type.is_empty();
        let textual = html
            || content_type.starts_with("text/")
            || content_type.contains("json")
            || content_type.contains("xml");
        if !textual {
            return Err(format!("{final_url} is {content_type}, not a text page"));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(describe)? {
            body.extend_from_slice(&chunk);
            if body.len() >= MAX_BYTES {
                body.truncate(MAX_BYTES);
                break;
            }
        }
        Ok((final_url, decode(&body, &content_type), html))
    }
}

#[async_trait]
impl Web for HttpWeb {
    async fn fetch(&self, caller: &Caller, request: FetchRequest) -> Result<Page> {
        self.authorize(caller, "web_fetch").await?;
        let reader = match caller {
            Caller::Agent { run_id, .. } => run_id.to_string(),
            other => other.alias().to_string(),
        };
        // The first slice reads the page afresh; the rest continue that reading.
        let cached = (request.offset > 0)
            .then(|| self.cached(&reader, &request))
            .flatten();
        let page = match cached {
            Some(page) => page,
            None => {
                let page = Arc::new(self.read(caller, &request).await?);
                self.keep(reader, &request, page.clone());
                page
            }
        };
        Ok(slice(&page, request.offset))
    }

    async fn search(&self, caller: &Caller, query: &str) -> Result<Vec<SearchResult>> {
        self.authorize(caller, "web_search").await?;
        let query = query.trim();
        if query.is_empty() {
            return Err(Error::InvalidInput("a search needs a query".to_owned()));
        }
        match &self.search {
            Some(provider) => provider.search(query).await,
            None => Err(Error::InvalidInput(
                "web search is not configured: see [web] in the config".to_owned(),
            )),
        }
    }
}

/// One slice of the page's text, cut on a character boundary.
fn slice(page: &Text, offset: usize) -> Page {
    let total_chars = page.content.chars().count();
    let offset = offset.min(total_chars);
    let part: String = page.content.chars().skip(offset).take(PAGE_CHARS).collect();
    let end = offset + part.chars().count();
    Page {
        url: page.url.clone(),
        title: page.title.clone(),
        content: part,
        total_chars,
        offset,
        next_offset: (end < total_chars).then_some(end),
    }
}

/// Text in the page's charset: from Content-Type, then from a `<meta charset>`,
/// else UTF-8.
fn decode(body: &[u8], content_type: &str) -> String {
    let label = charset_of(content_type).or_else(|| {
        let head = String::from_utf8_lossy(&body[..body.len().min(2048)]).to_ascii_lowercase();
        let at = head.find("charset=")? + "charset=".len();
        let rest = head[at..].trim_start_matches(['"', '\'']);
        Some(
            rest.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect(),
        )
    });
    let encoding = label
        .and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    encoding.decode(body).0.into_owned()
}

fn charset_of(content_type: &str) -> Option<String> {
    content_type
        .split(';')
        .filter_map(|part| part.trim().strip_prefix("charset="))
        .map(|c| c.trim_matches('"').to_owned())
        .next()
}

/// The reason under reqwest's error, which says only "error sending request".
fn describe(error: reqwest::Error) -> String {
    let mut reason = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(inner) = source {
        reason = format!("{reason}: {inner}");
        source = inner.source();
    }
    reason
}

#[cfg(test)]
mod tests;
