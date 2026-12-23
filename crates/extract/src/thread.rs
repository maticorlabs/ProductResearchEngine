//! Turn a raw Algolia Hacker News thread into a flat list of plain-text items.
//! The text produced here is exactly what the model sees and what quotes are
//! validated against.

use chrono::{DateTime, Utc};
use scraper::{Html, Node};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub story_id: u64,
    pub title: Option<String>,
    /// Story text (if any) followed by comments in depth-first order.
    pub items: Vec<Item>,
}

/// One comment, or the story's own text for Ask HN-style posts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: u64,
    pub author: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Plain text rendered from the item's HTML.
    pub text: String,
}

impl Item {
    /// Canonical permalink, used as the Evidence Unit's `source_url`.
    pub fn permalink(&self) -> String {
        format!("https://news.ycombinator.com/item?id={}", self.id)
    }
}

#[derive(Deserialize)]
struct RawItem {
    id: u64,
    author: Option<String>,
    created_at: DateTime<Utc>,
    title: Option<String>,
    text: Option<String>,
    #[serde(default)]
    children: Vec<RawItem>,
}

/// Parse an Algolia `items/{id}` response. Deleted or empty items are skipped;
/// their replies are kept.
pub fn parse_hn_thread(raw_body: &str) -> Result<Thread, serde_json::Error> {
    let root: RawItem = serde_json::from_str(raw_body)?;
    let story_id = root.id;
    let title = root.title.clone();

    let mut items = Vec::new();
    // Explicit stack instead of recursion; children pushed in reverse to keep order.
    let mut stack = vec![root];
    while let Some(raw) = stack.pop() {
        if let Some(text) = raw.text.as_deref().map(html_to_text).filter(|t| !t.is_empty()) {
            items.push(Item {
                id: raw.id,
                author: raw.author,
                created_at: raw.created_at,
                text,
            });
        }
        stack.extend(raw.children.into_iter().rev());
    }

    Ok(Thread {
        story_id,
        title,
        items,
    })
}

/// Render HN comment HTML as plain text: entities decoded, link text kept,
/// `<p>` as a paragraph break, `<br>` as a line break.
pub fn html_to_text(html: &str) -> String {
    let fragment = Html::parse_fragment(html);
    let mut out = String::new();
    for node in fragment.root_element().descendants() {
        match node.value() {
            Node::Text(text) => out.push_str(text),
            Node::Element(el) if el.name() == "p" => out.push_str("\n\n"),
            Node::Element(el) if el.name() == "br" => out.push('\n'),
            _ => {}
        }
    }
    normalize_breaks(out.trim())
}

/// Collapse runs of 3+ newlines to a single blank line.
fn normalize_breaks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut newlines = 0;
    for ch in text.chars() {
        if ch == '\n' {
            newlines += 1;
            if newlines <= 2 {
                out.push(ch);
            }
        } else {
            newlines = 0;
            out.push(ch);
        }
    }
    out
}
