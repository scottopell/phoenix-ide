//! Conversation Markdown for native clients: a block model with exact rendered
//! text, UTF-16 spans and `block_index` (REQ-IOS-010, REQ-IOS-025).

#![forbid(unsafe_code)]

mod autolink;
mod build;
mod model;
mod notes;
mod punctuation;

pub use build::{parse, MAX_DEPTH, MAX_LINE_DEPTH, MAX_NOTE_RESCAN};
pub use model::{Alignment, Block, Document, Footnote, Item, Span, SpanTarget, Style, Table, Text};

/// Only absolute web and mail URLs without control characters become links.
#[must_use]
pub fn allowed_link(url: &str) -> Option<&str> {
    if url.chars().any(char::is_control) {
        return None;
    }
    let (scheme, rest) = url.split_once(':')?;
    if scheme.eq_ignore_ascii_case("mailto") {
        return Some(url);
    }
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let host = rest.strip_prefix("//")?;
    host.chars()
        .next()
        .is_some_and(|c| !matches!(c, '/' | '?' | '#' | '\\') && !c.is_whitespace())
        .then_some(url)
}
