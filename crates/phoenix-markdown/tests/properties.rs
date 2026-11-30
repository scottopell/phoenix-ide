use std::fmt::Write;
use std::time::{Duration, Instant};

use phoenix_markdown::{allowed_link, parse, Block, Document, SpanTarget, Text};
use proptest::prelude::*;

fn texts(blocks: &[Block]) -> Vec<&Text> {
    blocks
        .iter()
        .flat_map(|block| match block {
            Block::Paragraph(text)
            | Block::Heading { text, .. }
            | Block::Code { text, .. }
            | Block::Source(text) => vec![text],
            Block::Quote(inner) => texts(inner),
            Block::List { items, .. } => {
                items.iter().flat_map(|item| texts(&item.blocks)).collect()
            }
            Block::Table(table) => table
                .header
                .iter()
                .chain(table.rows.iter().flatten())
                .collect(),
            Block::Footnotes(notes) => notes.iter().flat_map(|note| texts(&note.blocks)).collect(),
            Block::Rule => vec![],
        })
        .collect()
}

fn check_structure(document: &Document, first: u32) {
    let all = texts(&document.blocks);
    let indexes: Vec<u32> = all.iter().filter_map(|text| text.block_index).collect();
    assert_eq!(
        indexes,
        (first..document.next_block_index).collect::<Vec<_>>()
    );
    for text in all {
        assert_eq!(text.block_index.is_none(), text.string.is_empty());
        let units: Vec<u16> = text.string.encode_utf16().collect();
        let mut previous = 0;
        for span in &text.spans {
            let (start, end) = (span.start as usize, span.end as usize);
            assert!(previous <= start && start < end && end <= units.len());
            assert!(
                String::from_utf16(&units[start..end]).is_ok(),
                "span splits a character"
            );
            if let Some(SpanTarget::Link(url)) = &span.target {
                assert!(allowed_link(url).is_some(), "{url}");
            }
            previous = end;
        }
    }
}

#[test]
fn links_are_absolute_web_or_mail_only() {
    let cases = [
        ("https://x.y/a", true),
        ("http://x.y", true),
        ("HTTPS://x.y", true),
        ("mailto:a@b.c", true),
        ("javascript:alert(1)", false),
        ("JavaScript:alert(1)", false),
        ("data:text/html,x", false),
        ("file:///etc/passwd", false),
        ("tel:1", false),
        ("sms:1", false),
        ("irc://x", false),
        ("xmpp:a", false),
        ("phoenix://x", false),
        ("/c/x", false),
        ("x/y", false),
        ("//x.y", false),
        ("https:", false),
        ("https:///x", false),
        ("#f", false),
        ("@conv:x", false),
        ("blob:x", false),
    ];
    for (url, allowed) in cases {
        for source in [format!("[t](<{url}>)"), format!("![t](<{url}>)")] {
            let document = parse(&source, 0);
            let text = texts(&document.blocks)[0];
            assert_eq!(text.string, "t", "{source}");
            assert_eq!(!text.spans.is_empty(), allowed, "{source}");
        }
    }
}

#[test]
fn block_index_continues_across_a_message() {
    let first = parse("a\n\n- b\n\n| c | d |\n|-|-|\n|  | e |", 0);
    assert_eq!(first.next_block_index, 5);
    check_structure(&parse("f\n\n---\n\ng", first.next_block_index), 5);
}

#[test]
fn block_index_counts_text_not_structure() {
    let document = parse(
        "> - a\n> - b\n\n---\n\n<div>x</div>\n\n```\n```\n\nt[^1]\n\n[^1]: note",
        0,
    );
    let shown: Vec<(Option<u32>, &str)> = texts(&document.blocks)
        .into_iter()
        .map(|text| (text.block_index, text.string.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            (Some(0), "a"),
            (Some(1), "b"),
            (Some(2), "<div>x</div>"),
            (None, ""),
            (Some(3), "t1"),
            (Some(4), "note"),
        ]
    );
}

#[test]
fn line_endings_and_byte_order_mark_do_not_matter() {
    let source = "# H\n\na\\\nb\n\n```\nx\ny\n```\n\n| a |\n|-|\n| 1 |";
    for variant in [
        source.replace('\n', "\r\n"),
        source.replace('\n', "\r"),
        format!("\u{feff}{source}"),
    ] {
        assert_eq!(parse(&variant, 0), parse(source, 0));
    }
}

