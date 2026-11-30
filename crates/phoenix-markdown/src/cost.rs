//! Which messages are shown as source because parsing them would take time that
//! grows faster than their length. It counts what could open or continue a
//! container anywhere on a line rather than follow the parser's own grammar, so
//! that it errs only towards showing source.

use crate::build::{MAX_LINE_DEPTH, MAX_NOTE_RESCAN};

pub(crate) fn is_too_costly(source: &str) -> bool {
    let mut rescan = 0usize;
    let mut start = 0;
    for line in source.split('\n') {
        if line.contains("[^") {
            rescan = rescan.saturating_add(source.len() - start);
        }
        if line_depth(line) > MAX_LINE_DEPTH || rescan > MAX_NOTE_RESCAN {
            return true;
        }
        start += line.len() + 1;
    }
    false
}

/// At least how many containers the line can be inside: every quote mark, list
/// marker and `[^` on it, wherever it stands, and two columns of indentation for
/// each list it could continue. A line of only blanks opens and closes nothing.
pub(crate) fn line_depth(line: &str) -> usize {
    let bytes = line.as_bytes();
    let end = bytes.len() - bytes.iter().rev().take_while(|b| is_blank(**b)).count();
    let bytes = bytes.get(..end).unwrap_or_default();
    let blank = |at: usize| bytes.get(at).is_none_or(|b| is_blank(*b));
    let mut markers = 0;
    let mut columns = 0;
    let mut indents = true;
    for (at, byte) in bytes.iter().enumerate() {
        let before = at.checked_sub(1).and_then(|at| bytes.get(at));
        let opens = match byte {
            // Nothing else can be directly before a quote mark.
            b'>' => before.is_none_or(|b| is_blank(*b) || matches!(b, b'>' | b':')),
            b'-' | b'+' | b'*' => blank(at + 1),
            b'.' | b')' => before.is_some_and(u8::is_ascii_digit) && blank(at + 1),
            b'^' => before == Some(&b'['),
            _ => false,
        };
        markers += usize::from(opens);
        match byte {
            b'\t' if indents => columns += 4,
            // The one space after a quote mark is the mark's.
            b if is_blank(*b) && indents => columns += usize::from(before != Some(&b'>')),
            b'>' => {}
            _ => indents = false,
        }
    }
    markers + columns / 2
}

/// What any version of the parser takes for space within a line.
fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | 0x0b | 0x0c | b'\r')
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};

    /// How deep the parser itself nests.
    #[allow(clippy::wildcard_enum_match_arm)]
    fn actual_depth(source: &str) -> usize {
        let (mut depth, mut deepest) = (0usize, 0);
        for event in Parser::new_ext(source, crate::build::OPTIONS) {
            match event {
                Event::Start(Tag::BlockQuote(_) | Tag::Item | Tag::FootnoteDefinition(_)) => {
                    depth += 1;
                    deepest = deepest.max(depth);
                }
                Event::End(TagEnd::BlockQuote(_) | TagEnd::Item | TagEnd::FootnoteDefinition) => {
                    depth -= 1;
                }
                _ => {}
            }
        }
        deepest
    }

    fn bound(source: &str) -> usize {
        source.split('\n').map(line_depth).max().unwrap_or_default()
    }

    /// Containers, blanks and what could hide either from a narrower count.
    const TOKENS: &str = "([-+*]|>|1\\.|12\\)|123456789\\.|\\[\\^a\\]:|\\[\\^\\\\\\]\\]:|\\[\\^a\\\\\\]b\\]:|\\[\\^|\\]|:|\\\\|`|~~~|<b>|#|a|\\||[ ]|[ ]{2}|[ ]{4}|\\t|\u{b}|\u{c}|\\n|\\n\\n|\\n[ ]{2}|\\n[ ]{3}|\\n>){1,60}";

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1_000))]

        #[test]
        fn the_bound_is_never_below_the_parsers_depth(source in TOKENS) {
            // What the parser is given, whose panics are another test's subject.
            let source = source.replace('\u{b}', "\u{fdd8}").replace('\u{c}', "\u{fdd9}");
            prop_assert!(actual_depth(&source) <= bound(&source), "{source:?}");
        }

        #[test]
        fn blanks_the_parser_may_take_for_space_do_not_lower_the_bound(source in TOKENS) {
            let plain = source.replace(['\u{b}', '\u{c}'], " ");
            prop_assert!(bound(&source) >= bound(&plain), "{source:?}");
        }
    }

    #[test]
    fn every_marker_counts_wherever_it_stands() {
        for (line, depth) in [
            ("", 0),
            ("   ", 0),
            ("> > >x", 3),
            (">>>", 3),
            ("- + * x", 3),
            ("1. 23) x", 2),
            ("[^a]: - x", 2),
            ("[^\\]]: - - x", 3),
            ("[^a]:\u{c}- - x", 3),
            ("text - text", 1),
            ("a->b => c</b>", 0),
            ("|---|---|", 0),
            ("    x", 2),
            ("\tx", 2),
            ("\t\tx", 4),
            ("x    \t", 0),
            (">     x", 3),
            (">\tx", 3),
        ] {
            assert_eq!(line_depth(line), depth, "{line:?}");
        }
    }

    #[test]
    fn ordinary_wide_lines_are_not_source() {
        for line in [
            "-".repeat(2_000),
            "|---".repeat(600),
            "<div><p>a</p></div>".repeat(200),
            "a->b;".repeat(500),
            format!("code{}", " ".repeat(600)),
            format!("x{}y", "\t".repeat(200)),
        ] {
            assert!(!is_too_costly(&line), "{line:.20}");
        }
    }
}
