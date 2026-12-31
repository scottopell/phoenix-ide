use phoenix_time::Instant;
use std::collections::HashSet;
use std::fmt::Write;

use phoenix_markdown::{
    allowed_link, conversation_link, parse, Block, Document, SpanTarget, Text, MAX_DEPTH,
    MAX_LINE_DEPTH, MAX_NOTE_RESCAN,
};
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
            Block::Details {
                summary, blocks, ..
            } => std::iter::once(summary).chain(texts(blocks)).collect(),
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
        let distinct: HashSet<&String> = text.targets.iter().collect();
        assert_eq!(distinct.len(), text.targets.len(), "targets are unique");
        for url in &text.targets {
            assert!(
                allowed_link(url).is_some() || conversation_link(url).as_deref() == Some(url),
                "{url}"
            );
        }
        let mut previous = 0;
        for span in &text.spans {
            let (start, end) = (span.start as usize, span.end as usize);
            assert!(previous <= start && start < end && end <= units.len());
            assert!(
                String::from_utf16(&units[start..end]).is_ok(),
                "span splits a character"
            );
            if let Some(SpanTarget::Link(_)) = span.target {
                assert!(text.link(span).is_some(), "a link's target exists");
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
        ("x/y", false),
        ("//x.y", false),
        ("https:", false),
        ("https:///x", false),
        ("#f", false),
        ("@conv:x", false),
        ("blob:x", false),
        ("&#106;avascript:alert(1)", false),
        ("%6aavascript:alert(1)", false),
        ("javascript&#58;alert(1)", false),
        ("javascript&colon;alert(1)", false),
        ("javascript%3Aalert(1)", false),
        (" javascript:alert(1)", false),
        ("\tjavascript:alert(1)", false),
        ("\u{200b}javascript:alert(1)", false),
        ("https://x.y/&#13;", false),
        ("https://x.y/&#10;a", false),
        ("mailto:a&#9;b@c.de", false),
        ("https://x.y/&#x202E;a", false),
        ("https://x.y/&#x2028;", false),
        ("https://x.y/&#x200B;a", false),
        ("https://\u{a0}x.y", false),
        ("https://&#32;x.y", false),
        ("java&#10;script:alert(1)", false),
        ("java&Tab;script:alert(1)", false),
        ("\\\\x.y", false),
        ("https:\\\\x.y", false),
        ("https:/x.y", false),
        ("/\\x.y", false),
        // Credential-bearing URLs are rejected so links never forward credentials.
        ("https://user:pass@x.y", false),
        ("https://xn--e1awd7f.com", true),
        ("https://еxample.com", true),
        ("https://@", false),
        ("https://:80", true),
        ("mailto:", true),
    ];
    for (url, allowed) in cases {
        for source in [
            format!("[t](<{url}>)"),
            format!("![t](<{url}>)"),
            format!("[t][r]\n\n[r]: <{url}>"),
            format!("![t][r]\n\n[r]: <{url}>"),
            format!("[![t](https://x.y)](<{url}>)"),
        ] {
            let document = parse(&source, 0);
            let text = texts(&document.blocks)[0];
            assert_eq!(text.string, "t", "{source}");
            assert_eq!(!text.spans.is_empty(), allowed, "{source}");
        }
    }
}

