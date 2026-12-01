//! Bounded disclosures (REQ-CONV-025): which `<details>` envelopes are accepted,
//! as the web's `markdown-disclosures` recognizes them, and a source in which
//! they are marked, so that one parse of it sees every part with the same
//! definitions and footnotes.

use std::collections::HashMap;
use std::ops::Range;

use pulldown_cmark::{Event, Parser, Tag, TagEnd};

use crate::marks::Marks;

/// Around an accepted envelope's parts, as a paragraph of its own.
pub(crate) struct Marked {
    pub source: String,
    pub marker: char,
    pub hard_break: char,
    pub escape: char,
    pub space: char,
    /// Whether each envelope is open, in order.
    pub open: Vec<bool>,
}

/// Finding blocks may parse this many times the message, and at least
/// `MIN_WORK` bytes. A message that would take more shows its tags as source.
const WORK_PER_BYTE: usize = 32;
const MIN_WORK: usize = 1024 * 1024;

/// Before a summary's text, so that it cannot begin a block.
pub(crate) const SUMMARY_PREFIX: char = ',';

impl Marked {
    /// Text of the marked source as the message has it.
    pub(crate) fn clean(&self, text: &str) -> String {
        if !text.contains([self.escape, self.hard_break, self.space]) {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if c == self.hard_break || c == self.space {
                out.push(' ');
            } else if c == self.escape {
                // Where the parser has kept the backslash, as in code.
                chars.next_if_eq(&'\\');
            } else if c == '\\' {
                let mut ahead = chars.clone();
                let escaped = ahead.next().is_some_and(|c| c.is_ascii_punctuation())
                    && ahead.next() == Some(self.escape);
                if !escaped {
                    out.push(c);
                }
            } else {
                out.push(c);
            }
        }
        out
    }
}

/// `None` when the source has no tag to interpret, or every character that could
/// mark it.
pub(crate) fn mark(source: &str, marks: &mut Marks) -> Option<Marked> {
    let candidates = candidates(source);
    if candidates.is_empty() {
        return None;
    }
    let tags = Recognizer::new(source, &candidates).run()?;
    if tags.is_empty() {
        return None;
    }
    let (marker, hard_break) = (marks.take()?, marks.take()?);
    let (escape_mark, space) = (marks.take()?, marks.take()?);
    let accepted = accept(source, &tags);
    let mut out = String::with_capacity(source.len() + tags.len() * 8);
    let mut cursor = 0;
    let mut tag = tags.iter().peekable();
    let mut copy = |out: &mut String, part: Range<usize>| {
        while tag.next_if(|tag| tag.range.start < part.start).is_some() {}
        let mut at = part.start;
        while let Some(tag) = tag.next_if(|tag| tag.range.start < part.end) {
            out.push_str(source.get(at..tag.range.start).unwrap_or_default());
            escape(
                out,
                source.get(tag.range.clone()).unwrap_or_default(),
                escape_mark,
                space,
            );
            at = tag.range.end;
        }
        out.push_str(source.get(at..part.end).unwrap_or_default());
    };
    for frame in &accepted {
        copy(&mut out, cursor..frame.range.start);
        out.extend(["\n\n", marker.encode_utf8(&mut [0; 4]), "\n\n"]);
        let mut summary = String::new();
        copy(&mut summary, frame.summary.clone());
        out.push(SUMMARY_PREFIX);
        push_phrasing(&mut out, &summary, hard_break);
        out.extend(["\n\n", marker.encode_utf8(&mut [0; 4]), "\n\n"]);
        copy(&mut out, frame.body.clone());
        out.extend(["\n\n", marker.encode_utf8(&mut [0; 4]), "\n\n"]);
        cursor = frame.range.end;
    }
    copy(&mut out, cursor..source.len());
    Some(Marked {
        source: out,
        marker,
        hard_break,
        escape: escape_mark,
        space,
        open: accepted.iter().map(|frame| frame.open).collect(),
    })
}

/// A rejected tag is literal text. Each escape is marked, on the side away from
/// the tag's ends, since emphasis beside the tag depends on what it begins and
/// ends with. Its lines are still lines: a `>` that begins one is a quote's. The
/// parser would drop spaces beside a line ending, so they are marks.
fn escape(out: &mut String, tag: &str, mark: char, space: char) {
    let mut lines = tag.split('\n').enumerate().peekable();
    while let Some((number, line)) = lines.next() {
        let mut text = line;
        if number > 0 {
            out.push('\n');
            text = line.trim_start_matches(' ');
            let indent = line.len() - text.len();
            // Other lines may begin a block, which their indent is part of.
            let word = text.starts_with(|c: char| c.is_ascii_alphabetic());
            out.extend(std::iter::repeat_n(if word { space } else { ' ' }, indent));
            if let Some(rest) = text.strip_prefix('>') {
                out.push('>');
                text = rest;
            }
        }
        let kept = if lines.peek().is_some() {
            text.trim_end_matches(' ')
        } else {
            text
        };
        for (at, c) in kept.char_indices() {
            if number == 0 && at == 0 {
                out.extend(['\\', c, mark]);
            } else if c.is_ascii_punctuation() {
                out.extend([mark, '\\', c]);
            } else {
                out.push(c);
            }
        }
        out.extend(std::iter::repeat_n(space, text.len() - kept.len()));
    }
}

