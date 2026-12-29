//! The web conversation renderer's output, as `ui/src/markdownParity.ts`
//! states it, against this crate's. `ui/src/markdownParity.test.tsx` checks the
//! same file against the web parser.

use phoenix_markdown::{
    allowed_link, conversation_link, parse, Alignment, Block, SpanTarget, Style, Text,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Vector {
    name: String,
    source: String,
    blocks: Vec<Value>,
}

/// Vectors on which the parsers differ, as `specs/ios_client/markdown_parity.md`
/// lists. Each must still differ, so that one that starts to match is noticed.
const KNOWN_DIFFERENCES: &[&str] = &[
    "pipe-less-delimiter-that-starts-a-list",
    "rejected-tag-tab-after-line-ending",
    "rejected-tag-to-the-end-of-its-lines",
    "url-against-emphasis",
    "url-against-code",
    "url-against-underscores",
    "url-against-entity",
    "strikethrough-over-lines-alone",
    "lone-cr-pipe-less-table",
    "footnote-label-with-space",
    "footnote-in-link",
    "footnote-in-image-alt",
    "task-on-a-later-line",
    "email-underscore-domain",
    "email-one-letter-domain-prefiltered",
    "footnote-label-sharp-s",
    "url-upper-alone",
    "table-line-after-list-table",
    "strong-after-strike-before-word",
    "indented-code-after-quote",
    "open-fence-in-task",
    "email-after-letter",
    "www-after-link-before-star",
    "indented-code-in-task-item",
    "emphasis-before-emoji",
    "single-tilde-in-word",
    "fence-left-open-in-item",
    "setext-after-nested-empty-item",
    "text-after-nested-item-in-paragraph",
    "definition-in-item-after-indented-code",
    "www-upper-alone",
    "table-header-ends-in-backslash",
    "table-header-only-escaped-pipe",
    "table-one-column-after-text",
    "ordered-list-after-quoted-text",
    "html-line-after-item",
    "html-line-after-table",
    "label-left-open-after-reference",
    "fence-info-reference",
    "noncharacter-reference",
    "fence-left-open-in-quote-with-blanks",
    "empty-item-in-list-after-paragraph",
    "comment-left-open",
    "disclosure-77",
    "note-after-reference",
    "note-before-paren-in-link",
    "image-of-note-label-reference",
    "ordered-list-after-indented-code",
    "empty-item-after-indented-code",
    "ordered-list-after-indented-code-in-quote",
    "html-line-after-quote",
    "indented-line-after-table",
    "task-before-hard-break",
    "url-before-escape",
    "url-before-escaped-underscore",
    "empty-link-paragraph",
    "escape-in-strong",
    "table-after-text",
    "table-after-text-in-quote",
    "table-after-text-in-item",
    "table-after-text-in-loose-item",
    "table-after-two-lines",
    "table-after-text-indented",
    "table-after-text-definition-in-header",
    "definition-like-table-header",
    "definition-like-table-header-with-row",
    "table-like-lines-in-note",
    "table-like-lines-in-referenced-note",
    "form-feed-after-definition",
    "definition-in-item-then-blanks",
    "vertical-tab-in-text",
    "form-feed-ends-definition",
    "form-feed-ends-title",
    "unreferenced-spaced-label-after-text",
    "indented-line-after-table-with-more-cells",
    "pipe-less-list-delimiter-with-more-cells",
    "html-line-after-unreferenced-note",
    "html-line-after-referenced-note",
    "html-line-after-repeated-note",
    "definition-as-header",
    "angle-definition-as-header",
    "titled-definition-as-header",
    "unreferenced-sharp-s-label",
    "lone-unreferenced-note",
    "note-before-paren-image",
    "note-before-paren-escaped",
    "disclosure-62",
    "unreferenced-note-in-item",
    "unreferenced-note-with-list-first",
    "unreferenced-note-that-refers",
    "unreferenced-note-beside-referenced",
    "unreferenced-note-in-quote",
    "unreferenced-note-first-in-quote",
    "unreferenced-note-after-blocks-in-disclosure",
    "reference-in-a-hidden-repeated-note",
];

fn text(text: &Text) -> Value {
    let spans: Vec<Value> = text
        .spans
        .iter()
        .map(|span| {
            let styles: String = [
                (Style::STRONG, 'b'),
                (Style::CODE, 'c'),
                (Style::EMPHASIS, 'i'),
                (Style::STRIKETHROUGH, 's'),
            ]
            .into_iter()
            .filter(|(style, _)| span.style.contains(*style))
            .map(|(_, letter)| letter)
            .collect();
            let target = match span.target {
                Some(SpanTarget::Link(_)) => json!(text.link(span)),
                Some(SpanTarget::Footnote(number)) => json!(format!("note:{number}")),
                None => Value::Null,
            };
            json!([span.start, span.end, styles, target])
        })
        .collect();
    json!({ "text": text.string, "spans": spans })
}

fn blocks(list: &[Block]) -> Vec<Value> {
    list.iter().map(block).collect()
}

fn block(block: &Block) -> Value {
    match block {
        Block::Paragraph(content) => json!({ "kind": "paragraph", "content": text(content) }),
        Block::Heading {
            level,
            text: content,
        } => {
            json!({ "kind": "heading", "level": level, "content": text(content) })
        }
        Block::Code { language, text } => {
            json!({ "kind": "code", "language": language, "text": text.string })
        }
        Block::Quote(inner) => json!({ "kind": "quote", "blocks": blocks(inner) }),
        Block::List { start, items } => json!({
            "kind": "list",
            "start": start,
            "items": items
                .iter()
                .map(|item| json!({ "task": item.task, "blocks": blocks(&item.blocks) }))
                .collect::<Vec<_>>(),
        }),
        Block::Table(table) => {
            let align: Vec<Value> = table
                .alignments
                .iter()
                .map(|alignment| match alignment {
                    Alignment::None => Value::Null,
                    Alignment::Left => json!("left"),
                    Alignment::Center => json!("center"),
                    Alignment::Right => json!("right"),
                })
                .collect();
            let rows: Vec<Vec<Value>> = std::iter::once(&table.header)
                .chain(&table.rows)
                .map(|row| row.iter().map(text).collect())
                .collect();
            json!({ "kind": "table", "align": align, "rows": rows })
        }
        Block::Details {
            open,
            summary,
            blocks: body,
        } => json!({
            "kind": "details", "open": open, "summary": text(summary), "blocks": blocks(body),
        }),
        Block::Rule => json!({ "kind": "rule" }),
        Block::Source(text) => json!({ "kind": "source", "text": text.string }),
        Block::Footnotes(notes) => json!({
            "kind": "footnotes",
            "notes": notes
                .iter()
                .map(|note| json!({ "number": note.number, "blocks": blocks(&note.blocks) }))
                .collect::<Vec<_>>(),
        }),
    }
}

/// The one intended difference: the web keeps destinations that native clients
/// do not open, so those spans lose their target here.
fn apply_link_policy(value: &mut Value) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(apply_link_policy),
        Value::Object(fields) => {
            if let Some(Value::Array(spans)) = fields.get_mut("spans") {
                for span in spans.iter_mut() {
                    let refused = span[3].as_str().is_some_and(|url| {
                        !url.starts_with("note:")
                            && allowed_link(url).is_none()
                            && conversation_link(url).is_none()
                    });
                    if refused {
                        span[3] = Value::Null;
                    }
                }
                spans.retain(|span| span[2] != "" || !span[3].is_null());
                let mut merged: Vec<Value> = Vec::new();
                for span in spans.drain(..) {
                    match merged.last_mut() {
                        Some(last)
                            if last[1] == span[0] && last[2] == span[2] && last[3] == span[3] =>
                        {
                            last[1] = span[1].clone();
                        }
                        Some(_) | None => merged.push(span),
                    }
                }
                *spans = merged;
            }
            fields.values_mut().for_each(apply_link_policy);
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn mismatch(vector: &Vector) -> Option<String> {
    let mut expected = Value::Array(vector.blocks.clone());
    apply_link_policy(&mut expected);
    let actual = Value::Array(blocks(&parse(&vector.source, 0).blocks));
    (actual != expected).then(|| {
        format!(
            "{}\n  source {:?}\n  web    {expected}\n  native {actual}",
            vector.name, vector.source
        )
    })
}

#[test]
fn every_vector_matches_the_web() {
    let vectors: Vec<Vector> = serde_json::from_str(include_str!("parity.json")).unwrap();
    let mismatches: Vec<String> = vectors
        .iter()
        .filter(|vector| !KNOWN_DIFFERENCES.contains(&vector.name.as_str()))
        .filter_map(mismatch)
        .collect();
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n\n"));
    for name in KNOWN_DIFFERENCES {
        let vector = vectors.iter().find(|vector| vector.name == *name).unwrap();
        assert!(mismatch(vector).is_some(), "{name} now matches the web");
    }
}

/// Compares against a vector file generated elsewhere, for differential fuzzing.
#[test]
#[ignore = "needs PHOENIX_MARKDOWN_PARITY_FILE"]
fn external_vectors_match_the_web() {
    let path = std::env::var("PHOENIX_MARKDOWN_PARITY_FILE").unwrap();
    let vectors: Vec<Vector> =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mismatches: Vec<String> = vectors.iter().filter_map(mismatch).collect();
    let shown: Vec<&str> = mismatches.iter().take(12).map(String::as_str).collect();
    assert!(
        mismatches.is_empty(),
        "{} of {}\n{}",
        mismatches.len(),
        vectors.len(),
        shown.join("\n\n")
    );
}