#[test]
fn links_into_phoenix_take_the_webs_forms() {
    let uuid = "123e4567-e89b-12d3-A456-426614174000";
    let cases: [(String, Option<String>); 43] = [
        ("/c/slug/".into(), Some("/c/slug/".into())),
        ("/global/".into(), Some("/global/".into())),
        ("/c/slug//".into(), None),
        (format!("@conv:{uuid}"), Some(format!("/c/{uuid}"))),
        ("@conv:x".into(), None),
        (format!("@conv:{uuid}x"), None),
        (format!("@conv: {uuid}"), None),
        (
            "@transcript:row-1".into(),
            Some("/transcript?source_transcript=row-1".into()),
        ),
        ("@transcript:row 1".into(), None),
        (
            "@transcript:r/1?x#message-m:2".into(),
            Some("/transcript?source_transcript=r%2F1%3Fx#message-m%3A2".into()),
        ),
        ("@transcript:row-1#m-2".into(), None),
        ("@transcript:row-1#message-".into(), None),
        ("@transcript:#message-m".into(), None),
        ("@transcript:row-1#message-a#b".into(), None),
        ("#message-turn-4".into(), Some("#message-turn-4".into())),
        ("#message-".into(), None),
        ("#unknown-heading".into(), None),
        ("/c/slug".into(), Some("/c/slug".into())),
        (
            "/c/slug?source_transcript=r#message-m".into(),
            Some("/c/slug?source_transcript=r#message-m".into()),
        ),
        (
            "/product-conversations/p".into(),
            Some("/product-conversations/p".into()),
        ),
        ("/chains/root".into(), Some("/chains/root".into())),
        (
            "/transcript?source_transcript=r".into(),
            Some("/transcript?source_transcript=r".into()),
        ),
        ("/transcript".into(), None),
        (
            "/transcript?source_transcript=a&source_transcript=b".into(),
            None,
        ),
        ("/c/slug#section".into(), None),
        ("/c/slug#message-".into(), None),
        ("/c/slug?source_tool=a&source_tool=b".into(), None),
        ("/global/g".into(), Some("/global/g".into())),
        ("/settings/mcp".into(), Some("/settings/mcp".into())),
        (
            "/settings/slack#slack-return-7".into(),
            Some("/settings/slack#slack-return-7".into()),
        ),
        (
            "evidence/example/design.md".into(),
            Some("evidence/example/design.md".into()),
        ),
        ("./notes.md".into(), Some("./notes.md".into())),
        ("src/main.rs:42".into(), Some("src/main.rs:42".into())),
        ("notes.md:12".into(), Some("./notes.md:12".into())),
        (
            "evidence/example/design.md#L10-L24".into(),
            Some("evidence/example/design.md#L10-L24".into()),
        ),
        (
            "/Users/example/.phoenix-ide/coordinator/evidence/example/design.md".into(),
            Some("/Users/example/.phoenix-ide/coordinator/evidence/example/design.md".into()),
        ),
        ("/api/files/read".into(), None),
        ("/projects/demo".into(), None),
        ("/c/a/b".into(), None),
        ("/c/..".into(), None),
        ("//c/x".into(), None),
        ("/settings".into(), None),
        ("/c/\u{200b}x".into(), None),
    ];
    for (url, expected) in cases {
        assert_eq!(conversation_link(&url), expected, "{url}");
        let document = parse(&format!("[t](<{url}>)"), 0);
        let text = texts(&document.blocks)[0];
        assert_eq!(text.targets.first(), expected.as_ref(), "{url}");
        assert_eq!(text.spans.is_empty(), expected.is_none(), "{url}");
        // An image is never a link into Phoenix.
        let document = parse(&format!("![t](<{url}>)"), 0);
        assert!(texts(&document.blocks)[0].spans.is_empty(), "{url}");
    }
}

#[test]
fn niche_extension_and_parent_relative_file_links_match_contract() {
    let cases: [(&str, Option<&str>); 16] = [
        ("main.blood", Some("main.blood")),
        ("proof.blood:42", Some("./proof.blood:42")),
        (
            "../../other-repo/specs/bedrock/bedrock.allium#L1788",
            Some("../../other-repo/specs/bedrock/bedrock.allium#L1788"),
        ),
        (
            "../../other-repo/specs/bedrock/bedrock.allium#L1788C5-L1800C10",
            Some("../../other-repo/specs/bedrock/bedrock.allium#L1788C5-L1800C10"),
        ),
        ("./Makefile:12", Some("./Makefile:12")),
        (".gitignore", Some(".gitignore")),
        (".env.local", Some(".env.local")),
        ("docs/manual.pdf", Some("docs/manual.pdf")),
        ("www.example.com", None),
        ("1.2", None),
        ("..md", None),
        (".gitignore.", None),
        (".env..", None),
        ("+.rs", None),
        ("proof.blood:01", None),
        ("foo/bar", None),
    ];
    for (url, expected) in cases {
        assert_eq!(conversation_link(url).as_deref(), expected, "{url}");
        let document = parse(&format!("[t](<{url}>)"), 0);
        let text = texts(&document.blocks)[0];
        assert_eq!(text.targets.first().map(String::as_str), expected, "{url}");
        assert_eq!(text.spans.is_empty(), expected.is_none(), "{url}");
    }
}