/// A summary is phrasing on one line: a line ending is a space, or a hard break.
fn push_phrasing(out: &mut String, summary: &str, hard_break: char) {
    let mut lines = summary.split('\n').peekable();
    while let Some(line) = lines.next() {
        if lines.peek().is_none() {
            out.push_str(line);
            break;
        }
        let trimmed = line.trim_end_matches([' ', '\t']);
        let slashes = line.bytes().rev().take_while(|b| *b == b'\\').count();
        if line.ends_with("  ") {
            out.push_str(trimmed);
            out.push(hard_break);
        } else if slashes % 2 == 1 {
            out.push_str(line.strip_suffix('\\').unwrap_or(line));
            out.push(hard_break);
        } else {
            out.push_str(trimmed);
            out.push(' ');
        }
        if let Some(next) = lines.peek_mut() {
            *next = next.trim_start_matches([' ', '\t']);
        }
    }
}

/// Where each `<details`, `</details`, `<summary` or `</summary` starts, and
/// where its name ends.
fn candidates(source: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    for (start, _) in source.match_indices('<') {
        let rest = source.get(start + 1..).unwrap_or_default();
        let name = rest.strip_prefix('/').unwrap_or(rest);
        let prefix = rest.len() - name.len();
        let matches = |word: &str| {
            name.get(..word.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(word))
        };
        if !matches("details") && !matches("summary") {
            continue;
        }
        let after = name.get(7..).and_then(|rest| rest.chars().next());
        if after.is_some_and(|c| c == '/' || c == '>' || is_js_space(c)) {
            found.push((start, start + 1 + prefix + 7));
        }
    }
    found
}

/// JavaScript's `\s`.
fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Admission {
    RootFlow,
    Inline,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Details,
    Summary,
}

#[derive(Clone, Copy)]
struct Grammar {
    kind: Kind,
    closing: bool,
    open: bool,
}

struct FoundTag {
    range: Range<usize>,
    admission: Admission,
    /// `None` when the tag's syntax is not valid.
    grammar: Option<Grammar>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LexicalPhase {
    SummaryOpen,
    Summary,
    Body,
}

struct Recognizer<'a> {
    source: &'a str,
    candidates: &'a [(usize, usize)],
    tags: Vec<FoundTag>,
    frames: Vec<(Admission, LexicalPhase)>,
    in_summary: bool,
    inline: Inline<'a>,
    newlines: Vec<usize>,
    pipes: Vec<usize>,
    /// The paragraph the last tag was in, which the rest of its line belongs to.
    horizon: Range<usize>,
    /// Bytes that may still be parsed to find blocks.
    budget: usize,
}

/// A root block that can hold tags.
enum Next {
    /// A tag at the start of root flow.
    Marker(usize),
    Paragraph(Range<usize>),
    End,
}

impl<'a> Recognizer<'a> {
    fn new(source: &'a str, candidates: &'a [(usize, usize)]) -> Self {
        Self {
            source,
            candidates,
            tags: Vec::new(),
            frames: Vec::new(),
            in_summary: false,
            inline: Inline::new(source, candidates),
            newlines: positions(source, b'\n'),
            pipes: positions(source, b'|'),
            horizon: 0..0,
            budget: source.len().saturating_mul(WORK_PER_BYTE).max(MIN_WORK),
        }
    }

    /// The tags, or `None` when finding them takes too much work.
    fn run(mut self) -> Option<Vec<FoundTag>> {
        let mut cursor = 0;
        loop {
            if self.in_summary {
                // A summary is phrasing to the end of the message.
                let end = self.source.len();
                let Some(tag) = self.inline.next_tag(cursor, end) else {
                    break;
                };
                cursor = self.add(tag, end, Admission::Inline);
                continue;
            }
            match self.next_root(cursor)? {
                Next::End => break,
                Next::Marker(tag) => {
                    cursor = self.add(tag, self.source.len(), Admission::RootFlow);
                }
                Next::Paragraph(range) => {
                    self.horizon = range.clone();
                    cursor = self.paragraph(range);
                }
            }
        }
        Some(self.tags)
    }

