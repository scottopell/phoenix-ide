# ADR-339: Native Markdown shows footnotes that nothing refers to

- **Status:** Accepted; amends ADR-312
- **Date:** 2026-11-30
- **Affects:** REQ-IOS-010, REQ-IOS-025; `phoenix-markdown`

## Context

ADR-312 has the web decide what is shown, and both renderers hide a footnote definition that nothing refers to. pulldown-cmark takes more lines for such definitions than the web does: labels with spaces, and a tag's line after a note. Text that the web shows as a paragraph is then taken as an unreferenced note and hidden. That is most of the text loss left in the native parser, and the lines it takes are ordinary in prompts (`[^1]: Note text` followed by an instruction block).

## Options considered

1. **Keep hiding them.** The same rule as the web, and the same block indexes. Loses text the web shows.
2. **Show every unreferenced definition where it stands, after its label.** Nothing the parser took by mistake is lost. Native then shows definitions the web hides, and later block indexes count them.
3. **Decide per definition whether the web would also have hidden it.** Needs the web's grammar for definitions, which ADR-312 records as having been approximated wrongly before.

## Decision

Option 2, which the user chose. The definition's blocks stand where it is written, the first preceded by `[^label]:`. A definition that a shown reference resolves to is unchanged: numbered, at the end. Only references from the body, and from notes it reaches, count, so a note referred to only by an unreferenced note is itself shown in place. A hidden repeated definition refers to nothing. A later definition of a label that is referred to stays hidden, as on the web: the first one wins.

## Consequences

- **Positive:** A line taken as a note by mistake stays readable, and a reply that defines a note it never cites still shows it.
- **Negative:** Native shows text the web hides. The parity document lists this.
- **Negative:** Texts after such a note have a higher block index than the web's visible texts would give. No annotation anchor is stored yet, so nothing is migrated.
- **Negative:** While a message streams, a note is shown in place until a reference to it arrives, and then moves to the end. A repeated definition of that label is shown in place until then, and disappears. Later block indexes change with both; what the user opened is kept by the disclosure's place among the message's disclosures, which notes do not change. That place does change while a disclosure inside another one streams: it counts until the outer one closes, and then neither is a disclosure, so what was opened can move to the next one.
- **Neutral:** A repeated definition of a referred-to label is still lost with whatever it took in.

## References

- [ADR-312](312_native-markdown-is-parsed-in-rust.md)
- `specs/ios_client/markdown_parity.md`