#[test]
fn shared_conversation_link_matrix_matches_phoenix_markdown_contract() {
    #[derive(serde::Deserialize)]
    struct Matrix {
        cases: Vec<MatrixCase>,
    }
    #[derive(serde::Deserialize)]
    struct MatrixCase {
        id: String,
        label: String,
        href: String,
        phoenix_markdown_emits_link: bool,
        phoenix_markdown_target: Option<String>,
    }

    let raw = include_str!("../../../fixtures/conversation-links/matrix.json");
    let matrix: Matrix = serde_json::from_str(raw).expect("valid shared link matrix JSON");
    for case in matrix.cases {
        let direct = allowed_link(&case.href)
            .map(str::to_owned)
            .or_else(|| conversation_link(&case.href));
        assert_eq!(
            direct.is_some(),
            case.phoenix_markdown_emits_link,
            "direct case {}: href={}",
            case.id,
            case.href
        );
        if case.phoenix_markdown_emits_link {
            assert_eq!(
                direct.as_deref(),
                case.phoenix_markdown_target.as_deref(),
                "direct case {}: target mismatch",
                case.id
            );
        }
        let doc = parse(&format!("[{}](<{}>)", case.label, case.href), 0);
        let text = texts(&doc.blocks)[0];
        let emitted = text.spans.iter().find_map(|span| text.link(span));
        assert_eq!(
            emitted.is_some(),
            case.phoenix_markdown_emits_link,
            "case {}: href={}",
            case.id,
            case.href
        );
        if case.phoenix_markdown_emits_link {
            assert_eq!(
                emitted,
                case.phoenix_markdown_target.as_deref(),
                "case {}: target mismatch",
                case.id
            );
        }
    }
}

#[test]
fn a_link_around_an_image_decides_where_it_goes() {
    for (source, target) in [
        ("[![t](https://i.j)](https://x.y)", Some("https://x.y")),
        ("![a [b](https://e.f) c](https://x.y)", Some("https://x.y")),
        ("![a ![b](https://q.r) c](https://x.y)", Some("https://x.y")),
        ("[![a](https://x.y)](javascript:x)", None),
        ("![a [b](https://e.f) c](javascript:x)", None),
    ] {
        let document = parse(source, 0);
        let text = texts(&document.blocks)[0];
        let links: Vec<Option<&str>> = text.spans.iter().map(|span| text.link(span)).collect();
        assert_eq!(
            links,
            target.map(Some).into_iter().collect::<Vec<_>>(),
            "{source}"
        );
    }
}

#[test]
fn a_long_url_is_stored_once_however_its_text_is_split() {
    const SIZE: usize = 150_000;
    let url = format!("https://x.y/{}", "z".repeat(SIZE / 2));
    for (open, unit) in [
        ("[", "a\n"),
        ("![", "a\n"),
        ("[", "\\*"),
        ("[", "`a` b "),
        ("[", "![a](https://i.j) `b` "),
    ] {
        let body = unit.repeat(SIZE / 2 / unit.len());
        let document = parse(&format!("{open}{body}]({url})"), 0);
        check_structure(&document, 0);
        let text = texts(&document.blocks)[0];
        assert_eq!(text.targets, [url.as_str()], "{open}{unit}");
        assert!(text.spans.len() <= body.len() / unit.len() * 4 + 1);
        if !unit.contains('`') {
            assert_eq!(text.spans.len(), 1, "{open}{unit}");
        }
    }
}

#[test]
fn a_message_too_deep_to_parse_is_one_source_block() {
    assert_eq!(MAX_LINE_DEPTH, 4 * MAX_DEPTH);
    for marker in [
        "- ",
        "+ ",
        "* ",
        "1. ",
        "123456789) ",
        "> ",
        ">",
        "[^a]: ",
        "\u{c}- ",
    ] {
        for (count, whole) in [(MAX_LINE_DEPTH, false), (MAX_LINE_DEPTH + 1, true)] {
            let source = format!("before\n\n{}x\n\nafter", marker.repeat(count));
            let document = parse(&source, 3);
            check_structure(&document, 3);
            let is_source =
                matches!(&document.blocks[..], [Block::Source(text)] if text.string == source);
            assert_eq!(is_source, whole, "{marker:?} x {count}");
        }
    }
    let indented = |columns: usize| format!("a\n\n{}x", " ".repeat(columns));
    assert_eq!(parse(&indented(2 * MAX_LINE_DEPTH), 0).blocks.len(), 2);
    assert_eq!(parse(&indented(2 * MAX_LINE_DEPTH + 2), 0).blocks.len(), 1);
    let tabbed = |tabs: usize| format!("a\n\n{}x", "\t".repeat(tabs));
    assert_eq!(parse(&tabbed(MAX_LINE_DEPTH / 2), 0).blocks.len(), 2);
    assert_eq!(parse(&tabbed(MAX_LINE_DEPTH / 2 + 1), 0).blocks.len(), 1);
}

