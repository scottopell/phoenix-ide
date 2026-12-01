//! The layout of the encoded document, byte for byte, and the documents that the
//! Swift decoder's tests expect for every parity vector.

use phoenix_markdown::{
    parse, Alignment, Block, Document, Footnote, Item, Span, SpanTarget, Style, Table, Text,
};
use phoenix_markdown_ffi::encode;
use serde_json::{json, Value};

fn word(value: u32) -> Vec<u8> {
    value.to_le_bytes().to_vec()
}

fn string(value: &str) -> Vec<u8> {
    [
        word(value.len().try_into().unwrap()),
        value.as_bytes().to_vec(),
    ]
    .concat()
}

/// A text without targets or spans.
fn plain(value: &str, index: Option<u32>) -> Vec<u8> {
    let index = match index {
        Some(index) => [vec![1], word(index)].concat(),
        None => vec![0; 5],
    };
    [string(value), index, word(0), word(0)].concat()
}

fn text(value: &str, index: Option<u32>) -> Text {
    Text {
        string: value.to_owned(),
        block_index: index,
        ..Text::default()
    }
}

fn check(block: Block, expected: &[Vec<u8>]) {
    let document = Document {
        blocks: vec![block],
        next_block_index: 0x0403_0201,
    };
    let expected = [vec![2, 1, 2, 3, 4], word(1), expected.concat()].concat();
    assert_eq!(encode::document(&document), expected);
}

#[test]
fn every_block_is_laid_out_as_stated() {
    let a = || text("a", Some(0x0102_0304));
    let bytes = || plain("a", Some(0x0102_0304));
    check(Block::Paragraph(a()), &[vec![0], bytes()]);
    for level in 1..=6 {
        check(
            Block::Heading { level, text: a() },
            &[vec![1, level], bytes()],
        );
    }
    check(
        Block::Code {
            language: None,
            text: text("", None),
        },
        &[vec![2, 0], plain("", None)],
    );
    check(
        Block::Code {
            language: Some("é".to_owned()),
            text: a(),
        },
        &[vec![2, 1], string("é"), bytes()],
    );
    check(
        Block::Quote(vec![Block::Rule, Block::Source(a())]),
        &[vec![3], word(2), vec![6, 7], bytes()],
    );
    for (start, encoded) in [
        (None, [0; 9]),
        (Some(0), [1, 0, 0, 0, 0, 0, 0, 0, 0]),
        (Some(0x0807_0605_0403_0201), [1, 1, 2, 3, 4, 5, 6, 7, 8]),
    ] {
        let item = |task| Item {
            task,
            blocks: vec![Block::Rule],
        };
        check(
            Block::List {
                start,
                items: vec![item(None), item(Some(false)), item(Some(true))],
            },
            &[
                vec![4],
                encoded.to_vec(),
                word(3),
                [vec![0], word(1), vec![6]].concat(),
                [vec![1], word(1), vec![6]].concat(),
                [vec![2], word(1), vec![6]].concat(),
            ],
        );
    }
    let row = || vec![text("", None), a(), text("", None), text("", None)];
    let empty = || plain("", None);
    check(
        Block::Table(Table {
            alignments: vec![
                Alignment::None,
                Alignment::Left,
                Alignment::Center,
                Alignment::Right,
            ],
            header: row(),
            rows: vec![row()],
        }),
        &[
            vec![5],
            word(4),
            vec![0, 1, 2, 3],
            word(1),
            [empty(), bytes(), empty(), empty()].concat().repeat(2),
        ],
    );
    let note = |number| Footnote {
        number,
        blocks: vec![Block::Paragraph(a())],
    };
    check(
        Block::Footnotes(vec![note(1), note(0x0102_0304)]),
        &[
            vec![8],
            word(2),
            [word(1), word(1), vec![0], bytes()].concat(),
            [word(0x0102_0304), word(1), vec![0], bytes()].concat(),
        ],
    );
    for (open, flag) in [(false, 0), (true, 1)] {
        let summary = text("s", Some(0));
        let details = Block::Details {
            open,
            summary,
            blocks: vec![Block::Rule],
        };
        let head = [vec![9, flag], plain("s", Some(0))].concat();
        check(details, &[head, word(1), vec![6]]);
    }
}