    /// Every tag in a paragraph, until one ends a root envelope: after that the
    /// rest of the line is root flow again.
    fn paragraph(&mut self, range: Range<usize>) -> usize {
        let mut cursor = range.start;
        while let Some(tag) = self.inline.next_tag(cursor, range.end) {
            let before = self.frames.len();
            let root = self
                .frames
                .last()
                .is_some_and(|(admission, _)| *admission == Admission::RootFlow);
            cursor = self.add(tag, range.end, Admission::Inline);
            if (root && self.frames.len() < before) || self.in_summary {
                return cursor;
            }
        }
        range.end
    }

    fn add(&mut self, start: usize, native_end: usize, admission: Admission) -> usize {
        let name_end = self
            .candidates
            .binary_search_by_key(&start, |(start, _)| *start)
            .ok()
            .and_then(|at| self.candidates.get(at))
            .map_or(start + 1, |(_, end)| *end);
        let limit = native_end.min(self.inline.blank_after(start));
        let (end, grammar) = self.inline.tag(start, name_end, limit);
        if let Some(grammar) = grammar {
            if grammar.kind == Kind::Details {
                if grammar.closing {
                    self.frames.pop();
                } else {
                    self.frames.push((admission, LexicalPhase::SummaryOpen));
                }
            } else if let Some((_, phase)) = self.frames.last_mut() {
                if !grammar.closing && *phase == LexicalPhase::SummaryOpen {
                    *phase = LexicalPhase::Summary;
                } else if grammar.closing && *phase == LexicalPhase::Summary {
                    *phase = LexicalPhase::Body;
                }
            }
        }
        self.in_summary = self.frames.last() == Some(&(Admission::RootFlow, LexicalPhase::Summary));
        self.tags.push(FoundTag {
            range: start..end,
            admission,
            grammar,
        });
        end
    }

    /// The first root block from `cursor` that is a tag or a paragraph with one.
    /// The text is parsed in windows that double while they hold neither, so that
    /// all of them together are at most a few times the message. `None` when the
    /// budget is spent.
    fn next_root(&mut self, mut cursor: usize) -> Option<Next> {
        'cursor: loop {
            let first = self
                .candidates
                .partition_point(|(start, _)| *start < cursor);
            let Some(next) = self.candidates.get(first).map(|(start, _)| *start) else {
                return Some(Next::End);
            };
            if let Some(marker) = self.marker_at(cursor) {
                return Some(Next::Marker(marker));
            }
            if self.horizon.contains(&cursor) && self.is_paragraph(cursor, next)? {
                return Some(Next::Paragraph(cursor..self.horizon.end));
            }
            let mut from = cursor;
            let mut size = next - cursor + 256;
            loop {
                let end = self.line_end(from.saturating_add(size));
                let whole = end == self.source.len();
                let blocks = self.parse(from..end)?;
                let mut settled = from;
                for (range, kind) in blocks {
                    let range = from + range.start..from + range.end;
                    let rest = self.source.get(range.end..end).unwrap_or_default();
                    if !whole && rest.trim().is_empty() {
                        break;
                    }
                    // The web reads a definition's title over the lines of any block.
                    if let Some(title_end) = self.definitions_end(settled, range.start) {
                        cursor = title_end;
                        continue 'cursor;
                    }
                    match kind {
                        Root::Html => {
                            let text = self.source.get(range.clone()).unwrap_or_default();
                            let start = range.end - text.trim_start().len();
                            if self.is_candidate(start) {
                                return Some(Next::Marker(start));
                            }
                        }
                        Root::Paragraph => {
                            let at = self
                                .candidates
                                .partition_point(|(start, _)| *start < range.start);
                            let holds = self.candidates.get(at);
                            if holds.is_some_and(|(start, _)| *start < range.end) {
                                return Some(Next::Paragraph(range));
                            }
                        }
                        Root::Opaque => {}
                    }
                    settled = range.end;
                }
                if whole {
                    return Some(Next::End);
                }
                // Blocks that are settled need not be parsed again.
                if settled > from && self.starts_line(settled) {
                    from = settled;
                }
                size = size.saturating_mul(2);
            }
        }
    }

    fn parse(&mut self, range: Range<usize>) -> Option<Vec<(Range<usize>, Root)>> {
        self.budget = self.budget.checked_sub(range.len())?;
        Some(root_blocks(self.source.get(range)?))
    }

    /// A tag that root flow begins with, after blank lines and up to three spaces.
    fn marker_at(&self, cursor: usize) -> Option<usize> {
        let mut columns = 0;
        let mut at = cursor;
        loop {
            match self.inline.at(at)? {
                b'\n' => columns = 0,
                b' ' => columns += 1,
                b'\t' => columns += 4,
                _ => return (columns <= 3 && self.is_candidate(at)).then_some(at),
            }
            at += 1;
        }
    }

    /// Whether the rest of a line continues as a paragraph: what it begins with
    /// decides, so only the text up to the next tag is parsed.
    fn is_paragraph(&mut self, cursor: usize, next: usize) -> Option<bool> {
        let line = self.line_end(cursor);
        let text = self.source.get(cursor..line.min(next))?;
        let pipe = next_at(&self.pipes, cursor);
        if text.trim().is_empty() || pipe.is_some_and(|pipe| pipe < line) {
            return Some(false);
        }
        self.budget = self.budget.checked_sub(text.len())?;
        // More text follows, so nothing here is a whole line.
        let blocks = root_blocks(&format!("{text}x"));
        Some(matches!(blocks.first(), Some((_, Root::Paragraph))))
    }

    /// Where the definitions from `from` end, when that is after `block`.
    fn definitions_end(&mut self, from: usize, block: usize) -> Option<usize> {
        let mut at = from;
        loop {
            let rest = self.source.get(at..)?;
            at += rest.len() - rest.trim_start().len();
            if self.inline.at(at) != Some(b'[') {
                return None;
            }
            at = self.inline.definition(at)?;
            if at > block {
                return Some(at);
            }
        }
    }

    fn is_candidate(&self, at: usize) -> bool {
        self.candidates
            .binary_search_by_key(&at, |(start, _)| *start)
            .is_ok()
    }

    fn starts_line(&self, at: usize) -> bool {
        at == 0 || self.source.as_bytes().get(at - 1) == Some(&b'\n')
    }

    /// Where the next line starts.
    fn line_end(&self, at: usize) -> usize {
        next_at(&self.newlines, at).map_or(self.source.len(), |newline| newline + 1)
    }
}

