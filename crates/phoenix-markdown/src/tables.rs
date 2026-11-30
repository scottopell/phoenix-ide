//! A table without leading pipes directly after a line of text. The web ends the
//! paragraph at its header; the parser does so only for a header that begins with
//! a pipe. A blank line put before the header ends it for both.

use std::ops::Range;

use pulldown_cmark::{Event, Tag, TagEnd};

/// `None` when no paragraph holds such a table.
pub(crate) fn separate(source: &str, events: &[(Event<'_>, Range<usize>)]) -> Option<String> {
    if !source.contains('|') {
        return None;
    }
    let mut headers: Vec<(usize, usize)> = Vec::new();
    for (paragraph, in_item) in paragraphs(events) {
        headers.extend(table_header(source, paragraph, in_item));
    }
    if headers.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(source.len() + headers.len() * 2);
    let mut from = 0;
    for (line, text) in headers {
        out.push_str(source.get(from..line).unwrap_or_default());
        // The containers' own marks, so that the blank line is in them too.
        out.push_str(source.get(line..text).unwrap_or_default().trim_end());
        out.push('\n');
        from = line;
    }
    out.push_str(source.get(from..).unwrap_or_default());
    Some(out)
}

/// The text of paragraphs, and of tight items, which have none, and whether each
/// is in a list item or note.
fn paragraphs(events: &[(Event<'_>, Range<usize>)]) -> Vec<(Range<usize>, bool)> {
    let mut found: Vec<(Range<usize>, bool)> = Vec::new();
    let mut items = 0usize;
    // Whether what is open is text of its own, such as code or a heading.
    let mut owned = 0usize;
    let mut tight: Option<Range<usize>> = None;
    for (event, range) in events {
        match event {
            Event::Start(Tag::Paragraph) => {
                found.extend(tight.take().map(|range| (range, items > 0)));
                found.push((range.clone(), items > 0));
                owned += 1;
            }
            Event::Start(
                Tag::Heading { .. } | Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Table(_),
            ) => {
                found.extend(tight.take().map(|range| (range, items > 0)));
                owned += 1;
            }
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::CodeBlock
                | TagEnd::HtmlBlock
                | TagEnd::Table,
            ) => owned = owned.saturating_sub(1),
            Event::Start(Tag::Item | Tag::FootnoteDefinition(_)) => {
                found.extend(tight.take().map(|range| (range, items > 0)));
                items += 1;
            }
            Event::End(TagEnd::Item | TagEnd::FootnoteDefinition) => {
                found.extend(tight.take().map(|range| (range, items > 0)));
                items = items.saturating_sub(1);
            }
            Event::Start(Tag::List(_) | Tag::BlockQuote(_))
            | Event::End(TagEnd::List(_) | TagEnd::BlockQuote(_))
            | Event::Rule => found.extend(tight.take().map(|range| (range, items > 0))),
            Event::Start(_)
            | Event::End(_)
            | Event::Text(_)
            | Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Html(_)
            | Event::InlineHtml(_)
            | Event::FootnoteReference(_)
            | Event::SoftBreak
            | Event::HardBreak
            | Event::TaskListMarker(_) => {
                if owned == 0 {
                    tight = Some(match tight {
                        Some(open) => open.start..range.end.max(open.end),
                        None => range.clone(),
                    });
                }
            }
        }
    }
    found.extend(tight.map(|range| (range, items > 0)));
    found
}

/// Where the line of the paragraph's first table header starts, and its text. A
/// line that continues the paragraph lazily, from outside its containers, is not
/// one.
fn table_header(source: &str, paragraph: Range<usize>, in_item: bool) -> Option<(usize, usize)> {
    let before = source.get(..paragraph.start)?;
    let column = before.len() - before.rfind('\n').map_or(0, |newline| newline + 1);
    let prefix = before.get(before.len() - column..)?;
    let quotes = prefix.matches('>').count();
    let mut start = paragraph.start;
    let mut lines: Vec<(usize, &str, &str)> = Vec::new();
    for line in source.get(paragraph)?.split('\n') {
        // What continues a paragraph is spaces and quote marks.
        let content = line.trim_start_matches([' ', '\t', '>']);
        let prefix = line.get(..line.len() - content.len())?;
        lines.push((start, prefix, content.trim_end()));
        start += line.len() + 1;
    }
    let inside = |(_, prefix, _): &(usize, &str, &str)| {
        prefix.matches('>').count() == quotes && (!in_item || prefix.len() >= column)
    };
    lines.windows(2).skip(1).find_map(|pair| {
        let [header, delimiter] = pair else {
            return None;
        };
        let columns = delimiter_columns(delimiter.2)?;
        let starts = !header.2.starts_with('|') && header.2.contains('|');
        let is_table = starts && columns == cells(header.2) && inside(header) && inside(delimiter);
        is_table.then_some((header.0, header.0 + header.1.len()))
    })
}

/// How many columns a delimiter row has, if the line is one.
fn delimiter_columns(line: &str) -> Option<usize> {
    if !line.contains('-') || !line.bytes().all(|b| b"|-: \t".contains(&b)) {
        return None;
    }
    let inner = line.strip_prefix('|').unwrap_or(line);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut columns = 0;
    for cell in inner.split('|') {
        let cell = cell.trim();
        let dashes = cell.strip_prefix(':').unwrap_or(cell);
        let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
        if dashes.is_empty() || dashes.bytes().any(|b| b != b'-') {
            return None;
        }
        columns += 1;
    }
    Some(columns)
}

/// How many cells a row has: its pipes that are not escaped, but one at its end.
fn cells(line: &str) -> usize {
    let mut pipes = 0;
    let mut escaped = false;
    let mut last = false;
    for byte in line.bytes() {
        last = byte == b'|' && !escaped;
        pipes += usize::from(last);
        escaped = byte == b'\\' && !escaped;
    }
    pipes + usize::from(!last)
}
