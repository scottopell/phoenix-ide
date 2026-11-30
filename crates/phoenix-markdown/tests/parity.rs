//! The web conversation renderer's output, as `ui/src/markdownParity.ts`
//! states it, against this crate's. `ui/src/markdownParity.test.ts` checks the
//! same file against the web parser.

use phoenix_markdown::{allowed_link, parse, Alignment, Block, SpanTarget, Style, Text};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Vector {
    name: String,
    source: String,
    blocks: Vec<Value>,
}

/// Vectors whose disclosures this crate shows as source.
const DISCLOSURES_AS_SOURCE: &[&str] = &["details"];

/// Vectors on which the parsers differ. Each must still differ, so that one
/// that starts to match is noticed. A pipe-less delimiter row that is also a
/// list marker is a list on the web and a table here.
const KNOWN_DIFFERENCES: &[&str] = &["pipe-less-delimiter-that-starts-a-list"];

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
            let target = match &span.target {
                Some(SpanTarget::Link(url)) => json!(url),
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
                        !url.starts_with("note:") && allowed_link(url).is_none()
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
        .filter(|vector| {
            !DISCLOSURES_AS_SOURCE
                .iter()
                .any(|prefix| vector.name.starts_with(prefix))
        })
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