/// The first of the sorted positions that is not before `at`.
fn next_at(positions: &[usize], at: usize) -> Option<usize> {
    let next = positions.partition_point(|position| *position < at);
    positions.get(next).copied()
}

fn positions(source: &str, byte: u8) -> Vec<usize> {
    let found = source.bytes().enumerate().filter(|(_, b)| *b == byte);
    found.map(|(at, _)| at).collect()
}

enum Root {
    Html,
    Paragraph,
    /// Owns its contents: code, containers, tables, headings that begin with `#`.
    Opaque,
}

fn root_blocks(window: &str) -> Vec<(Range<usize>, Root)> {
    let mut blocks = Vec::new();
    let mut depth = 0usize;
    for (event, range) in Parser::new_ext(window, crate::build::OPTIONS).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if depth == 0 {
                    let atx = window
                        .get(range.clone())
                        .is_some_and(|text| text.trim_start().starts_with('#'));
                    let kind = match tag {
                        Tag::HtmlBlock => Root::Html,
                        Tag::Paragraph => Root::Paragraph,
                        Tag::Heading { .. } if !atx => Root::Paragraph,
                        Tag::Heading { .. }
                        | Tag::BlockQuote(_)
                        | Tag::CodeBlock(_)
                        | Tag::List(_)
                        | Tag::Item
                        | Tag::FootnoteDefinition(_)
                        | Tag::DefinitionList
                        | Tag::DefinitionListTitle
                        | Tag::DefinitionListDefinition
                        | Tag::Table(_)
                        | Tag::TableHead
                        | Tag::TableRow
                        | Tag::TableCell
                        | Tag::Emphasis
                        | Tag::Strong
                        | Tag::Strikethrough
                        | Tag::Superscript
                        | Tag::Subscript
                        | Tag::Link { .. }
                        | Tag::Image { .. }
                        | Tag::MetadataBlock(_) => Root::Opaque,
                    };
                    blocks.push((range, kind));
                }
                depth += 1;
            }
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::BlockQuote(_)
                | TagEnd::CodeBlock
                | TagEnd::HtmlBlock
                | TagEnd::List(_)
                | TagEnd::Item
                | TagEnd::FootnoteDefinition
                | TagEnd::DefinitionList
                | TagEnd::DefinitionListTitle
                | TagEnd::DefinitionListDefinition
                | TagEnd::Table
                | TagEnd::TableHead
                | TagEnd::TableRow
                | TagEnd::TableCell
                | TagEnd::Emphasis
                | TagEnd::Strong
                | TagEnd::Strikethrough
                | TagEnd::Superscript
                | TagEnd::Subscript
                | TagEnd::Link
                | TagEnd::Image
                | TagEnd::MetadataBlock(_),
            ) => depth = depth.saturating_sub(1),
            Event::Rule if depth == 0 => blocks.push((range, Root::Opaque)),
            Event::Rule
            | Event::Text(_)
            | Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Html(_)
            | Event::InlineHtml(_)
            | Event::FootnoteReference(_)
            | Event::SoftBreak
            | Event::HardBreak
            | Event::TaskListMarker(_) => {}
        }
    }
    blocks
}