#[test]
fn a_message_the_parser_panics_on_is_one_source_block() {
    for source in [
        "> - [r]: u\n>       \n\nx",
        "--- | ---\n1. [r]: u\n        \n\n!a\n\n[r]",
        "- [r]: https://x.y\n\u{c}\n\nmore text",
        "- [r]:u\n\u{b}",
        "> - [r]: u\n> \u{c}",
        "1. [r]: u\n   \u{c}\n",
    ] {
        let document = parse(source, 3);
        check_structure(&document, 3);
        assert!(
            matches!(&document.blocks[..], [Block::Source(text)] if text.string == source.trim_end()),
            "{source:?} {document:?}"
        );
    }
}

#[test]
fn a_message_with_too_much_to_rescan_is_one_source_block() {
    for (head, size) in [("[^a\n", 4), ("> [^a\n", 6), ("x [^a\n", 6)] {
        let notes = |count: usize| head.repeat(count);
        // Half of the square, as the rest gets shorter.
        let edge = (2 * MAX_NOTE_RESCAN / size).isqrt();
        assert!(
            matches!(parse(&notes(edge + 50), 0).blocks[..], [Block::Source(_)]),
            "{head:?}"
        );
        assert!(
            !matches!(parse(&notes(edge - 50), 0).blocks[0], Block::Source(_)),
            "{head:?}"
        );
    }
    // A long message with many ordinary notes is nowhere near.
    let mut ordinary = "word ".repeat(20_000);
    for note in 0..500 {
        write!(ordinary, "\n\n[^{note}]: a note").unwrap();
    }
    assert!(!matches!(parse(&ordinary, 0).blocks[0], Block::Source(_)));
}

#[test]
fn a_reference_before_a_bracket_never_loses_its_note() {
    for after in [
        "[todo]",
        "(x)",
        "[1]",
        "[r]",
        "[]",
        "(https://x.y)",
        "[^1]",
        "[^1](x)",
    ] {
        for source in [
            format!("see[^1]{after} end\n\n[^1]: needle\n\n[r]: https://x.y"),
            format!("- **b[^1]{after}**\n\n[^1]: needle"),
            format!("| a[^1]{after} |\n|-|\n\n[^1]: needle"),
        ] {
            let document = parse(&source, 0);
            check_structure(&document, 0);
            let shown = texts(&document.blocks);
            assert!(shown.iter().any(|text| text.string == "needle"), "{source}");
            assert!(
                !shown.iter().any(|text| text
                    .string
                    .contains(|c| ('\u{fdd0}'..='\u{fdef}').contains(&c))),
                "{source}"
            );
        }
    }
    // The separator is one the message neither has nor refers to.
    for written in ["\u{fdef}", "&#xFDEF;", "&#65007;"] {
        let document = parse(&format!("{written}[^1](x)\n\n[^1]: needle"), 0);
        assert_eq!(texts(&document.blocks)[0].string, "\u{fdef}1(x)");
    }
    // A label is matched without regard to case.
    let document = parse("a[^Ab](x)\n\n[^aB]: needle", 0);
    assert_eq!(texts(&document.blocks)[0].string, "a1(x)");
    // Nothing inside a container past the depth limit is changed either.
    let deep = format!("{}a[^1](x)\n\n[^1]: n", "> ".repeat(MAX_DEPTH + 3));
    assert!(texts(&parse(&deep, 0).blocks)[0]
        .string
        .ends_with("> a[^1](x)"));
    // Nothing but a defined reference is touched.
    let code = "`[^1](x)` [^2](x)\n\n    [^1](x)\n\n[^1]: n\n\nt[^1](x)";
    let document = parse(code, 0);
    let shown: Vec<&str> = texts(&document.blocks)
        .iter()
        .map(|t| t.string.as_str())
        .collect();
    assert_eq!(shown, ["[^1](x) ^2", "[^1](x)", "t1(x)", "n"]);
}

