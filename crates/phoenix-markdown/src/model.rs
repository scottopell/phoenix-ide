/// One parsed text content block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub blocks: Vec<Block>,
    /// First `block_index` for the message's next text content block.
    pub next_block_index: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Paragraph(Text),
    Heading {
        level: u8,
        text: Text,
    },
    Code {
        language: Option<String>,
        text: Text,
    },
    Quote(Vec<Block>),
    List {
        start: Option<u64>,
        items: Vec<Item>,
    },
    Table(Table),
    Rule,
    /// Markup shown as written: raw HTML, and content nested past `MAX_DEPTH`.
    Source(Text),
    Footnotes(Vec<Footnote>),
    /// A disclosure (REQ-CONV-025). Its contents count whether or not it is open.
    Details {
        open: bool,
        summary: Text,
        blocks: Vec<Block>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// `None` for an ordinary item, otherwise whether the task is done.
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alignment {
    None,
    Left,
    Center,
    Right,
}

/// Every row has one cell per alignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub alignments: Vec<Alignment>,
    pub header: Vec<Text>,
    pub rows: Vec<Vec<Text>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Footnote {
    pub number: u32,
    pub blocks: Vec<Block>,
}

/// Exactly what a text view shows. Markers, task boxes and code info strings
/// are drawn outside it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Text {
    pub string: String,
    /// The URLs its spans link to, each once. Every one passed `allowed_link`, or is what
    /// `conversation_link` made of a link.
    pub targets: Vec<String>,
    pub spans: Vec<Span>,
    /// `None` when the text is empty.
    pub block_index: Option<u32>,
}

impl Text {
    #[must_use]
    pub fn link(&self, span: &Span) -> Option<&str> {
        match span.target? {
            SpanTarget::Link(id) => self.targets.get(id as usize).map(String::as_str),
            SpanTarget::Footnote(_) => None,
        }
    }
}

/// A styled run, in UTF-16 units of `Text::string`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub style: Style,
    pub target: Option<SpanTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanTarget {
    /// An index into `Text::targets`.
    Link(u32),
    Footnote(u32),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Style(u8);

impl Style {
    pub const EMPHASIS: Self = Self(1);
    pub const STRONG: Self = Self(2);
    pub const CODE: Self = Self(4);
    pub const STRIKETHROUGH: Self = Self(8);

    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl Block {
    /// Texts of this block and the blocks inside it, in reading order.
    pub(crate) fn visit_texts(&mut self, visit: &mut impl FnMut(&mut Text)) {
        match self {
            Self::Paragraph(text)
            | Self::Heading { text, .. }
            | Self::Code { text, .. }
            | Self::Source(text) => visit(text),
            Self::Details {
                summary, blocks, ..
            } => {
                visit(summary);
                for block in blocks {
                    block.visit_texts(visit);
                }
            }
            Self::Quote(blocks) => blocks.iter_mut().for_each(|b| b.visit_texts(visit)),
            Self::List { items, .. } => items
                .iter_mut()
                .flat_map(|item| item.blocks.iter_mut())
                .for_each(|b| b.visit_texts(visit)),
            Self::Table(table) => {
                table.header.iter_mut().for_each(&mut *visit);
                table.rows.iter_mut().flatten().for_each(visit);
            }
            Self::Footnotes(notes) => notes
                .iter_mut()
                .flat_map(|note| note.blocks.iter_mut())
                .for_each(|b| b.visit_texts(visit)),
            Self::Rule => {}
        }
    }
}