/// The web's inline tokenizer, as far as it decides which tags are owned by
/// code, escapes, HTML, or a link's destination, title or label.
struct Inline<'a> {
    source: &'a str,
    bytes: &'a [u8],
    candidates: &'a [(usize, usize)],
    /// Where each run of backticks starts, by its length.
    backticks: HashMap<usize, Vec<usize>>,
    /// Where each double and each single quote is.
    quotes: [Vec<usize>; 2],
    /// Where each line of only blanks starts.
    blanks: Vec<usize>,
    /// For a title's closing that was looked for and not found: from where.
    missing: HashMap<&'static str, usize>,
    /// Where each terminator that was looked for is. A search for the next one
    /// would read the rest of the message again for each that lies past a limit.
    terminators: HashMap<&'static str, Vec<usize>>,
}

impl<'a> Inline<'a> {
    fn new(source: &'a str, candidates: &'a [(usize, usize)]) -> Self {
        let bytes = source.as_bytes();
        let mut backticks: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut at = 0;
        while let Some(byte) = bytes.get(at) {
            if *byte == b'`' {
                let length = run(bytes, at, b'`');
                backticks.entry(length).or_default().push(at);
                at += length;
            } else {
                at += 1;
            }
        }
        let mut blanks = Vec::new();
        let mut start = 0;
        for line in source.split('\n') {
            if line.bytes().all(|b| b == b' ' || b == b'\t') {
                blanks.push(start);
            }
            start += line.len() + 1;
        }
        Self {
            source,
            bytes,
            candidates,
            backticks,
            quotes: [positions(source, b'"'), positions(source, b'\'')],
            blanks,
            missing: HashMap::new(),
            terminators: HashMap::new(),
        }
    }

    fn at(&self, at: usize) -> Option<u8> {
        self.bytes.get(at).copied()
    }

    /// The start of the next blank line, or the end.
    fn blank_after(&self, at: usize) -> usize {
        let next = self.blanks.partition_point(|start| *start <= at);
        self.blanks.get(next).copied().unwrap_or(self.bytes.len())
    }

    /// The first tag from `start` that nothing else owns.
    fn next_tag(&mut self, start: usize, end: usize) -> Option<usize> {
        let mut candidate = self.candidates.partition_point(|(at, _)| *at < start);
        let mut brackets: Vec<bool> = Vec::new();
        // Links do not nest: a `[` below this is inert once a link has closed.
        let mut inert = 0;
        let mut at = start;
        while at < end {
            while self.candidates.get(candidate).is_some_and(|(c, _)| *c < at) {
                candidate += 1;
            }
            let next = self.candidates.get(candidate)?.0;
            if next >= end {
                return None;
            }
            if next == at {
                return Some(at);
            }
            at = match self.at(at)? {
                b'\\' if self.at(at + 1).is_some_and(|b| b.is_ascii_punctuation()) => at + 2,
                b'`' => self.code(at, end),
                b'<' => self.html(at, end).unwrap_or(at + 1),
                b'!' if self.at(at + 1) == Some(b'[') => {
                    brackets.push(true);
                    at + 2
                }
                b'[' => {
                    brackets.push(false);
                    at + 1
                }
                b']' => match brackets.pop() {
                    Some(image) if image || brackets.len() >= inert => {
                        if !image {
                            inert = brackets.len();
                        }
                        self.link_end(at + 1, end)
                    }
                    Some(_) | None => at + 1,
                },
                _ => at + 1,
            };
        }
        None
    }

    fn code(&self, at: usize, end: usize) -> usize {
        let length = run(self.bytes, at, b'`');
        let closes = self.backticks.get(&length).and_then(|starts| {
            let next = starts.partition_point(|start| *start <= at);
            starts.get(next).copied()
        });
        match closes {
            Some(close) if close + length <= end => close + length,
            Some(_) | None => at + length,
        }
    }

    /// After a link's closing bracket: past its resource or label, if it has one.
    fn link_end(&mut self, at: usize, end: usize) -> usize {
        match self.at(at) {
            Some(b'(') => self.resource(at, end).unwrap_or(at),
            Some(b'[') => self.label(at, end).unwrap_or(at),
            Some(_) | None => at,
        }
    }

    /// The end of a definition, whose title may be on any lines, as the
    /// web recognizes it.
    fn definition(&mut self, at: usize) -> Option<usize> {
        let end = self.bytes.len();
        let label = self.label(at, end)?;
        if self.at(label) != Some(b':') || label == at + 2 {
            return None;
        }
        let destination = self.spaces(label + 1, end);
        let url = self.destination(destination, end)?;
        let after = self.spaces(url, end);
        if after > url {
            if let Some(title) = self.title(after, end) {
                let line = self.line_rest(title, end);
                if line.is_some() {
                    return line;
                }
            }
        }
        self.line_rest(url, end)
    }

