# Render `tracking` tool calls in plain language (Compact + Expanded)

Ember's `tracking` tool is ~25% of its tool calls. Compact mode shows raw UUIDs / JSON
(`firstScalarInput` → `request: …`), and Expanded shows a JSON wall. Make both modes answer
*what did Ember do, to what, did it work?* Scope: transcript rendering of `tracking` only.
No new sidebar/panel/page. Keep clear of the parallel conversation-management tool-cards PR:
`MessageComponents.tsx`, `agentTurnToolStrip.ts`, `toolInputDisplay.ts`, `searchProjections.ts`
get **thin dispatch hooks only**; all logic lives in new modules.

Deliverable: reviewed PR, local checks green (`pnpm test`, `pnpm typecheck`, lint, `./dev.py check`),
hosted CI green, clean Codex review with zero unresolved threads. **Do not merge or deploy.**
No host-wide `pkill` (sibling conversations build on this host).

## Real wire shapes (verified in source; implementer must re-verify)

Tool: `crates/phoenix-ide/src/coordinator_tools/tracking.rs` (input schema + dispatch);
types: `crates/phoenix-db/src/coordinator_tracking.rs`, `coordinator_scanner.rs`.

**Input is wrapped:** `{ "request": { "op": …, … } }` (like bash). Unwrap `input.request`.

| op | input fields | success result (JSON text in `content`) |
|---|---|---|
| `coverage` | `after_member?` | `{captured_at_us, summary{enrolled_members, pending_live_members, pending_historical_members, generation_stale_members, blocker?, next_resume_at_us?}, members[], has_more, next_member?, omitted_members}`; `blocker` ∈ route_unavailable, global_budget_paused, historical_budget_paused, retry_backoff, invalid_output, source_overflow, source_unavailable, inference_failed |
| `list` | `after?`, `include_retired` | `{registry_revision, active_count, review_required_count, items[{id,kind,title,title_truncated,disposition,revision,review_required,latest_evidence_ordinal}], has_more, next_cursor?, omitted_count}` |
| `read` | `id`, `after_evidence_ordinal`, `before_retirement_revision?` — **no title** | `TrackingDetail`: `{registry_revision, item{id,kind,title,note,disposition{state: tracking\|resolved\|dismissed, reason?},revision,resumption{state: review_required{historical_note,latest_evidence_ordinal,reviewed_evidence_ordinal} \| reviewed{resumption,reviewed_evidence_ordinal}},…_us}, references[], evidence[[ordinal,{instance_id,transcript_id,message_id,quotation}]] (**tuples**), next_evidence_ordinal?, evidence_is_historical, page_source_availability, retirement_history[{item_revision,disposition,reason,recorded_at_us}], next_retirement_revision?, omitted_retirement_count, recorded_by_ember?, recorded_by_scanner?, page_scanner_evidence_provenance[]}` |
| `record` | `record{kind,title,note,resumption,references,evidence}` | receipt |
| `update` | `id, expected_revision, kind, title, note, resumption, reviewed_evidence_ordinal, references` | receipt |
| `append_evidence` | `id, expected_revision, evidence[]` | receipt |
| `retire` | `id, expected_revision, disposition: resolved\|dismissed, reason` | receipt |
| `reopen` | `id, expected_revision, evidence[]` | receipt |

Receipt (all mutations): `{outcome: applied|replayed|unchanged, item_id, item_revision, registry_revision}`.

