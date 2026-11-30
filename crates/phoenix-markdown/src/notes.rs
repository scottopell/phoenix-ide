//! Brackets the parser reads together and the web reads apart. A separator put
//! between them is taken out of everything shown.
//!
//! A footnote reference directly before `[` or `(`: the web reads the reference
//! first, and the parser reads `[^1](x)` as a link and loses the note. An escaped
//! bracket directly after `]`: the parser takes it for the start of a label.

use std::collections::HashSet;

use crate::build::note_key;
use crate::marks::Marks;

/// `None` when nothing needs a separator, or there is none to spare.
pub(crate) fn separate(
    source: &str,
    marks: &mut Marks,
    collect_defined: impl FnOnce(&mut HashSet<String>),
) -> Option<String> {
    let found = boundaries(source);
    if found.is_empty() {
        return None;
    }
    let mut defined = HashSet::new();
    collect_defined(&mut defined);
    let wanted: Vec<usize> = found
        .into_iter()
        .filter(|(label, _)| label.is_none_or(|label| defined.contains(&note_key(label))))
        .map(|(_, at)| at)
        .collect();
    if wanted.is_empty() {
        return None;
    }
    let separator = marks.separator()?;
    let mut separated = String::with_capacity(source.len() + wanted.len() * 3);
    let mut from = 0;
    for at in wanted {
        separated.push_str(source.get(from..at).unwrap_or_default());
        separated.push(separator);
        from = at;
    }
    separated.push_str(source.get(from..).unwrap_or_default());
    Some(separated)
}

/// Where a separator may go: after a `]` that ends the note label given, or that
/// an escaped bracket follows.
fn boundaries(source: &str) -> Vec<(Option<&str>, usize)> {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    let mut open = None;
    let mut at = 0;
    while let Some(byte) = bytes.get(at) {
        let next = bytes.get(at + 1);
        match byte {
            b'\\' if next.is_some_and(u8::is_ascii_punctuation) => {
                at += 2;
                continue;
            }
            b'[' if next == Some(&b'^') => open = Some(at + 2),
            b'[' | b'\n' => open = None,
            b']' => {
                let label = open.take().filter(|start| *start < at);
                let escaped =
                    next == Some(&b'\\') && matches!(bytes.get(at + 2), Some(b'[' | b'('));
                // On the web `![^a](x)` is an image.
                let separates = match next {
                    Some(b'[') => true,
                    Some(b'(') => label.is_some_and(|start| !is_image(bytes, start - 2)),
                    Some(_) | None => false,
                };
                if escaped {
                    found.push((None, at + 1));
                } else if let (Some(start), true) = (label, separates) {
                    found.push((source.get(start..at), at + 1));
                }
            }
            _ => {}
        }
        at += 1;
    }
    found
}

/// Whether an unescaped `!` is before the bracket.
fn is_image(bytes: &[u8], bracket: usize) -> bool {
    let before = bytes.get(..bracket).unwrap_or_default();
    let Some((b'!', rest)) = before.split_last() else {
        return false;
    };
    let slashes = rest.iter().rev().take_while(|&&b| b == b'\\').count();
    slashes % 2 == 0
}

#[cfg(test)]
mod tests {
    use super::boundaries;

    #[test]
    fn a_boundary_is_after_a_label_or_before_an_escaped_bracket() {
        for (source, found) in [
            ("[^a](x)", vec![(Some("a"), 4)]),
            ("[^a][b]", vec![(Some("a"), 4)]),
            ("[r]\\[b", vec![(None, 3)]),
            ("[r]\\(b", vec![(None, 3)]),
            ("[r]\\x", vec![]),
            ("[^a\nb](x)", vec![]),
            ("[^](x)", vec![]),
            ("![^a](x)", vec![]),
        ] {
            assert_eq!(boundaries(source), found, "{source:?}");
        }
    }
}