#[test]
fn a_disclosure_holds_its_summary_and_body() {
    let source = "<details open class=x><summary>S *e*  \nb[^1]</summary>\n\n- a\n\n[^1]: n\n\n</details>\n\n[^1]";
    let document = parse(source, 2);
    check_structure(&document, 2);
    let [Block::Details {
        open,
        summary,
        blocks,
    }, Block::Paragraph(after), Block::Footnotes(_)] = &document.blocks[..]
    else {
        panic!("{document:?}");
    };
    assert!(open);
    assert_eq!(summary.string, "S e\nb1");
    assert_eq!((summary.block_index, after.block_index), (Some(2), Some(4)));
    assert!(matches!(blocks[..], [Block::List { .. }]));
}

#[test]
fn what_marks_a_disclosure_is_never_shown() {
    // A fence that takes the rest of the message also takes the markers.
    let source = "<https://a.b/<details><summary>T</summary> </summary>\n</details>```\n```\n<details><summary>t</summary>b</details>`";
    for source in [
        source,
        "``w<details><summary>x``",
        "`<details *a*>` <details *a*>",
    ] {
        let document = parse(source, 0);
        check_structure(&document, 0);
        for text in texts(&document.blocks) {
            let shown = text.string.chars();
            assert!(
                !shown
                    .clone()
                    .any(|c| ('\u{fdd0}'..='\u{fdef}').contains(&c)),
                "{source}"
            );
            assert!(!text.string.contains("\\<"), "{source}");
        }
    }
}

#[test]
fn a_message_that_uses_every_marking_character_keeps_its_text() {
    let all: String = ('\u{fdd0}'..='\u{fdef}').collect();
    let source =
        format!("{all}\n\n<details><summary>T</summary>b</details>\n\nt[^1](x)\n\n[^1]: n");
    let document = parse(&source, 0);
    check_structure(&document, 0);
    let shown: String = texts(&document.blocks)
        .iter()
        .map(|t| t.string.as_str())
        .collect();
    assert!(shown.contains(&all));
    assert!(shown.contains("<summary>T</summary>"));
}

#[test]
fn a_line_ending_reference_shows_no_line_ending() {
    let document = parse("a&#13;b&#10;c&#13;&#10;d", 0);
    assert!(texts(&document.blocks)[0]
        .string
        .chars()
        .all(|c| c != '\r' && c != '\n'));
}

#[test]
fn a_nul_is_replaced() {
    let document = parse("a\0b", 0);
    assert_eq!(texts(&document.blocks)[0].string, "a\u{fffd}b");
}

#[test]
fn a_note_past_the_depth_limit_is_not_numbered() {
    for (depth, shown) in [(60, "t1"), (80, "t[^a]")] {
        let source = format!("t[^a]\n\n{}[^a]: note", "> ".repeat(depth));
        let document = parse(&source, 0);
        assert_eq!(texts(&document.blocks)[0].string, shown, "{depth}");
    }
}

