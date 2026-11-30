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

## Leaves (one PR each)

- (a) Parser and block model: `MarkdownDocument`, golden `block_index` and structure tables, text-preservation property test, link schemes. No views.
- (b) Blocks, lists, code and selection views. Waits for simulator access and the user's device scroll gate.
- (c) Tables.
- (d) Disclosures, REQ-CONV-025 in full. Waits for the user to keep that requirement or amend REQ-IOS-010. Until then every `<details>` shows as source and no anchor is stored.

42005 is blocked on (a) to (d), because (c) and (d) change `block_index`.

## Out of scope

File browsing and line-level prose comments.