#[test]
fn spans_are_laid_out_as_stated() {
    let span = |start, end, style, target| Span {
        start,
        end,
        style,
        target,
    };
    let content = Text {
        string: "abcdef".to_owned(),
        targets: vec!["https://a.b".to_owned(), "mailto:c".to_owned()],
        spans: vec![
            span(0, 1, Style::EMPHASIS, None),
            span(1, 2, Style::STRONG, Some(SpanTarget::Link(1))),
            span(2, 3, Style::CODE, Some(SpanTarget::Link(0))),
            span(3, 5, Style::STRIKETHROUGH, None),
            span(5, 6, Style::default(), Some(SpanTarget::Footnote(258))),
        ],
        block_index: Some(0),
    };
    check(
        Block::Paragraph(content),
        &[
            vec![0],
            string("abcdef"),
            vec![1, 0, 0, 0, 0],
            [word(2), string("https://a.b"), string("mailto:c")].concat(),
            word(5),
            [word(0), word(1), vec![1, 0], word(0)].concat(),
            [word(1), word(2), vec![2, 1], word(1)].concat(),
            [word(2), word(3), vec![4, 1], word(0)].concat(),
            [word(3), word(5), vec![8, 0], word(0)].concat(),
            [word(5), word(6), vec![0, 2], word(258)].concat(),
        ],
    );
}

fn shown_text(text: &Text) -> Value {
    let spans: Vec<Value> = text
        .spans
        .iter()
        .map(|span| {
            let styles: String = [
                (Style::EMPHASIS, 'e'),
                (Style::STRONG, 's'),
                (Style::CODE, 'c'),
                (Style::STRIKETHROUGH, 'd'),
            ]
            .into_iter()
            .filter(|(style, _)| span.style.contains(*style))
            .map(|(_, letter)| letter)
            .collect();
            let target = match span.target {
                None => Value::Null,
                Some(SpanTarget::Link(_)) => json!(text.link(span)),
                Some(SpanTarget::Footnote(number)) => json!(number),
            };
            json!([span.start, span.end, styles, target])
        })
        .collect();
    json!([text.string, text.block_index, spans])
}

fn shown(blocks: &[Block]) -> Vec<Value> {
    blocks
        .iter()
        .map(|block| match block {
            Block::Paragraph(text) => json!(["paragraph", shown_text(text)]),
            Block::Heading { level, text } => json!(["heading", level, shown_text(text)]),
            Block::Code { language, text } => json!(["code", language, shown_text(text)]),
            Block::Quote(inner) => json!(["quote", shown(inner)]),
            Block::List { start, items } => {
                let items: Vec<Value> = items
                    .iter()
                    .map(|item| {
                        let task = match item.task {
                            None => "item",
                            Some(false) => "open",
                            Some(true) => "done",
                        };
                        json!([task, shown(&item.blocks)])
                    })
                    .collect();
                json!(["list", start, items])
            }
            Block::Table(table) => {
                let alignments: Vec<&str> = table
                    .alignments
                    .iter()
                    .map(|alignment| match alignment {
                        Alignment::None => "none",
                        Alignment::Left => "left",
                        Alignment::Center => "center",
                        Alignment::Right => "right",
                    })
                    .collect();
                let rows: Vec<Vec<Value>> = std::iter::once(&table.header)
                    .chain(&table.rows)
                    .map(|row| row.iter().map(shown_text).collect())
                    .collect();
                json!(["table", alignments, rows])
            }
            Block::Rule => json!(["rule"]),
            Block::Source(text) => json!(["source", shown_text(text)]),
            Block::Footnotes(notes) => {
                let notes: Vec<Value> = notes
                    .iter()
                    .map(|note| json!([note.number, shown(&note.blocks)]))
                    .collect();
                json!(["footnotes", notes])
            }
            Block::Details {
                open,
                summary,
                blocks: inner,
            } => {
                let open = if *open { "open" } else { "closed" };
                json!(["details", open, shown_text(summary), shown(inner)])
            }
        })
        .collect()
}

/// The Swift tests hold what they decode to this file, so it is made from the
/// document and never from its encoding. `PHOENIX_MARKDOWN_WRITE_DECODED=1`
/// rewrites it.
#[test]
fn the_documents_swift_expects_are_current() {
    let vectors: Vec<Value> =
        serde_json::from_str(include_str!("../../phoenix-markdown/tests/parity.json")).unwrap();
    let lines: Vec<String> = vectors
        .iter()
        .map(|vector| {
            let document = parse(vector["source"].as_str().unwrap(), 7);
            // Written out, as the order of a map's keys depends on which features
            // of serde_json the build has on. `shown` has no maps.
            format!(
                "{{\"name\":{},\"next\":{},\"blocks\":{}}}",
                vector["name"],
                document.next_block_index,
                Value::Array(shown(&document.blocks)),
            )
        })
        .collect();
    let current = format!("[\n{}\n]\n", lines.join(",\n"));
    let read = |text: &str| serde_json::from_str::<Value>(text).ok();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/decoded.json");
    if std::env::var_os("PHOENIX_MARKDOWN_WRITE_DECODED").is_some() {
        std::fs::write(path, &current).unwrap();
    }
    let written = std::fs::read_to_string(path).unwrap_or_default();
    assert!(
        read(&written) == read(&current),
        "run PHOENIX_MARKDOWN_WRITE_DECODED=1 cargo test -p phoenix-markdown-ffi"
    );
}
