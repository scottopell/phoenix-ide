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
    let authority = host.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') || authority.contains('\\') {
        return None;
    }
    authority
        .chars()
        .next()
        .is_some_and(|c| !matches!(c, '/' | '?' | '#' | '\\') && !c.is_whitespace())
        .then_some(url)
}

/// A link into Phoenix, in canonical form:
/// - `@conv:<uuid>` -> `/c/<uuid>`
/// - `@transcript:<id>[#message-<id>]` -> `/transcript?source_transcript=<id>[#message-<id>]`
/// - `#message-<id>` -> current-conversation message jump
/// - in-app conversation paths (`/c/<id>`, `/product-conversations/<id>`, `/chains/<id>`,
///   `/transcript?source_transcript=<id>`, `/global`, `/global/<id>`)
/// - allowlisted non-conversation web-only SPA routes (`/`, `/new`, `/terminal`, `/about`,
///   `/usage`, `/codex/login`, `/settings/{llm-language,slack,mcp}`, `/s/<token>`)
/// - eligible workspace / Coordinator-home file paths (with optional `:line[:col]`,
///   `:line-end`, `#Lline`, or `#Lline-Lend` anchor; bare `<file>.<ext>:<line>` is
///   normalized with `./` so Foundation `URL(string:)` never mistakes the filename for a scheme)
///
/// Links only: an image is never one.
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
    if let Some(message_id) = url.strip_prefix("#message-") {
        return is_valid_encoded_opaque(message_id).then(|| url.to_owned());
    }
    if is_app_path(url) || is_web_only_app_path(url) {
        return Some(url.to_owned());
    }
    normalize_file_path_link(url)
}

const KNOWN_EXTENSIONLESS_FILES: &[&str] = &[
    "Makefile",
    "Dockerfile",
    "Justfile",
    "README",
    "LICENSE",
    "CHANGELOG",
    "NOTICE",
    "AUTHORS",
    "Gemfile",
    "Rakefile",
    "Brewfile",
    "Procfile",
    "Vagrantfile",
    "BUILD",
    "WORKSPACE",
];

/// Exact allowlisted non-conversation Phoenix web-only SPA routes aligned with
/// `crates/phoenix-ide/src/api/spa_routes.rs` plus public share routes (`/s/<token>`).
fn is_web_only_app_path(url: &str) -> bool {
    if url.starts_with("//") {
        return false;
    }
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let Some(stripped) = path.strip_prefix('/') else {
        return false;
    };
    if stripped.is_empty() {
        return true;
    }
    let stripped = stripped.strip_suffix('/').unwrap_or(stripped);
    let segments: Vec<&str> = stripped.split('/').collect();
    let named = |segment: &str| !segment.is_empty() && segment != "." && segment != "..";
    matches!(
        segments.as_slice(),
        ["new" | "terminal" | "about" | "usage"]
            | ["codex", "login"]
            | ["settings", "llm-language" | "slack" | "mcp"]
    ) || matches!(segments.as_slice(), ["s", token] if named(token))
}

fn normalize_file_path_link(url: &str) -> Option<String> {
    if url.is_empty() || url.starts_with("//") || url.contains('?') {
        return None;
    }
    let (before_hash, hash) = match url.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (url, None),
    };
    if hash.is_some_and(|frag| !is_valid_line_hash(frag)) {
        return None;
    }
    let (path_part, colon_suffix) = split_colon_line_suffix(before_hash)?;
    if hash.is_some() && colon_suffix.is_some() {
        return None;
    }
    if path_part.contains(':') {
        return None;
    }
    if !is_valid_file_path_core(path_part) {
        return None;
    }
    // Single-segment `<file>.<ext>:<line>` has `:` before any `/`, which RFC 3986
    // and Foundation `URL(string:)` parse as a URL scheme. Prefix with `./` so it
    // parses cleanly as a relative path while remaining idempotent.
    if colon_suffix.is_some() && !path_part.contains('/') {
        return Some(format!("./{url}"));
    }
    Some(url.to_owned())
}

fn is_valid_line_hash(frag: &str) -> bool {
    let Some(rest) = frag.strip_prefix('L') else {
        return false;
    };
    let parse_line_with_optional_col = |part: &str| match part.split_once('C') {
        Some((line, col)) => {
            parse_positive_line(line).filter(|_| parse_positive_line(col).is_some())
        }
        None => parse_positive_line(part),
    };
    match rest.split_once('-') {
        Some((start, end)) => {
            let end = end.strip_prefix('L').unwrap_or(end);
            match (
                parse_line_with_optional_col(start),
                parse_line_with_optional_col(end),
            ) {
                (Some(s), Some(e)) => e >= s,
                _ => false,
            }
        }
        None => parse_line_with_optional_col(rest).is_some(),
    }
}

fn split_colon_line_suffix(value: &str) -> Option<(&str, Option<&str>)> {
    let Some((path, suffix)) = value.split_once(':') else {
        return Some((value, None));
    };
    if suffix.is_empty() {
        return None;
    }
    if let Some((start, col)) = suffix.split_once(':') {
        if parse_positive_line(start).is_some() && parse_positive_line(col).is_some() {
            return Some((path, Some(suffix)));
        }
        return None;
    }
    if let Some((start, end)) = suffix.split_once('-') {
        if parse_positive_line(start)
            .zip(parse_positive_line(end))
            .is_some_and(|(s, e)| e >= s)
        {
            return Some((path, Some(suffix)));
        }
        return None;
    }
    parse_positive_line(suffix).map(|_| (path, Some(suffix)))
}