#[test]
fn a_note_nothing_refers_to_is_shown_where_it_stands() {
    let shown = |source: &str| -> Vec<(Option<u32>, String)> {
        let document = parse(source, 0);
        check_structure(&document, 0);
        texts(&document.blocks)
            .into_iter()
            .map(|text| (text.block_index, text.string.clone()))
            .collect()
    };
    for (source, expected) in [
        ("a\n\n[^N]: n\n\nb", &["a", "[^N]: n", "b"][..]),
        ("[^n]: a\n\n    b", &["[^n]: a", "b"]),
        ("[^n]:", &["[^n]:"]),
        ("[^n]: - a", &["[^n]:", "a"]),
        ("[^a b]: n", &["[^a b]: n"]),
        ("[^n]: a\n\n[^n]: b", &["[^n]: a", "[^n]: b"]),
        ("t[^n]\n\n[^n]: a\n\n[^n]: b", &["t1", "a"]),
        ("[^a]: x[^b]\n\n[^b]: y", &["[^a]: x[^b]", "[^b]: y"]),
        ("[^a]: x[^a]", &["[^a]: x[^a]"]),
        (
            "t[^b]\n\n[^a]: x\n\n[^b]: y\n\nz",
            &["t1", "[^a]: x", "z", "y"],
        ),
        ("[^a]: [^b]: x", &["[^a]:", "[^b]: x"]),
        // A hidden definition refers to nothing.
        (
            "t[^a]\n\n[^a]: x\n\n[^a]: y[^b]\n\n[^b]: z",
            &["t1", "[^b]: z", "x"],
        ),
        (
            "t[^a]\n\n[^a]: x[^b]\n\n[^a]: y[^c]\n\n[^b]: z\n\n[^c]: w",
            &["t1", "[^c]: w", "x2", "z"],
        ),
        ("> [^n]: a\n>\n> b", &["[^n]: a", "b"]),
        (
            "<details><summary>S</summary>\n\na\n\n[^n]: b\n\n</details>\n\nc",
            &["S", "a", "[^n]: b", "c"],
        ),
    ] {
        let expected: Vec<(Option<u32>, String)> = (0..)
            .map(Some)
            .zip(expected.iter().map(|text| (*text).to_owned()))
            .collect();
        assert_eq!(shown(source), expected, "{source:?}");
    }
    let document = parse("[^é👩]: **b** [l](https://x.y)", 0);
    let text = texts(&document.blocks)[0];
    assert_eq!(text.string, "[^é👩]: b l");
    let ranges: Vec<(u32, u32)> = text.spans.iter().map(|s| (s.start, s.end)).collect();
    assert_eq!(ranges, [(8, 9), (10, 11)]);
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
                let shown: String = texts(&document.blocks)
                    .iter()
                    .map(|text| text.string.as_str())
                    .collect();
                assert!(shown.contains("needle"), "{unit:?} x {depth}");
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
    let time = |source: &str| {
        let started = Instant::now();
        let _ = parse(source, 0);
        started.elapsed()
    };
    let ordinary = "- **bold** and [a link](https://x.y) with `code`\n".repeat(3_000);
    for (name, source) in hostile_shapes() {
        // Measured beside each, so that a busy machine slows both.
        let limit = || {
            let usual = time(&ordinary).min(time(&ordinary));
            usual
                * if name.contains("at the limit") || name.contains(" markers") {
                    45
                } else {
                    12
                }
        };
        let fast = (0..4).any(|_| {
            let limit = limit();
            time(&source) < limit
        });
        assert!(fast, "{name}: {:?}, limit {:?}", time(&source), limit());
    }
}