    /// The end of the line, when only blanks are left on it.
    fn line_rest(&self, at: usize, end: usize) -> Option<usize> {
        let mut next = at;
        while next < end && matches!(self.at(next), Some(b' ' | b'\t')) {
            next += 1;
        }
        (next >= end || self.at(next) == Some(b'\n')).then_some(next)
    }

    fn label(&self, at: usize, end: usize) -> Option<usize> {
        let mut seen = false;
        let mut next = at + 1;
        for _ in 0..1000 {
            if next >= end {
                return None;
            }
            match self.at(next)? {
                b'[' => return None,
                b']' => return (seen || next == at + 1).then_some(next + 1),
                b'\\'
                    if self
                        .at(next + 1)
                        .is_some_and(|b| matches!(b, b'[' | b'\\' | b']')) =>
                {
                    seen = true;
                    next += 2;
                }
                b => {
                    seen |= !is_space(b);
                    next += 1;
                }
            }
        }
        None
    }

    fn resource(&mut self, at: usize, end: usize) -> Option<usize> {
        let mut next = self.spaces(at + 1, end);
        if self.at(next) == Some(b')') && next < end {
            return Some(next + 1);
        }
        next = self.destination(next, end)?;
        let after = self.spaces(next, end);
        if after > next {
            if let Some(title) = self.title(after, end) {
                next = self.spaces(title, end);
            } else {
                next = after;
            }
        } else {
            next = after;
        }
        (next < end && self.at(next) == Some(b')')).then_some(next + 1)
    }

    fn destination(&self, at: usize, end: usize) -> Option<usize> {
        let mut next = at;
        if self.at(at) == Some(b'<') {
            next += 1;
            while next < end {
                match self.at(next)? {
                    b'>' => return Some(next + 1),
                    b'<' | b'\n' => return None,
                    b'\\'
                        if self
                            .at(next + 1)
                            .is_some_and(|b| matches!(b, b'<' | b'>' | b'\\')) =>
                    {
                        next += 2;
                    }
                    _ => next += 1,
                }
            }
            return None;
        }
        let mut depth = 0;
        while next < end {
            match self.at(next)? {
                b if is_space(b) || b.is_ascii_control() => break,
                b'(' if depth < 32 => {
                    depth += 1;
                    next += 1;
                }
                b'(' => return None,
                b')' if depth == 0 => break,
                b')' => {
                    depth -= 1;
                    next += 1;
                }
                b'\\'
                    if self
                        .at(next + 1)
                        .is_some_and(|b| matches!(b, b'(' | b')' | b'\\')) =>
                {
                    next += 2;
                }
                _ => next += 1,
            }
        }
        (next > at && depth == 0).then_some(next)
    }

    fn title(&mut self, at: usize, end: usize) -> Option<usize> {
        let (close, name) = match self.at(at)? {
            b'"' => (b'"', "title\""),
            b'\'' => (b'\'', "title'"),
            b'(' => (b')', "title("),
            _ => return None,
        };
        if self.missing.get(name).is_some_and(|from| *from <= at) {
            return None;
        }
        let mut next = at + 1;
        while next < end {
            let byte = self.at(next)?;
            if byte == close {
                return Some(next + 1);
            }
            if byte == b'(' && close == b')' {
                return None;
            }
            let escapes =
                byte == b'\\' && self.at(next + 1).is_some_and(|b| b == close || b == b'\\');
            next += if escapes { 2 } else { 1 };
        }
        if end == self.bytes.len() {
            self.missing.insert(name, at);
        }
        None
    }

    fn spaces(&self, at: usize, end: usize) -> usize {
        let mut next = at;
        while next < end && self.at(next).is_some_and(is_space) {
            next += 1;
        }
        next
    }

    /// Past an autolink, comment, instruction, declaration, CDATA or other tag.
    fn html(&mut self, at: usize, end: usize) -> Option<usize> {
        let rest = self.source.get(at..end)?;
        for (open, close) in [
            ("<!-->", ""),
            ("<!--->", ""),
            ("<!--", "-->"),
            ("<![CDATA[", "]]>"),
            ("<?", "?>"),
        ] {
            if rest.starts_with(open) {
                if close.is_empty() {
                    return Some(at + open.len());
                }
                return self.find(close, at + open.len(), end);
            }
        }
        match self.at(at + 1)? {
            b'!' => {
                if !self.at(at + 2)?.is_ascii_alphabetic() {
                    return None;
                }
                self.find(">", at + 2, end)
            }
            b'/' => {
                if !self.at(at + 2)?.is_ascii_alphabetic() {
                    return None;
                }
                let name = self.name(at + 2, end);
                let close = self.spaces(name, end);
                (close < end && self.at(close) == Some(b'>')).then_some(close + 1)
            }
            b if b.is_ascii_alphabetic() => {
                self.autolink(at, end).or_else(|| self.open_tag(at, end))
            }
            _ => self.autolink(at, end),
        }
    }