**Key consequence:** only `read`/`list` results and `record`/`update` *inputs* carry a title.
`retire`, `reopen`, `append_evidence` have only an id in both input and receipt. Titles for those
must come from an id→title hint map built from the other tracking calls visible alongside them
(same agent message / same tool-only turn group: `read` result `item.title`, `list` items,
`record`/`update` input title; a `record` receipt's `item_id` pairs with its input title).
When no title is known, fall back to `item <first 8 chars of id>` — never a bare full UUID.
Thread the map as an optional parameter (e.g. `deriveToolStripItems(..., trackingTitles?)`;
`ToolOnlyAgentTurnGroup` already has all members; `AgentMessage` has its own `toolResults`).
Cross-turn lookup is out of scope.

**Errors** are plain text (`ToolOutput::error`; `DbError::Serialization` → prefix
`Serialization error: Tracking: `). Known messages to translate (keep raw text behind expansion):
`revision conflict; read the item again` → "Revision conflict — reread needed";
`already retired; read retained reason`; `retired item requires explicit reopen`; `item not found`;
`call identity reused with changed intent`; `blank or oversized text` / `… exceeds N serialized JSON bytes …`;
`Tracking durability is unclassified`; `Runtime admission closed`; serde `unknown field` / `missing field`;
anything else → "Tracking failed" + truncated first line.

## Build

1. **`ui/src/components/trackingToolSummary.ts`** (pure, no React). One tolerant parser/summarizer:
   `summarizeTrackingCall({input, resultText, isError, hasResult, titleHints}) → { op, summary line,
   title, titleSource, kind?, outcome label, tone (ok|attention|error|pending), detail fields… }`.
   - Lead with verb + title + outcome: `Reviewed tracking item · <title> · rev N` (add
     `new evidence to review` when `resumption.state==='review_required'`),
     `Updated tracking item · <title> · applied`, `Recorded tracking item · <title>` + kind
     (`Requested work` vs `Bookmark`), `Retired … · resolved|dismissed`, `Reopened …`,
     `Appended tracking evidence · <title or short id>`, `Listed tracking items · N active · M need review · more`,
     `Checked tracking coverage · <blocker or "no blockers"> · N pending`.
   - Outcome `replayed` / `unchanged` shown as such (not "applied").
   - No result yet → pending wording; cleared/empty result → input-only summary; malformed/unknown op/partial JSON →
     safe generic fallback (`tracking · <op or "call">`), never throws.
   - Treat all stored text as untrusted data: output plain strings only; render via React text nodes
     (no `dangerouslySetInnerHTML`, no markdown/HTML interpretation); truncate with `safePrefix`.
2. **Compact mode.** Hook in `deriveToolStripItems`: for `name==='tracking'` set `inputSummary`/`resultSummary`
   from the module (add one optional field, e.g. `tracking?: …`, on `ToolStripItem` if needed for tone/group info).
   Error items must stay `isError` and show the human error summary. Check phone width (390): summary text must wrap/clamp
   within the card, no horizontal overflow (CSS in a colocated `TrackingToolView.css` or a small block; avoid
   growing `index.css`).
3. **Grouping repeated reads (Compact).** Pure `groupTrackingReads(items)` in the new module: consecutive items that are
   `tracking` + `op:read` (optionally also successful `list`/`coverage` housekeeping) + has result + not error collapse
   into one group chip `3 tracking reads` with titles in `title`/aria; click toggles an inline list of the individual
   compact cards (each still opens its own detail via the existing `onExpand`). A failed/conflict call, or a pending
   one, **breaks the group and renders as its own visible card**. Implement as a small `TrackingReadGroup` component
   rendered from `CompactToolStripImpl` (one dispatch branch). Group state is local UI state; keys stay stable per
   `ownerMessageId-toolId`. A run of 1 renders as a normal card.
4. **Expanded mode.**
   - `toolInputDisplay.ts#formatToolInput`: `case 'tracking'` returns the input-only plain summary (no result available there).
   - `MessageComponents.tsx#ToolUseBlockImpl`: one early dispatch (like `skill`) to new
     `ui/src/components/TrackingToolView.tsx` (+ `TrackingToolView.css`), which renders its own `tool-block` shell
     (keep `data-tool-id`, header name + `renderToolCardState`, copy button, error styling) so compact-expand scroll-to still works.
   - Card top: op verb, kind badge (`Requested work` / `Bookmark`), title, outcome/disposition, note / resumption /
     retirement reason when present, plain-language error with raw error in `<details>`.
   - Collapsed `<details>` disclosures: evidence quotations (with ordinal), source locators/references (conversation/message/PR),
     revision numbers & registry revision, scanner provenance (`recorded_by_scanner`, `page_scanner_evidence_provenance`,
     `recorded_by_ember`), `Raw input` and `Raw output` JSON. Copy button copies raw input JSON as today.
   - Find-in-conversation: `agentTurnSources` in `viewer-find/searchProjections.ts` emits `formatToolInput(...).display`
     as the `tool-use-input` fragment and an opaque/terminal fragment for the result. Since the card no longer shows raw
     JSON, make the visible header summary the single searchable `tool-use-input` fragment (one `tracking` branch in
     `searchProjections.ts` using the shared summarizer with the paired result; skip opaque result fragments for
     tracking results unless that text is visibly rendered), rendered with `renderHighlightedText` + the existing
     `inputActiveHighlight`. Add/adjust projection tests so no match targets invisible text.
5. **Responsive.** Verify in a real browser (`./dev.py up`; seed scenario or fixture) at 1440×900 and 390×844,
   Compact and Expanded: no horizontal scroll (`document.documentElement.scrollWidth <= innerWidth`), long titles/UUIDs wrap
   (`overflow-wrap:anywhere`, `min-width:0`), details disclosures usable on touch. Attach screenshots to the PR.
   Optionally add a `fixtures/messageList` scenario with representative tracking calls (read, conflict, grouped reads).

## Tests (Vitest; extend existing files + new ones)

- `trackingToolSummary.test.ts`: every op × (success, pending, cleared/empty result, malformed JSON, unknown op, wrong
  types, missing `request` wrapper); `read` title comes from result; retire/reopen/append_evidence use hint map then
  short-id fallback; `replayed`/`unchanged`; review_required wording; kind badge for requested_work vs bookmark;
  every known error string incl. `Serialization error: Tracking: revision conflict; read the item again`.
  Fixtures mirror the Rust serde output above (evidence as `[ordinal, {…}]` tuples).
- `agentTurnToolStrip.test.ts`: tracking items get human summaries (no UUID when a title is available), errors stay `isError`,
  other tools unchanged; grouping (run of 3 reads → 1 group; conflict between reads splits; error never hidden;
  pending never grouped; reads separated by another tool are not merged).
- `TrackingToolView.test.tsx` / `MessageComponents.test.tsx`: summary at top; details collapsed by default and containing
  quotations/refs/revisions/raw JSON; HTML-looking title/note/quotation (`<img onerror>`, `<script>`) rendered as text;
  error card shows plain summary with raw error in `<details>`; compact group chip expands to individual cards and each
  card's click still calls `onExpand` with the right `{toolId, ownerMessageId}`; failed read in a run stays visible outside the group.
- `searchProjections.test.ts`: tracking summary fragment is searchable and highlight lands on visible text; no fragment for hidden raw JSON.
- Run in `ui/`: `pnpm test`, `pnpm typecheck`, `pnpm lint`, `pnpm lint:css`; then `./dev.py check`.

## Process

- Separate branch/PR from the conversation-management tool-cards work. Commit in logical pieces (`feat(ui): …`).
  Use `prs-for-busy-folks` for the PR description; include before/after screenshots at both widths.
- Wait for hosted CI; get Codex review; resolve every thread; re-run checks after fixes. Do not merge/deploy.
- Specs: if `specs/` has a transcript/tool-rendering requirement area, add a timeless REQ for tracking cards and update its
  `executive.md`; skip if none fits.

## Limits to state in the PR

- Titles for `retire`/`reopen`/`append_evidence` resolve only when a sibling call in the same message/turn group revealed
  them; otherwise a short id is shown (receipts carry no title).
