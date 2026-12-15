# Restore Slack gateway admission after Slack MCP thread-format drift; layer the parser

Live `slack_read_thread` output (seen on v0.13.2-rc.41) no longer parses, so
the gateway fails every source read with `Unrecognized exact-message envelope`
and the submission-channel scan stays stuck on its persisted cursor. Fix the four
confirmed shifts, rebuild the thread parser in layers so harmless connector
framing changes stop being outages, and keep every trust invariant strict.
Deliver a reviewed PR (passing local checks, hosted CI, clean Codex review with
zero unresolved threads). **Do not merge or deploy.**

All code is in `crates/phoenix-ide/src/slack_gateway/slack.rs` (tests in that
file and `scheduling_tests.rs`). Read `specs/slack-gateway/requirements.md` and
the `.allium` files first; they are normative.

## Fixture rule (hard)

No real workspace names, channel names/IDs, user emails, or message content
anywhere in the diff, test names, commit messages or PR text. Use synthetic
values only (`#example-channel`, `CEXAMPLE1`, `UOWNER`, `user@example.com`,
`fixture.slack.com`, canary strings such as `CANARY-BODY`).

## What changed in the connector (current code assumptions that break)

| # | Live shape | Code that breaks |
|---|---|---|
| 1 | `Channel: #name (CID)  ` (+ optional `Participants: ...` in DMs/group DMs) and blank lines **before** `=== THREAD PARENT MESSAGE ===` | `thread_source()` requires the sentinel at byte 0 |
| 2 | `=== THREAD REPLIES (1 of 1 replies) ===` / `(1 of 1 reply)` / `(7 of 7 replies)` next to legacy `(1 total)` | `verify_thread_reply()` hard-codes `(1 total)` |
| 3 | Parent body ends with `Thread: N replies (latest: ...)` (blockquoted `> Thread: ...` in the live layout), either before or after `Reactions: ...` | `message_body()` / `source_reactions()` only look at the last line for `Reactions: `; instruction, prefix and forwarded-note split see the extra line |
| 4 | `No thread messsages` may be corrected to `No thread messages` | `available_source()` hard-codes `\n\nNo thread messsages` |

## Design: four layers, each fail-closed

Replace the string surgery in `thread_source` / `verify_thread_reply` /
`available_source` with a small parser that takes `(text, expected_channel,
expected_ts, TextLayout)` and returns a typed envelope. Keep it private to
`slack.rs`.

1. **Preamble.** Only at the very start of the text, before the first sentinel.
   Accept zero or one `Channel: <name> (<ID>)` line (trailing spaces OK; take the
   *last* parenthesised group so names containing parentheses work; ID matches
   `[CDG][A-Z0-9]+`), then optionally one `Participants: ...` line (only after
   `Channel:`), and blank lines. If `Channel:` is present its ID **must equal
   `hit.channel`**; mismatch, a second `Channel:`, `Participants:` without
   `Channel:`, or any other pre-sentinel text fails closed. Absent preamble stays
   valid (legacy). Anything after the first sentinel is never preamble, so a body
   containing `Channel: #fake (COTHER)` is inert. `thread_source` therefore needs
   the expected channel; thread it from every call site (exact read, root
   context read, reply read).
2. **Header and layout decode.** Header lines (`From:`, `Time:`, `Message TS:`)
   tolerate trailing spaces only. `TextLayout::decode` keeps its strict `> ` /
   `>` rule but applies only to the body region. In the Blockquoted layout any
   column-0 line in a body region is a framing error, so a column-0
   `=== THREAD ...`, `--- Reply N of M ---`, `From:` or `Message TS:` can only be
   connector structure. Plain layout keeps today's semantics (it has no quoting
   to rely on); do not claim more there.
3. **Entry and divider grammar.** `=== THREAD PARENT MESSAGE ===` + exactly one
   `From:`/`Time:`/`Message TS: <exact ts>` header + body, then exactly one of:
   - terminator `\n\nNo thread messages?` + optional trailing whitespace, and
     nothing after it;
   - `\n\n=== THREAD REPLIES (<hdr>) ===\n\n` where `<hdr>` is `N total` or
     `K of N repl(y|ies)`, followed by `--- Reply i of n ---` entries.
   Anything else after a divider fails closed. For reply verification require
   exactly one reply (`--- Reply 1 of 1 ---`, displayed count 1), one entry
   header only, no second `--- Reply` / `=== THREAD` structure and no trailing
   content, with `Message TS == hit.ts`, author equal to the exact read's author
   (verifiable `U`/`W`/`B` ID), and body equal to the exact-read body. `(1 of N)`
   with `N>1` is an assumption; pin it with a test and note it in the PR. On
   root-context reads the replies section is bounded context only; validate its
   framing but do not require a count of one. Replace the `rsplit_once` hack and
   the synthetic-sentinel re-parse in `verify_thread_reply`.
