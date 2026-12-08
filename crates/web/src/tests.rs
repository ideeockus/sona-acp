use super::*;
use control_plane_common::registry::{Access, Agent, AgentCard, AgentState, ModelRef};
use control_plane_common::{Alias, CorrelationId, RunId};
use control_plane_test_support::Recorded;
use std::net::IpAddr;

/// `researcher` has the web group; `coder` does not.
struct Directory;

#[async_trait]
impl AgentDirectory for Directory {
    async fn agent(&self, alias: &Alias) -> Result<AgentCard> {
        Ok(AgentCard {
            alias: alias.clone(),
            title: String::new(),
            model: ModelRef {
                provider: "p".to_owned(),
                id: "m".to_owned(),
            },
            access: if alias.as_str() == "researcher" {
                vec![Access::Web]
            } else {
                Vec::new()
            },
            allow_message_to: Vec::new(),
            prompt: String::new(),
            hue: None,
            skills: Vec::new(),
        })
    }
    async fn record(&self, alias: &Alias) -> Result<Agent> {
        Ok(Agent {
            card: self.agent(alias).await?,
            version: 1,
            state: AgentState::Active,
        })
    }
}

fn agent(name: &str) -> Caller {
    Caller::Agent {
        alias: name.parse().unwrap(),
        run_id: RunId::new(),
        correlation_id: CorrelationId::new(),
    }
}

fn web() -> (HttpWeb, Arc<Recorded>) {
    let journal = Arc::new(Recorded::default());
    (
        HttpWeb::new(Arc::new(Directory), journal.clone(), None, None).unwrap(),
        journal,
    )
}

fn fetch(url: &str) -> FetchRequest {
    FetchRequest {
        url: url.to_owned(),
        offset: 0,
        render: false,
    }
}

#[test]
fn only_public_addresses_pass() {
    let public = [
        "1.1.1.1",
        "93.184.216.34",
        "2606:4700::1111",
        "2002:5db8:d822::1",
    ];
    let private = [
        "127.0.0.1",
        "10.0.0.5",
        "172.16.3.4",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "255.255.255.255",
        "::1",
        "fd00::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "64:ff9b::a00:1",
        "2001:db8::1",
        "::7f00:1",
        "::a00:5",
        "2002:7f00:1::1",
        "2002:a9fe:a9fe::1",
        "2001:0:4136:e378::1",
        "64:ff9b:1::a00:1",
        "100::1",
        "fec0::1",
    ];
    for ip in public {
        assert!(is_public(ip.parse::<IpAddr>().unwrap()), "{ip}");
    }
    for ip in private {
        assert!(!is_public(ip.parse::<IpAddr>().unwrap()), "{ip}");
    }
}

#[test]
fn urls_are_http_and_never_a_private_literal() {
    let ok = ["https://docs.rs/serde", "http://example.com:8080/a"];
    let bad = [
        "file:///etc/passwd",
        "ftp://example.com",
        "http://127.0.0.1:9000/",
        "http://[::1]/",
        "http://169.254.169.254/latest/meta-data",
    ];
    for url in ok {
        assert!(check_url(&Url::parse(url).unwrap()).is_ok(), "{url}");
    }
    for url in bad {
        assert!(check_url(&Url::parse(url).unwrap()).is_err(), "{url}");
    }
}

#[tokio::test]
async fn private_addresses_are_refused_and_journaled_even_behind_a_name() {
    let (web, journal) = web();
    let researcher = agent("researcher");
    for url in ["http://127.0.0.1:7700/v1/agents", "http://localhost:9000/"] {
        let refused = web.fetch(&researcher, fetch(url)).await;
        assert!(
            matches!(&refused, Err(Error::Forbidden(r)) if r.contains("public address")),
            "{url}: {refused:?}"
        );
    }
    let journal = journal.0.lock().unwrap();
    assert_eq!(journal.len(), 2);
    assert!(journal.iter().all(|e| e.decision == Some(Decision::Deny)));
    assert_eq!(journal[1].target.as_deref(), Some("http://localhost:9000/"));
}

