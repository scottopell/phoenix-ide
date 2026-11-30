//! A footnote reference directly before `[` or `(`. The web reads the reference
//! first; pulldown-cmark reads `[^1](x)` as a link and loses the note. A character
//! put between them separates the two, and is taken out of everything shown.

use std::collections::HashSet;

use crate::build::note_key;

/// Unicode noncharacters, which are neither space nor punctuation.
const SEPARATORS: std::ops::RangeInclusive<char> = '\u{fdd0}'..='\u{fdef}';

/// The source with a separator after each such reference to a defined note, and
/// the separator. `None` when nothing needs one.
pub(crate) fn separate(
    source: &str,
    collect_defined: impl FnOnce(&mut HashSet<String>),
) -> Option<(String, char)> {
    let ends = reference_ends(source);
    if ends.is_empty() {
        return None;
    }
    let mut defined = HashSet::new();
    collect_defined(&mut defined);
    if defined.is_empty() {
        return None;
    }
    // Text that has every one of them is parsed as it is.
    let separator = SEPARATORS.into_iter().find(|c| !source.contains(*c))?;
    let mut separated = String::with_capacity(source.len() + ends.len() * 3);
    let mut from = 0;
    for (label, end) in ends {
        if defined.contains(&note_key(label)) {
            separated.push_str(source.get(from..end).unwrap_or_default());
            separated.push(separator);
            from = end;
        }
    }
    if from == 0 {
        return None;
    }
    separated.push_str(source.get(from..).unwrap_or_default());
    Some((separated, separator))
}

/// Labels written `[^label]` directly before `[` or `(`, and where each ends.
fn reference_ends(source: &str) -> Vec<(&str, usize)> {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    let mut open = None;
    for (at, byte) in bytes.iter().enumerate() {
        match byte {
            b'[' if bytes.get(at + 1) == Some(&b'^') => open = Some(at + 2),
            b'[' | b'\n' => open = None,
            b']' => {
                if let Some(start) = open.take() {
                    // On the web `![^a](x)` is an image.
                    let separates = match bytes.get(at + 1) {
                        Some(b'[') => true,
                        Some(b'(') => !is_image(bytes, start - 2),
                        Some(_) | None => false,
                    };
                    if separates && at > start {
                        found.push((source.get(start..at).unwrap_or_default(), at + 1));
                    }
                }
            }
            _ => {}
        }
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
