use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd};

use crate::autolink;
use crate::model::{
    Alignment, Block, Document, Footnote, Item, Span, SpanTarget, Style, Table, Text,
};
use crate::notes;

/// Containers nested deeper than this are shown as source.
pub const MAX_DEPTH: usize = 64;

/// A message with a line that could open or continue more containers than this
/// is shown as source, whole: the parser's work is the product of depth and
/// lines, and it does its own nesting before `MAX_DEPTH` can apply.
pub const MAX_LINE_DEPTH: usize = 4 * MAX_DEPTH;

/// The parser reads the rest of the message again at each line that begins with
/// `[^`. A message for which that adds up to more bytes is shown as source.
pub const MAX_NOTE_RESCAN: usize = 128 * 1024 * 1024;

const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_FOOTNOTES);

/// Parses one text content block. `first_block_index` continues the message's
/// numbering from the block before it.
#[must_use]
pub fn parse(source: &str, first_block_index: u32) -> Document {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let source = source
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\0', "\u{fffd}");
    let mut blocks = if is_too_costly(&source) {
        vec![Block::Source(Text {
            string: source.trim_end().to_owned(),
            ..Text::default()
        })]
    } else {
        parse_blocks(&source)
    };

    let mut next = first_block_index;
    for block in &mut blocks {
        block.visit_texts(&mut |text| {
            if !text.string.is_empty() {
                text.block_index = Some(next);
                next = next.saturating_add(1);
            }
        });
    }
    Document {
        blocks,
        next_block_index: next,
    }
}

fn parse_blocks(source: &str) -> Vec<Block> {
    let mut events = read(source);
    let separated = notes::separate(source, |found| {
        for (event, _) in &events {
            if let Event::Start(Tag::FootnoteDefinition(label)) = event {
                found.insert(note_key(label));
            }
        }
    });
    let mut separator = None;
    if let Some((separated, used)) = &separated {
        events = read(separated);
        separator = Some(*used);
    }
    let source = separated.as_ref().map_or(source, |(text, _)| text.as_str());
    let mut builder = Builder {
        source,
        separator,
        numbers: number_footnotes(&events),
        frames: vec![Frame::Root(Vec::new())],
        leaf: None,
        table: None,
        footnotes: HashMap::new(),
        skipping: None,
        position: 0,
    };
    for (event, range) in events {
        builder.event(event, range);
    }
    builder.finish()
}

fn read(source: &str) -> Vec<(Event<'_>, Range<usize>)> {
    Parser::new_ext(source, OPTIONS)
        .into_offset_iter()
        .collect()
}

/// Whether the parser's time on this message would grow faster than its length.
fn is_too_costly(source: &str) -> bool {
    let mut rescan = 0usize;
    let mut start = 0;
    for line in source.split('\n') {
        let (depth, has_note) = line_cost(line);
        if has_note {
            rescan = rescan.saturating_add(source.len() - start);
        }
        if depth > MAX_LINE_DEPTH || rescan > MAX_NOTE_RESCAN {
            return true;
        }
        start += line.len() + 1;
    }
    false
}

/// How many containers a line could be inside: its leading quote, list and note
/// markers, and two columns of indentation for each list it could continue. And
/// whether `[^` begins it or follows its markers.
fn line_cost(line: &str) -> (usize, bool) {
    let mut depth = 0;
    let mut columns = 0;
    let mut has_note = false;
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        let space = rest.len() - trimmed.len();
        columns += rest
            .bytes()
            .take(space)
            .map(|b| if b == b'\t' { 4 } else { 1 })
            .sum::<usize>();
        has_note |= trimmed.starts_with("[^");
        let Some(length) = marker(trimmed) else { break };
        depth += 1;
        rest = trimmed.get(length..).unwrap_or_default();
    }
    // One column after each marker belongs to it.
    (depth + columns.saturating_sub(depth) / 2, has_note)
}

/// The length of the container marker the text begins with.
fn marker(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let ends = |at: usize| bytes.get(at).is_none_or(|b| matches!(b, b' ' | b'\t'));
    match bytes.first()? {
        b'>' => Some(1),
        b'-' | b'+' | b'*' => ends(1).then_some(1),
        b'0'..=b'9' => {
            let digits = bytes
                .iter()
                .take(10)
                .take_while(|b| b.is_ascii_digit())
                .count();
            let closed = matches!(bytes.get(digits), Some(b'.' | b')')) && ends(digits + 1);
            (digits < 10 && closed).then_some(digits + 1)
        }
        b'[' if bytes.get(1) == Some(&b'^') => {
            let close = text.find(']')?;
            (bytes.get(close + 1) == Some(&b':')).then_some(close + 2)
        }
        _ => None,
    }
}