#[allow(clippy::too_many_lines)]
fn hostile_shapes() -> Vec<(String, String)> {
    const SIZE: usize = 150_000;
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
        "http://!",
        "http:///",
        "https://(",
        "www.a_",
        "a@b.",
        "<details><summary>",
        "&amp;",
        "~a ~~",
        "![](",
        "[^a]: b\n\n",
    ];
    let mut shapes: Vec<(String, String)> = units
        .iter()
        .map(|unit| ((*unit).to_owned(), unit.repeat(SIZE / unit.len())))
        .collect();
    // A head that opens something, and a tail that makes the parser visit it
    // again and again.
    for (head, tail) in [
        ("- ", "\n"),
        ("1. ", "\n"),
        ("> - ", "\n"),
        ("> ", ">\n"),
        ("- ", "a\n"),
        ("[^a]: > ", "\n"),
        ("\n[^", "\n\\é"),
        ("\n[^", "\né"),
        ("[^a]: n\n", "\né"),
        ("<details>", "</details>"),
        ("<details><summary>", "x"),
        ("<details><summary>T</summary>", "\n"),
        ("<details a=\"", "\""),
        ("<details a='b' ", "<details "),
        ("[r]: /u \"t\n", "\n<details>"),
        ("<details><summary>`", "``"),
        ("<details>\n\n```\n", "x\n"),
    ] {
        let count = head.split_whitespace().count().max(1);
        for repeat in [SIZE / 2 / head.len(), MAX_LINE_DEPTH / count, 250 / count] {
            shapes.push((
                format!(
                    "{head:?} x {repeat}, then {tail:?}{}",
                    if repeat <= MAX_LINE_DEPTH {
                        ", at the limit"
                    } else {
                        ""
                    }
                ),
                format!(
                    "{}x{}",
                    head.repeat(repeat),
                    tail.repeat(SIZE / 2 / tail.len())
                ),
            ));
        }
    }
    for (marker, indent) in [("- ", "  "), ("1. ", "   "), ("> - ", ">   ")] {
        for step in [1, 16, 100] {
            let mut source = String::new();
            for level in 0.. {
                let line = indent.repeat(level * step) + &marker.repeat(step);
                if source.len() + line.len() > SIZE / 2 {
                    break;
                }
                source += &line;
                source += "x\n";
            }
            shapes.push((
                format!("staircase of {marker:?} by {step}"),
                source + &"\n".repeat(SIZE / 2),
            ));
        }
    }
    // Envelopes whose rest of the line could be read again after each of them.
    for unit in [
        "<details><summary>T</summary>b</details>",
        "<details><summary>T</summary>*b*</details>",
        "<details><summary>T</summary>|b|</details>",
        "<details><summary>[a](b \"</summary>x</details>",
        "<details><summary><a b='</summary>x</details>",
        "<details><summary>T</summary>\n\nb\n\n</details>\n\n",
        "x <details> y </details> ",
        "- <details>\n",
        "```\n<details>\n```\n",
        "[a](<details> \"",
        "</summary>",
        "<details broken!",
    ] {
        shapes.push((unit.to_owned(), unit.repeat(SIZE / unit.len())));
    }
    // Each opener's terminator lies past the end of its paragraph.
    for (open, close) in [
        ("<?", "?>"),
        ("<!--a", "-->"),
        ("<![CDATA[", "]]>"),
        ("<!a ", ">"),
    ] {
        shapes.push((
            format!("{open:?} closed after the paragraph"),
            format!("x {} <details >\n\n{close}", open.repeat(SIZE / open.len())),
        ));
    }
    shapes.push((
        "references in a note with a long label".to_owned(),
        format!(
            "t[^b]\n\n[^{}]: {}\n\n[^a]: n",
            "z".repeat(SIZE / 2),
            "[^a]".repeat(SIZE / 8)
        ),
    ));
    for head in ["[^\\]]: ", "- [^\\]]:", "[^a\\]b]: ", "[^a]:\u{c}"] {
        for repeat in [SIZE / 4, MAX_LINE_DEPTH - 2] {
            shapes.push((
                format!("{head:?}, then {repeat} markers"),
                format!("{head}{}x{}", "- ".repeat(repeat), "\n".repeat(SIZE / 2)),
            ));
        }
    }
    shapes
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
        // Labels differ: of two notes with one label, a reference hides the later.
        "[^nW]: W W",
        "- [^mW]: W W",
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

    /// Brackets, escapes and references in any order hide none of the words.
    #[test]
    fn brackets_and_backslashes_lose_no_words(
        pieces in prop::collection::vec(prop::sample::select(vec![
            "[", "]", "(", ")", "\\[", "\\]", "\\(", "\\", "!", "![", "[^1]", "[^Ab]", "[^a\\]b]",
            "[r]", "[r][", "][", "](", "(u)", "[^", "^", "[]", "()", "\n", "\\\\", "` ", "&#x5b;",
            "W", "W", "W", "W",
        ]), 1..24),
        tail in prop::sample::select(vec!["", "\n\n[^1]: W\n\n[^aB]: W\n\n[^a\\]b]: W\n\n[r]: https://x.y"]),
    ) {
        let mut source = String::new();
        let mut count = 0;
        for piece in pieces.iter().copied().chain([tail]) {
            for (index, part) in piece.split('W').enumerate() {
                if index > 0 {
                    count += 2;
                    // Two words, which no destination can be.
                    write!(source, " w{}q w{count}q ", count - 1).unwrap();
                }
                source.push_str(part);
            }
        }
        let document = parse(&source, 0);
        check_structure(&document, 0);
        let shown: Vec<&str> = texts(&document.blocks).iter().map(|t| t.string.as_str()).collect();
        let shown = shown.join("\u{1}");
        let body = source.split("\n\n[^1]:").next().unwrap();
        for word in words(body) {
            prop_assert!(shown.contains(word.as_str()), "{word} of {source:?}");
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
