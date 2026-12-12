//! Conversation Markdown for native clients: a block model with exact rendered
//! text, UTF-16 spans and `block_index` (REQ-IOS-010, REQ-IOS-025).

#![forbid(unsafe_code)]

mod autolink;
mod build;
mod cost;
mod disclosure;
mod marks;
mod model;
mod notes;
mod punctuation;

use std::fmt::Write as _;

pub use build::{parse, MAX_DEPTH, MAX_LINE_DEPTH, MAX_NOTE_RESCAN};
pub use model::{Alignment, Block, Document, Footnote, Item, Span, SpanTarget, Style, Table, Text};

/// Only absolute web and mail URLs become links, and none with a character that
/// cannot be seen or that reorders what is around it.
#[must_use]
pub fn allowed_link(url: &str) -> Option<&str> {
    if url.chars().any(is_hidden) {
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

/// A link into Phoenix, in the web's canonical form: `@conv:<uuid>` opens the
/// conversation (`/c/<uuid>`), `@transcript:<id>` and `@transcript:<id>#message-<id>`
/// open that transcript (`/transcript?source_transcript=<id>`, at the message), and an
/// in-app path to a conversation is kept as written. Links only: an image is never one.
#[must_use]
pub fn conversation_link(url: &str) -> Option<String> {
    if url
        .chars()
        .any(|c| is_hidden(c) || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    if let Some(id) = url.strip_prefix("@conv:") {
        return is_uuid(id).then(|| format!("/c/{id}"));
    }
    if let Some(reference) = url.strip_prefix("@transcript:") {
        let (id, message) = match reference.split_once('#') {
            Some((id, fragment)) => (id, Some(fragment.strip_prefix("message-")?)),
            None => (reference, None),
        };
        if id.is_empty() || message.is_some_and(|m| m.is_empty() || m.contains('#')) {
            return None;
        }
        let mut path = format!("/transcript?source_transcript={}", encode_component(id));
        if let Some(message) = message {
            path.push_str("#message-");
            path.push_str(&encode_component(message));
        }
        return Some(path);
    }
    is_app_path(url).then(|| url.to_owned())
}

/// `/c/<id>`, `/product-conversations/<id>`, `/chains/<id>`, `/transcript`, `/global` or
/// `/global/<id>`, with no trailing slash, then an optional query and fragment.
fn is_app_path(url: &str) -> bool {
    if url.starts_with("//") {
        return false;
    }
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let Some(path) = path.strip_prefix('/') else {
        return false;
    };
    // One trailing slash, as the web accepts and drops.
    let path = path.strip_suffix('/').unwrap_or(path);
    let segments: Vec<&str> = path.split('/').collect();
    let named = |segment: &str| !segment.is_empty() && segment != "." && segment != "..";
    match segments.as_slice() {
        ["transcript" | "global"] => true,
        ["c" | "product-conversations" | "chains" | "global", id] => named(id),
        _ => false,
    }
}

fn is_uuid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12])
        && groups
            .iter()
            .all(|g| g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// What JavaScript's `encodeURIComponent` makes of `value`.
fn encode_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{fdd0}'..='\u{fdef}'
                | '\u{feff}'
        )
}