    fn find(&mut self, close: &'static str, from: usize, end: usize) -> Option<usize> {
        let source = self.source;
        let starts = self
            .terminators
            .entry(close)
            .or_insert_with(|| source.match_indices(close).map(|(at, _)| at).collect());
        let next = starts.partition_point(|start| *start < from);
        let found = starts.get(next)? + close.len();
        (found <= end).then_some(found)
    }

    fn name(&self, at: usize, end: usize) -> usize {
        let mut next = at;
        while next < end
            && self
                .at(next)
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            next += 1;
        }
        next
    }

    fn autolink(&self, at: usize, end: usize) -> Option<usize> {
        let mut next = at + 1;
        let mut scheme = None;
        let mut email = false;
        while next < end {
            match self.at(next)? {
                b'>' => {
                    let linked = scheme.is_some() || (email && next > at + 2);
                    return linked.then_some(next + 1);
                }
                b':' if scheme.is_none() && !email => {
                    let text = self.bytes.get(at + 1..next)?;
                    let valid = (2..=32).contains(&text.len())
                        && text.first().is_some_and(u8::is_ascii_alphabetic)
                        && text
                            .iter()
                            .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(b));
                    if !valid {
                        return None;
                    }
                    scheme = Some(next);
                }
                b'@' if scheme.is_none() => email = true,
                b if b <= b' ' || b == b'<' || b == 0x7f => return None,
                b if scheme.is_none() && !b.is_ascii() => return None,
                _ => {}
            }
            next += 1;
        }
        None
    }

    fn open_tag(&mut self, at: usize, end: usize) -> Option<usize> {
        let mut next = self.name(at + 1, end);
        loop {
            let spaced = self.spaces(next, end);
            if spaced >= end {
                return None;
            }
            match self.at(spaced)? {
                b'>' => return Some(spaced + 1),
                b'/' => return (self.at(spaced + 1) == Some(b'>')).then_some(spaced + 2),
                b if spaced > next && (b.is_ascii_alphabetic() || b == b':' || b == b'_') => {
                    next = self.attribute(spaced, end)?;
                }
                _ => return None,
            }
        }
    }

    fn attribute(&mut self, at: usize, end: usize) -> Option<usize> {
        let mut next = at + 1;
        while next < end
            && self
                .at(next)
                .is_some_and(|b| b.is_ascii_alphanumeric() || b"-.:_".contains(&b))
        {
            next += 1;
        }
        let equals = self.spaces(next, end);
        if self.at(equals) != Some(b'=') || equals >= end {
            return Some(next);
        }
        let value = self.spaces(equals + 1, end);
        match self.at(value)? {
            b'"' => self.find("\"", value + 1, end),
            b'\'' => self.find("'", value + 1, end),
            _ => {
                let mut close = value;
                while close < end
                    && self
                        .at(close)
                        .is_some_and(|b| !is_space(b) && !b"\"'`=<>/".contains(&b))
                {
                    close += 1;
                }
                (close > value).then_some(close)
            }
        }
    }

    /// The web's `tagGrammar`: where the tag ends, and what it is if it is valid.
    fn tag(&mut self, start: usize, name_end: usize, limit: usize) -> (usize, Option<Grammar>) {
        let closing = self.at(start + 1) == Some(b'/');
        let kind = match self.at(start + 1 + usize::from(closing)) {
            Some(b'd' | b'D') => Kind::Details,
            Some(_) | None => Kind::Summary,
        };
        let space = |b: u8| matches!(b, b'\t' | b'\n' | b'\r' | 0x0c | b' ');
        let mut at = name_end;
        let mut open = false;
        let byte = |at: usize| {
            if at < limit {
                self.bytes.get(at).copied()
            } else {
                None
            }
        };
        let skip = |mut at: usize| {
            while byte(at).is_some_and(space) {
                at += 1;
            }
            at
        };
        let valid = |at: usize, open: bool| {
            (
                at + 1,
                Some(Grammar {
                    kind,
                    closing,
                    open,
                }),
            )
        };
        if closing {
            at = skip(at);
            return if byte(at) == Some(b'>') {
                valid(at, false)
            } else {
                (at, None)
            };
        }
        while at < limit {
            if byte(at) == Some(b'>') {
                return valid(at, open);
            }
            if !byte(at).is_some_and(space) {
                return (at, None);
            }
            at = skip(at);
            if byte(at) == Some(b'>') {
                continue;
            }
            let begin = at;
            if !byte(at).is_some_and(|b| b.is_ascii_alphabetic() || b == b'_' || b == b':') {
                break;
            }
            at += 1;
            while byte(at).is_some_and(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b)) {
                at += 1;
            }
            let name_end = at;
            at = skip(at);
            if byte(at) == Some(b'=') {
                at = skip(at + 1);
                if let Some(quote @ (b'"' | b'\'')) = byte(at) {
                    let quotes = &self.quotes[usize::from(quote == b'\'')];
                    let next = quotes.partition_point(|quote| *quote <= at);
                    let Some(close) = quotes.get(next).filter(|close| **close < limit) else {
                        break;
                    };
                    at = close + 1;
                } else {
                    let value = at;
                    while byte(at).is_some_and(|b| !space(b) && !b"\"'`=<>".contains(&b)) {
                        at += 1;
                    }
                    if at == value {
                        break;
                    }
                }
            } else {
                at = name_end;
            }
            open |= self
                .bytes
                .get(begin..name_end)
                .is_some_and(|name| name.eq_ignore_ascii_case(b"open"));
        }
        (at, None)
    }
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n')
}