#[tokio::test]
async fn only_agents_granted_the_web_reach_it() {
    let (web, _) = web();
    assert!(matches!(
        web.fetch(&agent("coder"), fetch("https://example.com"))
            .await,
        Err(Error::Forbidden(_))
    ));
    assert!(matches!(
        web.search(&agent("coder"), "rust").await,
        Err(Error::Forbidden(_))
    ));
    assert!(matches!(
        web.fetch(&agent("researcher"), fetch("not a url")).await,
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn a_page_becomes_the_markdown_of_its_article() {
    let html = r#"<html><head><title>Billing exports</title></head><body>
        <nav><a href="/">Home</a> <a href="/pricing">Pricing</a></nav>
        <article><h1>Billing exports</h1>
          <p>Exports run nightly and land in the <strong>billing</strong> bucket as CSV files,
             one per customer, with every field quoted so commas inside values survive.</p>
          <p>Each file carries a header row. Dates are ISO 8601 in UTC, amounts are in cents,
             and the currency comes as a separate column next to every amount.</p>
          <ul><li>Daily at 02:00 UTC</li><li>Kept for 90 days</li></ul>
        </article>
        <footer>© Example Corp · Privacy · Terms</footer></body></html>"#;
    let (title, markdown) = text::markdown(html, "https://example.com/docs/exports");
    assert_eq!(title.as_deref(), Some("Billing exports"));
    assert!(markdown.contains("**billing**"), "{markdown}");
    assert!(markdown.contains("Kept for 90 days"), "{markdown}");
    assert!(!markdown.contains("Privacy"), "{markdown}");
}

#[test]
fn a_long_page_comes_in_slices() {
    let page = Text {
        url: "u".to_owned(),
        title: None,
        content: "я".repeat(PAGE_CHARS + 10),
    };
    let first = slice(&page, 0);
    assert_eq!(
        (first.content.chars().count(), first.next_offset),
        (PAGE_CHARS, Some(PAGE_CHARS))
    );
    let second = slice(&page, PAGE_CHARS);
    assert_eq!(
        (second.content.chars().count(), second.next_offset),
        (10, None)
    );
    assert_eq!(second.total_chars, PAGE_CHARS + 10);
}

#[test]
fn text_is_decoded_in_its_charset() {
    let (bytes, _, _) = encoding_rs::WINDOWS_1251.encode("Привет");
    assert_eq!(decode(&bytes, "text/plain; charset=windows-1251"), "Привет");
    let page = [b"<meta charset=\"windows-1251\"><p>".as_slice(), &bytes].concat();
    assert!(decode(&page, "text/html").contains("Привет"));
    assert_eq!(decode("ok".as_bytes(), "text/plain"), "ok");
}

#[test]
fn a_page_is_read_on_from_the_same_runs_copy() {
    let (web, _) = web();
    let request = fetch("https://example.com/long");
    let text = |content: &str| {
        Arc::new(Text {
            url: request.url.clone(),
            title: None,
            content: content.to_owned(),
        })
    };
    web.keep("run-a".to_owned(), &request, text("first copy"));
    web.keep("run-a".to_owned(), &request, text("second copy"));
    assert_eq!(
        web.cached("run-a", &request).unwrap().content,
        "second copy"
    );
    // Another Run, or the same address rendered, reads its own copy.
    assert!(web.cached("run-b", &request).is_none());
    let rendered = FetchRequest {
        render: true,
        ..fetch("https://example.com/long")
    };
    assert!(web.cached("run-a", &rendered).is_none());
    for i in 0..CACHED_PAGES {
        web.keep(format!("run-{i}"), &request, text("other"));
    }
    assert!(
        web.cached("run-a", &request).is_none(),
        "the oldest is dropped"
    );
}