fn parse_positive_line(value: &str) -> Option<u64> {
    if value.is_empty() || value.starts_with('0') || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse::<u64>().ok().filter(|&n| n > 0)
}

fn is_valid_file_path_core(path: &str) -> bool {
    let is_path_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-');
    if let Some(rest) = path.strip_prefix('/') {
        let segments: Vec<&str> = rest.split('/').collect();
        if segments.len() < 2 {
            return false;
        }
        if matches!(
            segments[0].to_ascii_lowercase().as_str(),
            "api"
                | "preview"
                | "assets"
                | "share"
                | "s"
                | "c"
                | "product-conversations"
                | "chains"
                | "global"
                | "transcript"
        ) {
            return false;
        }
        if !segments.iter().all(|seg| {
            !seg.is_empty() && *seg != "." && *seg != ".." && seg.bytes().all(is_path_char)
        }) {
            return false;
        }
        let filename = segments[segments.len() - 1];
        return is_file_name_candidate(filename, false);
    }

    let segments: Vec<&str> = path.split('/').collect();
    if segments.is_empty() {
        return false;
    }
    if segments.len() > 1 && segments[0].to_ascii_lowercase().starts_with("www.") {
        return false;
    }
    let last = segments[segments.len() - 1];
    if last.is_empty() || last == "." || last == ".." || !last.bytes().all(is_path_char) {
        return false;
    }
    if !segments[..segments.len() - 1]
        .iter()
        .all(|seg| !seg.is_empty() && seg.bytes().all(is_path_char))
    {
        return false;
    }
    is_file_name_candidate(last, segments.len() == 1)
}

fn is_file_name_candidate(filename: &str, is_bare_single_segment: bool) -> bool {
    if KNOWN_EXTENSIONLESS_FILES.contains(&filename) {
        return true;
    }
    // Dotfiles such as `.gitignore`, `.env`, `.env.local`, `.editorconfig`.
    if let Some(after_dot) = filename.strip_prefix('.') {
        return !after_dot.ends_with('.')
            && !after_dot.contains("..")
            && after_dot
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
            && after_dot
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    }
    let Some((stem, ext)) = filename.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty()
        || stem.starts_with('.')
        || stem.ends_with('.')
        || !stem
            .bytes()
            .any(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return false;
    }
    if ext.is_empty()
        || ext.len() > 20
        || !ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+'))
        || !ext.bytes().any(|b| b.is_ascii_alphabetic())
    {
        return false;
    }
    if is_bare_single_segment && filename.to_ascii_lowercase().starts_with("www.") {
        return false;
    }
    true
}

/// `/c/<id>`, `/product-conversations/<id>`, `/chains/<id>`, `/transcript?source_transcript=<id>`,
/// `/global` or `/global/<id>`, with an optional single trailing slash, valid query selectors,
/// and optional `#message-<id>` fragment. Matches `ConversationLink` on iOS so the parser never
/// emits an unroutable scheme-less link.
fn is_app_path(url: &str) -> bool {
    if url.starts_with("//") {
        return false;
    }
    let (before_fragment, fragment) = match url.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (url, None),
    };
    if let Some(frag) = fragment {
        let Some(message_id) = frag.strip_prefix("message-") else {
            return false;
        };
        if !is_valid_encoded_opaque(message_id) {
            return false;
        }
    }
    let (path, query) = match before_fragment.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (before_fragment, None),
    };
    let mut source_transcript_count = 0usize;
    let mut source_tool_count = 0usize;
    if let Some(query) = query {
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (name, value) = match pair.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (pair, None),
            };
            if name == "source_transcript" {
                source_transcript_count += 1;
                if source_transcript_count > 1 || !value.is_some_and(is_valid_encoded_opaque) {
                    return false;
                }
            } else if name == "source_tool" {
                source_tool_count += 1;
                if source_tool_count > 1 || !value.is_some_and(is_valid_encoded_opaque) {
                    return false;
                }
            }
        }
    }
    let Some(path) = path.strip_prefix('/') else {
        return false;
    };
    // One trailing slash, as the web accepts and drops.
    let path = path.strip_suffix('/').unwrap_or(path);
    let segments: Vec<&str> = path.split('/').collect();
    let named = |segment: &str| !segment.is_empty() && segment != "." && segment != "..";
    match segments.as_slice() {
        ["transcript"] => source_transcript_count == 1,
        ["global"] => true,
        ["c" | "product-conversations" | "chains" | "global", id] => named(id),
        _ => false,
    }
}

fn is_valid_encoded_opaque(value: &str) -> bool {
    let Some(decoded) = percent_decode(value) else {
        return false;
    };
    !decoded.is_empty() && !decoded.contains('#') && !decoded.chars().any(char::is_whitespace)
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = char::from(bytes[i + 1]).to_digit(16)?;
            let lo = char::from(bytes[i + 2]).to_digit(16)?;
            out.push(u8::try_from((hi << 4) | lo).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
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