fn run(bytes: &[u8], at: usize, byte: u8) -> usize {
    bytes
        .get(at..)
        .unwrap_or_default()
        .iter()
        .take_while(|b| **b == byte)
        .count()
}

struct Accepted {
    range: Range<usize>,
    summary: Range<usize>,
    body: Range<usize>,
    open: bool,
}

#[derive(Clone)]
enum Phase {
    SummaryOpen,
    Summary { start: usize },
    Body { summary: Range<usize>, start: usize },
}

struct Frame {
    admission: Admission,
    start: usize,
    open_end: usize,
    open: bool,
    phase: Phase,
    /// The envelope's end and its body's.
    close: Option<(usize, usize)>,
    invalid: bool,
    children: Vec<usize>,
    opened_in_body: bool,
}

/// The web's `acceptFrames`.
fn accept(source: &str, tags: &[FoundTag]) -> Vec<Accepted> {
    let mut all: Vec<Frame> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    for tag in tags {
        let Some(grammar) = tag.grammar else { continue };
        let parent = open.last().copied();
        match (grammar.kind, grammar.closing) {
            (Kind::Details, false) => {
                let id = all.len();
                let opened_in_body = parent
                    .and_then(|at| all.get(at))
                    .is_none_or(|frame| matches!(frame.phase, Phase::Body { .. }));
                match parent.and_then(|at| all.get_mut(at)) {
                    Some(frame) => frame.children.push(id),
                    None => roots.push(id),
                }
                all.push(Frame {
                    admission: tag.admission,
                    start: tag.range.start,
                    open_end: tag.range.end,
                    open: grammar.open,
                    phase: Phase::SummaryOpen,
                    close: None,
                    invalid: false,
                    children: Vec::new(),
                    opened_in_body,
                });
                open.push(id);
            }
            (Kind::Details, true) => {
                if let Some(frame) = parent.and_then(|at| all.get_mut(at)) {
                    frame.close = Some((tag.range.end, tag.range.start));
                    open.pop();
                }
            }
            (Kind::Summary, closing) => {
                let Some(frame) = parent.and_then(|at| all.get_mut(at)) else {
                    continue;
                };
                match (&frame.phase, closing) {
                    (Phase::SummaryOpen, false) => {
                        let between = source.get(frame.open_end..tag.range.start);
                        let blank = between.is_some_and(|text| text.chars().all(is_js_space));
                        frame.invalid |= !frame.children.is_empty() || !blank;
                        frame.phase = Phase::Summary {
                            start: tag.range.end,
                        };
                    }
                    (Phase::Summary { start }, true) => {
                        frame.phase = Phase::Body {
                            summary: *start..tag.range.start,
                            start: tag.range.end,
                        };
                    }
                    (Phase::SummaryOpen | Phase::Summary { .. } | Phase::Body { .. }, _) => {
                        frame.invalid = true;
                    }
                }
            }
        }
    }
    let mut accepted = Vec::new();
    let mut todo: Vec<usize> = roots.into_iter().rev().collect();
    while let Some(frame) = todo.pop().and_then(|at| all.get(at)) {
        match (&frame.phase, frame.close) {
            (Phase::Body { summary, start }, Some((end, body_end))) => {
                let valid = frame.admission == Admission::RootFlow
                    && !frame.invalid
                    && frame.children.is_empty();
                if valid {
                    accepted.push(Accepted {
                        range: frame.start..end,
                        summary: summary.clone(),
                        body: *start..body_end,
                        open: frame.open,
                    });
                }
            }
            // An unclosed envelope may hold complete ones in its body.
            (Phase::Body { .. }, None) => {
                todo.extend(frame.children.iter().rev().copied().filter(|at| {
                    all.get(*at).is_some_and(|child| {
                        child.admission == Admission::RootFlow && child.opened_in_body
                    })
                }));
            }
            (Phase::SummaryOpen | Phase::Summary { .. }, _) => {}
        }
    }
    accepted
}
