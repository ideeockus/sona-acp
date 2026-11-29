//! A page as text an agent can afford: the main content, in Markdown.

use dom_smoothie::{Config, Readability};

/// The title and the Markdown of a page's main content. Readability drops menus,
/// footers and ads; when it finds no article, the whole body is converted instead.
pub fn markdown(html: &str, url: &str) -> (Option<String>, String) {
    let article = Readability::new(html, Some(url), Some(Config::default()))
        .ok()
        .and_then(|mut readability| readability.parse().ok());
    let (title, body) = match article {
        Some(article) => {
            let title = Some(article.title.to_string()).filter(|t| !t.trim().is_empty());
            (title, article.content.to_string())
        }
        None => (None, html.to_owned()),
    };
    let markdown = htmd::convert(&body).unwrap_or_default();
    (title, tidy(&markdown))
}

/// At most one blank line in a row, no trailing spaces.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = false;
    for line in text.lines().map(str::trim_end) {
        if line.is_empty() {
            if !blank && !out.is_empty() {
                out.push('\n');
            }
            blank = true;
        } else {
            out.push_str(line);
            out.push('\n');
            blank = false;
        }
    }
    out.trim_end().to_owned()
}