/// Numbers footnotes in order of first reference: the body first, then the
/// referenced notes in turn. Text past `MAX_DEPTH` is source, so nothing in it
/// refers to a note or defines one.
fn number_footnotes(events: &[(Event<'_>, Range<usize>)]) -> HashMap<String, u32> {
    let mut ids: HashMap<String, usize> = HashMap::new();
    let mut id = |label: &str| {
        let next = ids.len();
        *ids.entry(note_key(label)).or_insert(next)
    };
    // By the definition they are in, or `None` for the body.
    let mut references: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    let mut open: Vec<usize> = Vec::new();
    let mut defined: HashSet<usize> = HashSet::new();
    // Open containers, the document included.
    let mut depth = 1;
    for (event, _) in events {
        match event {
            Event::Start(Tag::FootnoteDefinition(label)) => {
                depth += 1;
                let id = id(label);
                if depth <= MAX_DEPTH + 1 {
                    defined.insert(id);
                }
                open.push(id);
            }
            Event::End(TagEnd::FootnoteDefinition) => {
                depth -= 1;
                open.pop();
            }
            Event::Start(Tag::BlockQuote(_) | Tag::List(_)) => depth += 1,
            Event::End(TagEnd::BlockQuote(_) | TagEnd::List(_)) => depth -= 1,
            Event::FootnoteReference(label) if depth <= MAX_DEPTH + 1 => references
                .entry(open.last().copied())
                .or_default()
                .push(id(label)),
            Event::FootnoteReference(_)
            | Event::Start(_)
            | Event::End(_)
            | Event::Text(_)
            | Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Html(_)
            | Event::InlineHtml(_)
            | Event::SoftBreak
            | Event::HardBreak
            | Event::Rule
            | Event::TaskListMarker(_) => {}
        }
    }
    let mut numbers: HashMap<usize, u32> = HashMap::new();
    let mut queue: VecDeque<usize> = references.remove(&None).unwrap_or_default().into();
    while let Some(note) = queue.pop_front() {
        if numbers.contains_key(&note) || !defined.contains(&note) {
            continue;
        }
        let number = u32::try_from(numbers.len() + 1).unwrap_or(u32::MAX);
        numbers.insert(note, number);
        queue.extend(references.remove(&Some(note)).unwrap_or_default());
    }
    ids.into_iter()
        .filter_map(|(label, id)| Some((label, *numbers.get(&id)?)))
        .collect()
}

pub(crate) fn note_key(label: &str) -> String {
    label.to_lowercase()
}

enum Frame {
    Root(Vec<Block>),
    Quote(Vec<Block>),
    List {
        start: Option<u64>,
        items: Vec<Item>,
    },
    Item(Item),
    Footnote {
        key: String,
        blocks: Vec<Block>,
    },
}

enum LeafKind {
    Paragraph,
    Heading(u8),
    Code(Option<String>),
    Html,
    Cell,
}

struct Leaf {
    kind: LeafKind,
    /// Where the leaf's content begins in the source.
    start: usize,
    text: TextBuilder,
}

struct Builder<'a> {
    source: &'a str,
    /// A character added to the source, which is never shown.
    separator: Option<char>,
    numbers: HashMap<String, u32>,
    frames: Vec<Frame>,
    leaf: Option<Leaf>,
    table: Option<Table>,
    footnotes: HashMap<String, Vec<Block>>,
    /// Open tags inside a container past `MAX_DEPTH`, and that container's range.
    skipping: Option<(usize, Range<usize>)>,
    /// Source offset of the event being handled.
    position: usize,
}

impl Builder<'_> {
    /// Without the separator the source may have been given.
    fn clean(&self, text: &str) -> String {
        match self.separator {
            Some(separator) => text.replace(separator, ""),
            None => text.to_owned(),
        }
    }

    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        self.position = range.start;
        if let Some((open, _)) = &mut self.skipping {
            match event {
                Event::Start(_) => *open += 1,
                Event::End(_) => {
                    *open -= 1;
                    if *open == 0 {
                        self.end_skipping();
                    }
                }
                Event::Text(_)
                | Event::Code(_)
                | Event::InlineMath(_)
                | Event::DisplayMath(_)
                | Event::Html(_)
                | Event::InlineHtml(_)
                | Event::FootnoteReference(_)
                | Event::SoftBreak
                | Event::HardBreak
                | Event::Rule
                | Event::TaskListMarker(_) => {}
            }
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                let text = self.clean(&text);
                let verbatim = self
                    .leaf
                    .as_ref()
                    .is_some_and(|leaf| matches!(leaf.kind, LeafKind::Code(_) | LeafKind::Html));
                if verbatim {
                    self.text().push(&text, Piece::Text);
                } else {
                    // A line ending written as a character reference.
                    let text = text.replace("\r\n", " ").replace(['\r', '\n'], " ");
                    self.text().push(&text, Piece::Text);
                }
            }
            Event::Code(code) => {
                let code = self.clean(&code);
                let text = self.text();
                text.open(Style::CODE);
                text.push(&code, Piece::Other);
                text.close(Style::CODE);
            }
            Event::InlineHtml(html) | Event::Html(html) => {
                let html = self.clean(&html);
                self.text().push(&html, Piece::Other);
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.text().push(&text, Piece::Other);
            }
            Event::FootnoteReference(label) => {
                let number = self.numbers.get(&note_key(&label)).copied();
                let literal = format!("[^{}]", self.clean(&label));
                let text = self.text();
                match number {
                    Some(number) => text.push_note(number),
                    None => text.push(&literal, Piece::Other),
                }
            }
            Event::SoftBreak => self.text().push(" ", Piece::Text),
            Event::HardBreak => {
                let text = self.text();
                // An image's alternative text has no lines.
                if text.images.is_empty() {
                    text.push("\n", Piece::Other);
                }
            }
            Event::Rule => {
                self.end_leaf();
                self.push(Block::Rule);
            }
            Event::TaskListMarker(_) => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>, range: Range<usize>) {
        match tag {
            Tag::Paragraph => self.begin(LeafKind::Paragraph),
            Tag::Heading { level, .. } => self.begin(LeafKind::Heading(match level {
                HeadingLevel::H1 => 1,
                HeadingLevel::H2 => 2,
                HeadingLevel::H3 => 3,
                HeadingLevel::H4 => 4,
                HeadingLevel::H5 => 5,
                HeadingLevel::H6 => 6,
            })),
            Tag::CodeBlock(kind) => self.begin(LeafKind::Code(match kind {
                CodeBlockKind::Indented => None,
                CodeBlockKind::Fenced(info) => self
                    .clean(&info)
                    .split_whitespace()
                    .next()
                    .map(str::to_owned),
            })),
            Tag::HtmlBlock => self.begin(LeafKind::Html),
            Tag::BlockQuote(_) => self.open(Frame::Quote(Vec::new()), range),
            Tag::List(start) => self.open(
                Frame::List {
                    start,
                    items: Vec::new(),
                },
                range,
            ),
            Tag::Item => {
                // Items share their list's depth.
                self.end_leaf();
                self.frames.push(Frame::Item(Item {
                    task: None,
                    blocks: Vec::new(),
                }));
            }
            Tag::FootnoteDefinition(label) => {
                let key = note_key(&label);
                self.open(
                    Frame::Footnote {
                        key,
                        blocks: Vec::new(),
                    },
                    range,
                );
            }
            Tag::Table(alignments) => {
                self.end_leaf();
                self.table = Some(Table {
                    alignments: alignments.into_iter().map(alignment).collect(),
                    header: Vec::new(),
                    rows: Vec::new(),
                });
            }
            Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.rows.push(Vec::new());
                }
            }
            Tag::TableCell => self.begin(LeafKind::Cell),
            Tag::Emphasis => self.text().open(Style::EMPHASIS),
            Tag::Strong => self.text().open(Style::STRONG),
            Tag::Strikethrough => self.text().open(Style::STRIKETHROUGH),
            Tag::Link {
                link_type: LinkType::Email,
                dest_url,
                ..
            } => {
                let url = format!("mailto:{}", self.clean(&dest_url));
                self.text().open_link(&url);
            }
            Tag::Link { dest_url, .. } => {
                let url = self.clean(&dest_url);
                self.text().open_link(&url);
            }
            Tag::Image { dest_url, .. } => {
                let url = self.clean(&dest_url);
                self.text().open_image(&url);
            }
            Tag::TableHead
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph
            | TagEnd::Heading(_)
            | TagEnd::CodeBlock
            | TagEnd::HtmlBlock
            | TagEnd::TableCell => self.end_leaf(),
            TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::Item | TagEnd::FootnoteDefinition => {
                self.end_leaf();
                self.close();
            }
            TagEnd::Table => {
                if let Some(mut table) = self.table.take() {
                    let columns = table.alignments.len();
                    table.header.resize(columns, Text::default());
                    for row in &mut table.rows {
                        row.resize(columns, Text::default());
                    }
                    self.push(Block::Table(table));
                }
            }
            TagEnd::Emphasis => self.text().close(Style::EMPHASIS),
            TagEnd::Strong => self.text().close(Style::STRONG),
            TagEnd::Strikethrough => self.text().close(Style::STRIKETHROUGH),
            TagEnd::Link => self.text().close_link(),
            TagEnd::Image => self.text().close_image(),
            TagEnd::TableHead
            | TagEnd::TableRow
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    /// The open text, or a new paragraph: tight list items have no paragraph tag.
    fn text(&mut self) -> &mut TextBuilder {
        let start = self.position;
        &mut self
            .leaf
            .get_or_insert_with(|| Leaf {
                kind: LeafKind::Paragraph,
                start,
                text: TextBuilder::default(),
            })
            .text
    }

    fn begin(&mut self, kind: LeafKind) {
        self.end_leaf();
        self.leaf = Some(Leaf {
            kind,
            start: self.position,
            text: TextBuilder::default(),
        });
    }

    fn end_leaf(&mut self) {
        let Some(Leaf { kind, start, text }) = self.leaf.take() else {
            return;
        };
        match kind {
            LeafKind::Paragraph => {
                let mut text = text.finish();
                self.take_task_marker(&mut text, start);
                if !text.string.is_empty() {
                    self.push(Block::Paragraph(text));
                }
            }
            LeafKind::Heading(level) => {
                self.push(Block::Heading {
                    level,
                    text: text.finish(),
                });
            }
            LeafKind::Code(language) => {
                self.push(Block::Code {
                    language,
                    text: text.finish_verbatim(),
                });
            }
            LeafKind::Html => self.push(Block::Source(text.finish_verbatim())),
            LeafKind::Cell => {
                let text = text.finish();
                if let Some(table) = &mut self.table {
                    let columns = table.alignments.len();
                    let row = table.rows.last_mut().unwrap_or(&mut table.header);
                    if row.len() < columns {
                        row.push(text);
                    }
                }
            }
        }
    }

    /// A list item's leading paragraph may open with `[ ]` or `[x]`. Read here
    /// rather than by the parser so that headings and tables keep theirs, as on
    /// the web.
    fn take_task_marker(&mut self, text: &mut Text, start: usize) {
        let Some(Frame::Item(item)) = self.frames.last_mut() else {
            return;
        };
        let marker = self.source.as_bytes().get(start..start + 4);
        let Some(&[b'[', mark, b']', b' ' | b'\t' | b'\n']) = marker else {
            return;
        };
        let shown = text.string.as_bytes();
        let unstyled = text.spans.first().is_none_or(|span| span.start >= 4);
        let same = shown.first() == Some(&b'[')
            && shown.get(1) == Some(&mark)
            && shown.get(2) == Some(&b']')
            && shown.get(3).is_some_and(u8::is_ascii_whitespace);
        if !item.blocks.is_empty() || !unstyled || !same || !matches!(mark, b' ' | b'x' | b'X') {
            return;
        }
        item.task = Some(mark != b' ');
        text.string.drain(..4);
        for span in &mut text.spans {
            span.start -= 4;
            span.end -= 4;
        }
    }

    fn open(&mut self, frame: Frame, range: Range<usize>) {
        self.end_leaf();
        let depth = self
            .frames
            .iter()
            .filter(|frame| !matches!(frame, Frame::Item(_)))
            .count();
        if depth > MAX_DEPTH {
            self.skipping = Some((1, range));
        } else {
            self.frames.push(frame);
        }
    }

    fn end_skipping(&mut self) {
        let Some((_, range)) = self.skipping.take() else {
            return;
        };
        let string = self.source.get(range).unwrap_or_default().trim_end();
        self.push(Block::Source(Text {
            string: self.clean(string),
            ..Text::default()
        }));
    }

    fn close(&mut self) {
        match self.frames.pop() {
            Some(Frame::Quote(blocks)) => self.push(Block::Quote(blocks)),
            Some(Frame::List { start, items }) => self.push(Block::List { start, items }),
            Some(Frame::Item(item)) => match self.frames.last_mut() {
                Some(Frame::List { items, .. }) => items.push(item),
                Some(
                    Frame::Root(_) | Frame::Quote(_) | Frame::Item(_) | Frame::Footnote { .. },
                )
                | None => item.blocks.into_iter().for_each(|block| self.push(block)),
            },
            Some(Frame::Footnote { key, blocks }) => {
                self.footnotes.entry(key).or_insert(blocks);
            }
            Some(root @ Frame::Root(_)) => self.frames.push(root),
            None => {}
        }
    }

    fn push(&mut self, block: Block) {
        match self.frames.last_mut() {
            Some(Frame::Root(blocks) | Frame::Quote(blocks) | Frame::Footnote { blocks, .. }) => {
                blocks.push(block);
            }
            Some(Frame::Item(item)) => item.blocks.push(block),
            Some(Frame::List { items, .. }) => {
                items.push(Item {
                    task: None,
                    blocks: vec![block],
                });
            }
            None => {}
        }
    }

    fn finish(mut self) -> Vec<Block> {
        self.end_leaf();
        while self.frames.len() > 1 {
            self.close();
        }
        let mut blocks = match self.frames.pop() {
            Some(Frame::Root(blocks)) => blocks,
            Some(
                Frame::Quote(_) | Frame::List { .. } | Frame::Item(_) | Frame::Footnote { .. },
            )
            | None => Vec::new(),
        };
        let mut notes: Vec<Footnote> = self
            .numbers
            .into_iter()
            .filter_map(|(key, number)| {
                let blocks = self.footnotes.remove(&key)?;
                Some(Footnote { number, blocks })
            })
            .collect();
        if !notes.is_empty() {
            notes.sort_by_key(|note| note.number);
            blocks.push(Block::Footnotes(notes));
        }
        blocks
    }
}