4. **Ordered footer peeling** on the decoded parent body, last lines first, at
   most one `Thread:` and one `Reactions:`, in either order:
   - `Reactions:` keeps today's rule: peeled only against independent
     `slack_get_reactions` counts; with non-empty counts a matching footer is
     required.
   - `Thread: <N> repl(y|ies) (latest: <non-empty>)` is a connector footer only
     for a root message (`hit.root == hit.ts`). It is unverifiable from text, so
     corroborate it with the root context read that already happens for every
     accepted source: the replies header total must equal `N`. If it does not
     (including no replies section), the line was owner text: keep it in the body
     and recompute `body`/`instruction`/forwarded-note split from the unpeeled
     text. A `Thread:` line on a reply source is never a footer. Decide in the PR
     how to sequence this without extra Slack calls; the trigger-emoji prefix is
     at the start of the body, so the late recompute only affects the instruction
     text and equality checks.
   - Fix `source_reactions`'s `needs_reactions` test (`raw.lines().last()`) so it
     looks at both candidate footer positions after a tentative `Thread:` peel.

Keep every invariant strict and unchanged: configured workspace host/alias,
channel ID match (search permalink and now preamble), exact `Message TS`,
verifiable author ID, independent reactions evidence, exact reply-to-root
membership, forwarded-note boundary, `pagination_info` completeness, one-message
windowed exact read.

## Safe structural diagnostics

Today parse failures are bare strings (`Unrecognized exact-message envelope`)
that reach the DB last-error and give no clue which layer broke. Add a small
`EnvelopeStage` enum (preamble, channel-mismatch, header, divider, terminator,
reply-isolation, footer, reactions...) and a body-free summary: stage, layout,
`preamble: absent|channel|channel+participants`, sentinel/divider presence,
reply count, footer kinds seen. Append it to the returned error and emit one
`tracing::warn!` at the failure site in `available_source` (fixed vocabulary
only). **Never** log message text, names, emails, tokens, channel IDs, user IDs
or timestamps. Test it with a canary body and assert the canary never appears in
the error or captured log output.

## Other brittleness audit (do in this PR if small, else list in the PR)

Check and harden: trailing whitespace/newlines around `pagination_info` and
terminators, `Time:` shape, `Channel:`/`Permalink:` header trailing spaces in
`parse_search_hits`, empty-search sentinel variants. Out of scope (note only):
`ReactionEvidence::parse` format, send receipts.

## Tests (generalized fixtures only)

Unit tests in `slack.rs`, workflow tests in `scheduling_tests.rs`:

- Legacy shape and live shape (`Channel:` preamble, blockquoted body,
  `Thread: N replies (latest: ...)`, `(1 of 1 replies)`/`reply`, both terminator
  spellings with trailing whitespace) through all workflows: **Inbox**
  (submission note + forwarded context), **Prefix**, **Reaction** on a parent
  and on a reply, **Saved**.
- Parent with replies **and** reactions in both footer orders.
- Owner-authored body text resembling `Thread: 2 replies (latest: ...)`,
  `Reactions: ...`, `Channel: #fake (COTHER)`, `=== THREAD PARENT MESSAGE ===` is
  preserved and does not change the verdict (including a `Thread:` line with no
  matching replies header).
- Fail closed: mismatched `Channel:` ID; forged/second `Channel:`; missing or
  forged `Message TS`; forged `From:` author in the body; incomplete pagination;
  two replies in a windowed read; trailing content after a divider; unheaded
  `Message TS:`; reply from a different author.
- Preamble variants: `Participants:` line, trailing spaces, no preamble.
- Diagnostic test (above).
- **Stuck-cursor recovery:** in `scheduling_tests.rs`, seed an `inbox_scan`
  cursor mid-scan (reuse `seed_retained_submission_cursor`), run a pass where the
  exact read fails to parse (e.g. mismatched preamble) and assert the cursor is
  retained and the failure recorded; flip the fixture to the live shape, run the
  next pass, and assert the hit is accepted, the cursor advances, the failure is
  cleared, and no manual DB edit was needed.

## Docs

Update `specs/slack-gateway/executive.md` (status/verification only) to describe
the generalized connector envelope coverage: preamble, replies header forms,
thread-summary footer, terminator spelling, safe diagnostics, stuck-cursor
recovery. Add a requirement line only if the behavior is genuinely new
normative content; no task/PR references in `requirements.md`/`.allium`.
Run the `specs/AUTHORING.md` checklist if a spec file changes.

## Done when

- `./dev.py check` passes locally; the PR is open with hosted CI green.
- A Codex review is requested and returns clean, with zero unresolved threads
  (fix and re-request until so).
- PR description lists: the four shifts, the layered design, the `Thread:`
  corroboration decision, the `(1 of N)` assumption, and the out-of-scope notes.
- Not merged, not deployed.
