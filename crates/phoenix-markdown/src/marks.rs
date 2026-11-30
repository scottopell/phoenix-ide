//! Characters put in the source for the parser's sake and taken out of everything
//! shown. They are noncharacters that the message neither has nor refers to.

use std::collections::HashSet;

/// The parser takes these two for space, the web does not, and alone on a line
/// after a definition they make the parser panic.
const CONTROLS: [char; 2] = ['\u{b}', '\u{c}'];

pub(crate) struct Marks {
    unused: Vec<char>,
    separator: Option<char>,
    /// Stand-ins for `CONTROLS`.
    controls: Option<[char; 2]>,
}

impl Marks {
    pub(crate) fn new(source: &str) -> Self {
        let used: HashSet<char> = source.chars().chain(references(source)).collect();
        Self {
            unused: ('\u{fdd0}'..='\u{fdef}')
                .filter(|c| !used.contains(c))
                .collect(),
            separator: None,
            controls: None,
        }
    }

    /// Goes between what the parser would read as one construct.
    pub(crate) fn separator(&mut self) -> Option<char> {
        self.separator = self.separator.or_else(|| self.unused.pop());
        self.separator
    }

    /// The source with its vertical tabs and form feeds replaced, if it has any
    /// and there are characters to spare.
    pub(crate) fn hide_controls(&mut self, source: &str) -> Option<String> {
        if !source.contains(CONTROLS) {
            return None;
        }
        let hidden = [self.unused.pop()?, self.unused.pop()?];
        self.controls = Some(hidden);
        Some(source.chars().map(|c| swap(c, CONTROLS, hidden)).collect())
    }

    /// The message's own text.
    pub(crate) fn clean(&self, text: &str) -> String {
        let text = match self.separator {
            Some(separator) => text.replace(separator, ""),
            None => text.to_owned(),
        };
        match self.controls {
            Some(hidden) => text.chars().map(|c| swap(c, hidden, CONTROLS)).collect(),
            None => text,
        }
    }
}

fn swap(c: char, from: [char; 2], to: [char; 2]) -> char {
    if c == from[0] {
        to[0]
    } else if c == from[1] {
        to[1]
    } else {
        c
    }
}

/// Every character a numeric reference in the source could stand for.
fn references(source: &str) -> impl Iterator<Item = char> + '_ {
    source.split("&#").skip(1).filter_map(|rest| {
        let (digits, radix) = match rest.strip_prefix(['x', 'X']) {
            Some(rest) => (rest, 16),
            None => (rest, 10),
        };
        let end = digits
            .find(|c: char| !c.is_digit(radix))
            .unwrap_or(digits.len());
        let code = u32::from_str_radix(digits.get(..end)?, radix).ok()?;
        char::from_u32(code)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_the_message_refers_to_is_not_used() {
        for source in ["\u{fdef}", "&#xFDEF;", "&#XfdEf;", "&#65007;", "&#0065007;"] {
            assert_eq!(Marks::new(source).separator(), Some('\u{fdee}'), "{source}");
        }
        assert_eq!(Marks::new("&#x;&#&#z").separator(), Some('\u{fdef}'));
    }
}