/// Runs on the smallest stack an iOS secondary thread gets.
fn on_small_stack(work: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(work)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn nesting_past_the_limit_stays_visible_without_overflowing_a_small_stack() {
    on_small_stack(|| {
        for unit in ["> ", "- ", "1. ", "> - ", "[^a]: ", "* > "] {
            for depth in [10, 100, 1_000, 10_000] {
                let document = parse(&format!("{}needle", unit.repeat(depth)), 0);
                check_structure(&document, 0);
                if unit != "[^a]: " {
                    let shown: String = texts(&document.blocks)
                        .iter()
                        .map(|text| text.string.as_str())
                        .collect();
                    assert!(shown.contains("needle"), "{unit:?} x {depth}");
                }
            }
        }
        for unit in [
            "*", "**a ", "[", "![", "[a](", "`", "~", "<a ", "_a ", "&", "\\",
        ] {
            check_structure(&parse(&unit.repeat(10_000), 0), 0);
        }
    });
}

#[test]
fn hostile_input_stays_linear() {
    let units = [
        "^[",
        "> ",
        "x\\\n-----",
        "[",
        "*a ",
        "<a ",
        "`a ``b ",
        "| a ",
        "|-|\n",
        "[^a]",
        "[a]: u\n",
        "- a\n",
        "http://a.",
        "a@b.",
        "<details><summary>",
        "&amp;",
        "~a ~~",
        "![](",
        "[^a]: b\n\n",
    ];
    for unit in units {
        let time = |size: usize| {
            let source = unit.repeat(size / unit.len());
            (0..2)
                .map(|_| {
                    let started = Instant::now();
                    let _ = parse(&source, 0);
                    started.elapsed()
                })
                .min()
                .unwrap()
        };
        let (small, large) = (time(25_000), time(200_000));
        // Eight times the input; a quadratic pass would take 64 times as long.
        assert!(
            large < small.max(Duration::from_millis(5)) * 30,
            "{unit:?}: {small:?} then {large:?}"
        );
    }
}

/// Prose words are unique; every one must be shown exactly once.
fn document() -> impl Strategy<Value = String> {
    let fragment = prop::sample::select(vec![
        "# W",
        "W\\\nW",
        "W  \nW",
        "W\nW",
        "- W\n- W",
        "- W\n  - W\n\n    W",
        "1. W\n2. W",
        "- [ ] W",
        "> W",
        "> - W\n> - W",
        "| W | W |\n|-|-|\n| W | W |\n| W |",
        "```\nW\n\nW\n```",
        "    W\n    W",
        "[W](https://u.v/w)",
        "[W\nW](https://u.v/w)",
        "![W](u)",
        "`W\nW`",
        "**W** _W_ ~~W~~",
        "<div>W</div>",
        "<b>W</b>",
        "W\n---",
        "---",
        "W &amp; W",
        "\\*W\\*",
        "www.u.v W",
        "a@u.vw W",
        "W[^1]",
        "| W |",
        "W `W` W",
        "***W***",
        "[W][r]",
    ]);
    prop::collection::vec((fragment, prop::bool::ANY), 1..8).prop_map(|parts| {
        let mut source = String::new();
        let mut count = 0;
        for (part, tight) in parts {
            for (index, piece) in part.split('W').enumerate() {
                if index > 0 {
                    count += 1;
                    write!(source, "w{count}q").unwrap();
                }
                source.push_str(piece);
            }
            source.push_str(if tight { "\n" } else { "\n\n" });
        }
        source
    })
}

fn words(text: &str) -> Vec<String> {
    let mut found: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| word.len() > 2 && word.starts_with('w') && word.ends_with('q'))
        .map(str::to_owned)
        .collect();
    found.sort();
    found
}

proptest! {
    #[test]
    fn every_word_is_shown_exactly_once_at_every_prefix(source in document()) {
        for (end, _) in source.char_indices().skip(1) {
            let prefix = source.get(..end).unwrap();
            // Cells beyond the header's columns are dropped, as on the web, and
            // an unfinished header makes every cell such a one.
            let document = parse(prefix, 0);
            check_structure(&document, 0);
            let shown: Vec<&str> = texts(&document.blocks).iter().map(|t| t.string.as_str()).collect();
            let shown = words(&shown.join("\u{1}"));
            let written = words(prefix);
            if prefix.contains("|-") {
                prop_assert!(shown.iter().all(|word| written.contains(word)), "{:?}", prefix);
                let outside: String = prefix
                    .lines()
                    .filter(|line| !line.contains('|'))
                    .collect::<Vec<_>>()
                    .join("\n");
                let outside = words(&outside);
                prop_assert!(outside.iter().all(|word| shown.contains(word)), "{:?}", prefix);
                prop_assert!(shown.windows(2).all(|pair| pair[0] != pair[1]), "{:?}", prefix);
            } else {
                prop_assert_eq!(shown, written, "{:?}", prefix);
            }
        }
    }

    #[test]
    fn any_text_parses_into_a_sound_document(source in "\\PC{0,200}", first in 0u32..1000) {
        check_structure(&parse(&source, first), first);
    }

    #[test]
    fn any_markup_parses_into_a_sound_document(
        source in "([-#>*_`~|\\[\\]()!<>&:.\\\\ \\n\\t1a^@]|https://|www\\.|👩‍👩‍👧|\u{0301}){0,120}"
    ) {
        check_structure(&parse(&source, 0), 0);
    }
}
