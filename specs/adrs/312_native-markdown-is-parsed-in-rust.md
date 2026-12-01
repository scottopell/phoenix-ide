# ADR-312: Native conversation Markdown is parsed in Rust

- **Status:** Accepted; unreferenced footnotes amended by ADR-339
- **Date:** 2026-11-30
- **Affects:** REQ-IOS-010, REQ-IOS-025; `phoenix-markdown`

## Context

The iOS client needs conversation Markdown as blocks with exact rendered text and UTF-16 ranges, because annotations store a block index and a range. The user wants parity with the web renderer.

A Swift parser over Foundation's Markdown was built and failed review. Foundation drops text silently, and the only way to find what it dropped was its source positions, which are wrong or missing after backslash line breaks, wrapped code spans and literal autolinks. Ordinary paragraphs were shown twice, which shifts every later block index. Stored indexes make such a defect a migration rather than a fix. Its pattern-matching also took seconds on hostile input.

## Options considered

Each was run on 48 inputs, including those that broke the Swift parser.

1. **Foundation with token conservation** in place of positions. 19 inputs fall back to showing the whole message as source, ordinary ones among them, and some losses stay invisible.
2. **cmark-gfm or Apple's swift-markdown.** macOS's system cmark-gfm was tested as a stand-in for swift-markdown, which was not available locally and was not itself tested. It discards extra cells and definitions without trace and reports some block positions wrongly. Foundation shows the same losses on the same inputs. The system library is private on iOS.
3. **pulldown-cmark in a Rust library.** Exact byte ranges for every event, 1.4 ms at 50,000 characters on the hostile inputs tried in this comparison, and already in the workspace. Not linear on every input: later review found two super-linear shapes, below.
4. **The web's own parser in JavaScriptCore.** Identical by construction, disclosures included, but super-linear on hostile input (14.4 s at 50,000 characters without a JIT) with a stack overflow on nested quotes.

## Decision

Option 3. The user approved shipping Rust in the iOS app. `phoenix-markdown` holds the parser and block model, forbids `unsafe`, and is tested on every platform the workspace builds on.

- **One version.** The crate inherits the workspace's pulldown-cmark, so one lock entry serves it and the server. A second copy could drift and change stored block indexes.
- **Parity is checked, not remembered.** Vectors generated from the web renderer are asserted by the web's tests and the crate's. Intended differences are listed by name in the parity document.
- **The web decides what is shown.** Footnotes render, reference definitions are hidden, cells beyond the header's columns are dropped, and an empty fence is an empty box, as on the web. Earlier drafts kept these as source because Foundation lost them by accident; here they are the renderer's rules.
- **Fallbacks.** Raw HTML is shown as source. Containers nested past a fixed depth are shown as source, so a message cannot overflow a small stack. Because that applies after pulldown-cmark has parsed, two costs are bounded before it runs, and a message over either bound is one source block: container marks and indentation on one line, since each line is matched against every open container (8.2 s at 150 KB unbounded, 0.11 s at the bound), and the bytes it could read again at lines with `[^`, 128 MiB in all. The first counts marks wherever they stand rather than follow pulldown-cmark's prefix grammar, which three narrower counts got wrong; a property test holds it at or above the depth pulldown-cmark reaches. A panic in the parser is caught at the entry point and the message is one source block: every profile that ships unwinds. Source is not rewritten to avoid panics or to reach parity, because each rewrite tried (stand-ins for control characters, a blank line before a pipe-less table, emptied blank lines) lost or changed text on some input. The one exception is a separator after a bracket, which keeps footnotes the parser would drop and is removed from everything shown. Links open only http, https and mailto, and images are never loaded: stricter than the web, for privacy.

## Consequences

- **Positive:** Exact ranges and indexes, time bounded by the two limits above rather than linear by construction, and one parser version for the server and the native client.
- **Negative:** pulldown-cmark takes more text for footnote definitions than the web does, and a note that nothing refers to is hidden. Most of the text loss that remains comes from this; the parity document lists every known case.
- **Negative:** Building the iOS app needs a Rust toolchain. Parsing crosses a foreign-function boundary.
- **Negative:** The two parsers differ on rare inputs, chiefly a bare URL with markup directly against it. A pulldown-cmark upgrade can move block indexes; the vectors must show it, and the upgrade then needs a decision about stored anchors.
- **Negative:** The web's disclosure recognizer depends on its tokenizer and is rewritten rather than reused: root blocks come from pulldown-cmark and the inline rules are the web's, ported. Accepted envelopes are marked in the source with noncharacters the message does not have, so one parse shares definitions and footnotes; unless every marker is read back, the message is parsed again without disclosures.
- **Negative:** A single line with more than 256 container marks and steps of indentation, even inside a code block, shows its whole message as source, and link targets with control, invisible or reordering characters are refused. Both are stricter than the web and accepted.
- **Neutral:** An ordered list directly after indented code is a list here, as CommonMark has it, and a paragraph on the web. It is kept as a listed difference.
- **Neutral:** Syntax highlighting and diagrams are outside the parser.

## References

- [ADR-309](309_ios-feedback-starts-from-durable-transcript-annotations.md)
- `specs/ios_client/markdown_parity.md`, REQ-CONV-025
- `phoenix_markdown::parse`, `parityBlocks`
