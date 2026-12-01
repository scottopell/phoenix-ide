# Complete iOS vNext Markdown rendering

## Outcome

Render conversation Markdown as readable native content rather than inline-only attributed text, with natively selectable text in every block (REQ-IOS-010, audit Phase 1b). Message annotations (42005) anchor to this layer.

## Dependencies

None. Starts with a throwaway spike, no product code: a non-editable TextKit 2 `UITextView` per block with `editMenuForTextIn`, sized inside a long `LazyVStack`, against what SwiftUI `Text` selects on the supported iOS versions. The renderer brief follows from its result.

## Scope

Catalog the Markdown grammar Phoenix emits, then create numbered leaf tasks for bounded renderer families such as fenced code, tables, lists, links, images, block quotes, and streaming/finalized consistency. Take the grammar catalog from the web `conversationMarkdown.tsx`, `conversationMarkdownTable.tsx` and `markdown-disclosures/`. Reuse shared parsing policy where possible without coupling the client to web DOM behavior.

## Acceptance

- Common Phoenix Markdown structures are legible and stable on phone and tablet widths.
- Streaming and finalized forms do not materially disagree.
- A fixture scenario covers each structure, and text in every finalized block is selectable to a sub-range.
- Unsupported or malformed input degrades visibly without losing source text.
- The queue is divided into independently reviewable renderer tasks.

## Out of scope

File browsing and line-level prose comments.

## Leaves (one PR each)

- (a) Parser: `crates/phoenix-markdown` (ADR 312), its C boundary, and the Swift rows built from it, with golden `block_index` tables.
- (b) Blocks, lists, code, links and selection views.
- (c) Tables.
- (d) Disclosures, REQ-CONV-025 in full. Until then every `<details>` shows as source.
- (e) Streaming tail.

Merging any view leaf waits for the user's device scroll gate. 42005 is blocked on all leaves, because (d) changes `block_index`.
