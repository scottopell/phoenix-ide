//! Little-endian, length-prefixed encoding of a document. The Swift decoder
//! (`MarkdownWire`) mirrors it; `VERSION` changes with the layout.

use phoenix_markdown::{Alignment, Block, Document, Item, SpanTarget, Text};

pub const VERSION: u8 = 2;

#[must_use]
pub fn document(document: &Document) -> Vec<u8> {
    let mut out = vec![VERSION];
    word(&mut out, document.next_block_index);
    blocks(&mut out, &document.blocks);
    out
}

fn word(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn count(out: &mut Vec<u8>, value: usize) {
    word(out, u32::try_from(value).unwrap_or(u32::MAX));
}

fn string(out: &mut Vec<u8>, value: &str) {
    count(out, value.len());
    out.extend_from_slice(value.as_bytes());
}

fn blocks(out: &mut Vec<u8>, list: &[Block]) {
    count(out, list.len());
    for block in list {
        self::block(out, block);
    }
}

fn block(out: &mut Vec<u8>, block: &Block) {
    match block {
        Block::Paragraph(content) => {
            out.push(0);
            text(out, content);
        }
        Block::Heading {
            level,
            text: content,
        } => {
            out.extend([1, *level]);
            text(out, content);
        }
        Block::Code {
            language,
            text: content,
        } => {
            out.extend([2, u8::from(language.is_some())]);
            if let Some(language) = language {
                string(out, language);
            }
            text(out, content);
        }
        Block::Quote(inner) => {
            out.push(3);
            blocks(out, inner);
        }
        Block::List { start, items } => {
            out.extend([4, u8::from(start.is_some())]);
            out.extend_from_slice(&start.unwrap_or_default().to_le_bytes());
            count(out, items.len());
            for Item {
                task,
                blocks: inner,
            } in items
            {
                out.push(match task {
                    None => 0,
                    Some(false) => 1,
                    Some(true) => 2,
                });
                blocks(out, inner);
            }
        }
        Block::Table(table) => {
            out.push(5);
            count(out, table.alignments.len());
            out.extend(table.alignments.iter().map(|alignment| match alignment {
                Alignment::None => 0u8,
                Alignment::Left => 1,
                Alignment::Center => 2,
                Alignment::Right => 3,
            }));
            count(out, table.rows.len());
            for cell in table.header.iter().chain(table.rows.iter().flatten()) {
                text(out, cell);
            }
        }
        Block::Rule => out.push(6),
        Block::Source(content) => {
            out.push(7);
            text(out, content);
        }
        Block::Details {
            open,
            summary,
            blocks: body,
        } => {
            out.extend([9, u8::from(*open)]);
            text(out, summary);
            blocks(out, body);
        }
        Block::Footnotes(notes) => {
            out.push(8);
            count(out, notes.len());
            for note in notes {
                word(out, note.number);
                blocks(out, &note.blocks);
            }
        }
    }
}

fn text(out: &mut Vec<u8>, text: &Text) {
    string(out, &text.string);
    out.push(u8::from(text.block_index.is_some()));
    word(out, text.block_index.unwrap_or_default());
    count(out, text.targets.len());
    for url in &text.targets {
        string(out, url);
    }
    count(out, text.spans.len());
    for span in &text.spans {
        word(out, span.start);
        word(out, span.end);
        out.push(span.style.bits());
        let (kind, value) = match span.target {
            None => (0, 0),
            Some(SpanTarget::Link(id)) => (1, id),
            Some(SpanTarget::Footnote(number)) => (2, number),
        };
        out.push(kind);
        word(out, value);
    }
}