const fn alignment(alignment: pulldown_cmark::Alignment) -> Alignment {
    match alignment {
        pulldown_cmark::Alignment::None => Alignment::None,
        pulldown_cmark::Alignment::Left => Alignment::Left,
        pulldown_cmark::Alignment::Center => Alignment::Center,
        pulldown_cmark::Alignment::Right => Alignment::Right,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Piece {
    /// Literal text, in which bare URLs and emails become links.
    Text,
    Other,
}

#[derive(Clone, Copy)]
struct Run {
    start: usize,
    end: usize,
    style: Style,
    target: Option<SpanTarget>,
    linkable: bool,
}

/// The allowed URLs of one text, each stored once.
#[derive(Default)]
struct Targets {
    ids: HashMap<String, u32>,
}

impl Targets {
    /// `None` when the URL is not allowed.
    fn intern(&mut self, url: &str) -> Option<SpanTarget> {
        let url = crate::allowed_link(url)?;
        let next = u32::try_from(self.ids.len()).ok()?;
        let id = match self.ids.get(url) {
            Some(id) => *id,
            None => *self.ids.entry(url.to_owned()).or_insert(next),
        };
        Some(SpanTarget::Link(id))
    }

    /// The URLs the spans use, in order of first use, with the spans renumbered.
    fn finish(self, spans: &mut [Span]) -> Vec<String> {
        let mut urls: Vec<(u32, String)> = self.ids.into_iter().map(|(u, id)| (id, u)).collect();
        urls.sort_unstable_by_key(|(id, _)| *id);
        let mut urls: Vec<(Option<u32>, String)> =
            urls.into_iter().map(|(_, url)| (None, url)).collect();
        let mut used = Vec::new();
        for span in spans {
            let Some(SpanTarget::Link(id)) = &mut span.target else {
                continue;
            };
            let Some((renumbered, url)) = urls.get_mut(*id as usize) else {
                continue;
            };
            *id = *renumbered.get_or_insert_with(|| {
                used.push(std::mem::take(url));
                u32::try_from(used.len() - 1).unwrap_or(u32::MAX)
            });
        }
        used
    }
}

#[derive(Default)]
struct TextBuilder {
    string: String,
    runs: Vec<Run>,
    styles: Vec<Style>,
    targets: Targets,
    /// One entry per open link; `None` when its URL is not allowed.
    links: Vec<Option<SpanTarget>>,
    /// The length of the string where each open image began.
    images: Vec<usize>,
    /// What text in the open images links to: the link around the outermost
    /// one, or else that image.
    image_target: Option<SpanTarget>,
}

impl TextBuilder {
    fn open(&mut self, style: Style) {
        self.styles.push(style);
    }

    fn close(&mut self, style: Style) {
        if let Some(at) = self.styles.iter().rposition(|s| *s == style) {
            self.styles.remove(at);
        }
    }

    fn open_link(&mut self, url: &str) {
        let target = self.targets.intern(url);
        self.links.push(target);
    }

    fn close_link(&mut self) {
        self.links.pop();
    }

    fn open_image(&mut self, url: &str) {
        if self.images.is_empty() {
            self.image_target = match self.links.last() {
                Some(link) => *link,
                None => self.targets.intern(url),
            };
        }
        self.images.push(self.string.len());
    }

    fn close_image(&mut self) {
        let Some(start) = self.images.last() else {
            return;
        };
        if self.string.len() == *start {
            self.push("Image", Piece::Other);
        }
        self.images.pop();
    }

    fn target(&self) -> Option<SpanTarget> {
        if self.images.is_empty() {
            self.links.last().copied().flatten()
        } else {
            self.image_target
        }
    }

    fn push(&mut self, text: &str, piece: Piece) {
        // An image's alternative text is plain.
        let style = if self.images.is_empty() {
            self.styles
                .iter()
                .fold(Style::default(), |all, s| all.with(*s))
        } else {
            Style::default()
        };
        let target = self.target();
        let linkable = piece == Piece::Text && self.links.is_empty() && self.images.is_empty();
        self.push_run(text, style, target, linkable);
    }

    fn push_note(&mut self, number: u32) {
        let target = Some(SpanTarget::Footnote(number));
        self.push_run(&number.to_string(), Style::default(), target, false);
    }

    fn push_run(&mut self, text: &str, style: Style, target: Option<SpanTarget>, linkable: bool) {
        let start = self.string.len();
        self.string.push_str(text);
        let run = Run {
            start,
            end: self.string.len(),
            style,
            target,
            linkable,
        };
        match self.runs.last_mut() {
            Some(last)
                if last.style == style && last.target == target && last.linkable == linkable =>
            {
                last.end = run.end;
            }
            Some(_) | None => self.runs.push(run),
        }
    }

    /// Code and raw HTML: the text as it is, without its one trailing newline.
    fn finish_verbatim(self) -> Text {
        let mut string = self.string;
        if string.ends_with('\n') {
            string.pop();
        }
        Text {
            string,
            ..Text::default()
        }
    }

    fn finish(self) -> Text {
        let mut targets = self.targets;
        let mut spans = Spans::default();
        let mut brackets = 0;
        for run in self.runs {
            if !run.linkable {
                spans.add(&self.string, run.start..run.end, run.style, run.target);
                continue;
            }
            let text = self.string.get(run.start..run.end).unwrap_or_default();
            let mut cursor = run.start;
            for link in autolink::find(text, &mut brackets) {
                let (start, end) = (run.start + link.start, run.start + link.end);
                spans.add(&self.string, cursor..start, run.style, None);
                let target = targets.intern(&link.url);
                spans.add(&self.string, start..end, run.style, target);
                cursor = end;
            }
            spans.add(&self.string, cursor..run.end, run.style, None);
        }
        let mut spans = spans.spans;
        let targets = targets.finish(&mut spans);
        Text {
            string: self.string,
            targets,
            spans,
            block_index: None,
        }
    }
}

/// Collects spans in order, counting UTF-16 units as it goes.
#[derive(Default)]
struct Spans {
    spans: Vec<Span>,
    utf16: u32,
}

impl Spans {
    fn add(&mut self, text: &str, bytes: Range<usize>, style: Style, target: Option<SpanTarget>) {
        let units = text
            .get(bytes)
            .map_or(0, |part| part.encode_utf16().count());
        let start = self.utf16;
        let end = start.saturating_add(u32::try_from(units).unwrap_or(u32::MAX));
        self.utf16 = end;
        if start == end || (style == Style::default() && target.is_none()) {
            return;
        }
        match self.spans.last_mut() {
            Some(last) if last.end == start && last.style == style && last.target == target => {
                last.end = end;
            }
            Some(_) | None => self.spans.push(Span {
                start,
                end,
                style,
                target,
            }),
        }
    }
}
