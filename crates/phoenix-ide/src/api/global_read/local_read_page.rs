use super::MAX_CONVERSATION_READ_CURSOR;

const BODY_BYTES: usize = 7000;
const HEADER_BYTES: usize = 1024;
const MAX_RESULT_BYTES: usize = 8 * 1024;
const SEPARATOR: &str = "---\n";
const CLIPPED_HEADER: &str = "…\n";
const READ_LIMIT: &str = "\n(conversation read limit reached)";
const END_OF_CONVERSATION: &str = "(end of conversation)";
const CONTINUATION_PREFIX: &str = "\n[… more content; call read_conversation again with cursor=";
const CURSOR_DIGITS: usize = MAX_CONVERSATION_READ_CURSOR.ilog10() as usize + 1;

const _: () = {
    let content = HEADER_BYTES + SEPARATOR.len() + BODY_BYTES;
    assert!(content + READ_LIMIT.len() <= MAX_RESULT_BYTES);
    assert!(content + CONTINUATION_PREFIX.len() + CURSOR_DIGITS + 1 <= MAX_RESULT_BYTES);
    assert!(END_OF_CONVERSATION.len() <= BODY_BYTES);
};

#[derive(Debug)]
pub(super) struct Page {
    content: String,
    next_cursor: Option<usize>,
}

impl Page {
    pub(super) fn into_tool_text(mut self) -> String {
        if let Some(cursor) = self.next_cursor {
            use std::fmt::Write as _;
            let _ = write!(self.content, "{CONTINUATION_PREFIX}{cursor}]");
        }
        self.content
    }

    #[cfg(test)]
    pub(super) fn into_parts(self) -> (String, Option<usize>) {
        (self.content, self.next_cursor)
    }
}

pub(super) struct Window {
    body: String,
    cursor: usize,
    position: usize,
    has_more: bool,
}

impl Window {
    pub(super) fn new(cursor: usize) -> Self {
        Self {
            body: String::new(),
            cursor,
            position: 0,
            has_more: false,
        }
    }

    pub(super) fn push(&mut self, text: &str) -> bool {
        if self.has_more {
            return false;
        }
        for character in text.chars() {
            if self.position == MAX_CONVERSATION_READ_CURSOR
                || self.body.len() + character.len_utf8() > BODY_BYTES
            {
                self.has_more = true;
                return false;
            }
            if self.position >= self.cursor {
                self.body.push(character);
            }
            self.position += 1;
        }
        true
    }

    pub(super) fn finish(self, mut header: String) -> Page {
        if header.len() > HEADER_BYTES {
            header.truncate(header.floor_char_boundary(HEADER_BYTES - CLIPPED_HEADER.len()));
            header.push_str(CLIPPED_HEADER);
        }
        header.push_str(SEPARATOR);
        header.push_str(&self.body);
        let next_cursor = if self.cursor >= MAX_CONVERSATION_READ_CURSOR
            || (self.has_more && self.position == MAX_CONVERSATION_READ_CURSOR)
        {
            header.push_str(if self.body.is_empty() {
                READ_LIMIT.trim_start()
            } else {
                READ_LIMIT
            });
            None
        } else if self.has_more {
            Some(self.position)
        } else {
            if self.body.is_empty() {
                header.push_str(END_OF_CONVERSATION);
            }
            None
        };
        Page {
            content: header,
            next_cursor,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_text_bounds_header_body_and_continuation_together() {
        let mut window = Window::new(0);
        assert!(!window.push(&"a".repeat(BODY_BYTES + 1)));
        let output = window.finish("🦊".repeat(HEADER_BYTES)).into_tool_text();
        assert!(output.len() <= MAX_RESULT_BYTES);
        assert!(output.ends_with(&format!("{CONTINUATION_PREFIX}{BODY_BYTES}]")));

        let mut window = Window::new(0);
        assert!(window.push("terminal"));
        assert_eq!(
            window.finish("header\n".into()).into_tool_text(),
            "header\n---\nterminal"
        );
    }
}
