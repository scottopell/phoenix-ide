use phoenix_markdown_ffi::{encode, parse_bytes, phx_md_free, phx_md_parse, Buffer, MAX_LENGTH};
use proptest::prelude::*;

/// A buffer that a call must overwrite before it is freed.
fn dirty() -> Buffer {
    Buffer {
        data: std::ptr::dangling_mut(),
        len: 1,
    }
}

fn call(source: *const u8, len: usize) -> i32 {
    let mut out = dirty();
    // SAFETY: callers pass a valid slice's parts, null, or a length over the limit.
    unsafe {
        let code = phx_md_parse(source, len, 0, &raw mut out);
        let empty = out.data.is_null() && out.len == 0;
        assert_eq!(empty, code != 0, "{code}");
        phx_md_free(out);
        code
    }
}

#[test]
fn codes_match_the_header() {
    assert_eq!(call(b"# a".as_ptr(), 3), 0);
    assert_eq!(call(std::ptr::null(), 0), 0);
    assert_eq!(call([0xff].as_ptr(), 1), 1);
    assert_eq!(parse_bytes(&vec![b'a'; MAX_LENGTH + 1], 0), Err(3));
    // Refused before the bytes, which are not there, become a slice.
    assert_eq!(call(b"a".as_ptr(), MAX_LENGTH + 1), 3);
    assert_eq!(call(b"a".as_ptr(), usize::MAX), 3);
    assert_eq!(call(std::ptr::null(), 1), 4);
    assert_eq!(call(std::ptr::null(), usize::MAX), 4);
    assert!(parse_bytes(&vec![b'a'; MAX_LENGTH], 0).is_ok());
    // SAFETY: the call fails before reading `source` or writing `out`.
    unsafe {
        assert_eq!(phx_md_parse(b"a".as_ptr(), 1, 0, std::ptr::null_mut()), 4);
    }
}

#[test]
fn deep_nesting_crosses_the_boundary_on_a_small_stack() {
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            for unit in ["> ", "- ", "> - "] {
                let source = unit.repeat(10_000);
                assert_eq!(call(source.as_ptr(), source.len()), 0);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn the_header_states_the_parsers_limits() {
    let header = include_str!("../include/phoenix_markdown.h");
    for (name, value) in [
        ("PHX_MD_MAX_LINE_DEPTH", phoenix_markdown::MAX_LINE_DEPTH),
        ("PHX_MD_MAX_NOTE_RESCAN", phoenix_markdown::MAX_NOTE_RESCAN),
        ("PHX_MD_MAX_LENGTH", MAX_LENGTH),
    ] {
        assert!(
            header.contains(&format!("#define {name} {value}\n")),
            "{name} is {value}"
        );
    }
}

#[test]
fn a_message_too_deep_to_parse_crosses_as_one_source_block() {
    let source = format!("{}x", "- ".repeat(phoenix_markdown::MAX_LINE_DEPTH + 1));
    let encoded = parse_bytes(source.as_bytes(), 5).unwrap();
    // Version, next index 6, one block, of kind source.
    let mut expected = vec![encode::VERSION];
    for word in [6u32, 1] {
        expected.extend(word.to_le_bytes());
    }
    expected.push(7);
    assert!(encoded.starts_with(&expected));
    assert!(encoded
        .windows(source.len())
        .any(|part| part == source.as_bytes()));
}

#[test]
fn encoding_starts_with_its_version() {
    let encoded = parse_bytes(b"a", 7).unwrap();
    assert_eq!(encoded[0], encode::VERSION);
    assert_eq!(encoded[1..5], 8u32.to_le_bytes());
}

/// Runs of text inside a long link carry an index, not the URL.
#[test]
fn a_long_url_is_encoded_once() {
    let url = format!("https://x.y/{}", "z".repeat(75_000));
    let source = format!("[{}]({url})", "`a` b ".repeat(12_500));
    let encoded = parse_bytes(source.as_bytes(), 0).unwrap();
    assert!(encoded.len() < 600_000, "{}", encoded.len());
}

/// The licenses of what the app links are shown in its settings.
#[test]
fn every_linked_crate_has_a_notice() {
    let lock = include_str!("../../../Cargo.lock");
    let notices =
        include_str!("../../../ios/PhoenixMobile/Sources/Resources/ThirdPartyNotices.txt");
    // A workspace crate's lock entry also lists what only its tests use.
    let mut linked = declared(include_str!("../Cargo.toml"));
    linked.extend(declared(include_str!("../../phoenix-markdown/Cargo.toml")));
    let mut at = 0;
    while let Some(name) = linked.get(at).cloned() {
        at += 1;
        if name.starts_with("phoenix-markdown") {
            continue;
        }
        let heading = format!("\n{name} ");
        assert!(notices.contains(&heading), "no notice for {name}");
        let entry = lock
            .split("[[package]]")
            .find(|entry| entry.contains(&format!("\nname = \"{name}\"\n")))
            .unwrap();
        for dependency in entry.lines().filter_map(|line| line.strip_prefix(" \"")) {
            let dependency = dependency.trim_end_matches("\",");
            let dependency = dependency.split(' ').next().unwrap_or_default().to_owned();
            if !linked.contains(&dependency) {
                linked.push(dependency);
            }
        }
    }
    for name in ["pulldown-cmark", "bitflags", "memchr", "unicase"] {
        assert!(linked.iter().any(|linked| linked == name), "{linked:?}");
    }
    // What the standard library itself links.
    for name in [
        "addr2line",
        "adler2",
        "cfg-if",
        "foldhash",
        "gimli",
        "hashbrown",
        "libc",
        "miniz_oxide",
        "object",
        "rustc-demangle",
    ] {
        assert!(
            notices.contains(&format!("\n{name} ")),
            "no notice for {name}"
        );
    }
}

/// The names under `[dependencies]`.
fn declared(manifest: &str) -> Vec<String> {
    manifest
        .lines()
        .skip_while(|line| *line != "[dependencies]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once(' '))
        .map(|(name, _)| name.to_owned())
        .collect()
}

proptest! {
    #[test]
    fn any_bytes_return(source in prop::collection::vec(any::<u8>(), 0..400)) {
        let code = call(source.as_ptr(), source.len());
        prop_assert!(code == 0 || code == 1);
        prop_assert_eq!(code == 0, std::str::from_utf8(&source).is_ok());
    }

    #[test]
    fn any_markup_returns(source in "([-#>*_`~|\\[\\]()!<&:.\\\\ \\n1a^@]|https://){0,200}") {
        prop_assert_eq!(call(source.as_ptr(), source.len()), 0);
    }
}

#[test]
fn a_message_the_parser_panics_on_crosses_as_source() {
    let source = "> - [r]: u\n>       \n\nx";
    let expected = phoenix_markdown::Document {
        blocks: vec![phoenix_markdown::Block::Source(phoenix_markdown::Text {
            string: source.to_owned(),
            block_index: Some(0),
            ..Default::default()
        })],
        next_block_index: 1,
    };
    assert_eq!(
        phoenix_markdown_ffi::parse_bytes(source.as_bytes(), 0),
        Ok(phoenix_markdown_ffi::encode::document(&expected))
    );
}
