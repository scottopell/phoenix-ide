# Render Coordinator conversation-management tool calls cleanly in Ember transcripts (Compact + Expanded)

Deliver a reviewed PR (not merged, not deployed): passing `./dev.py check`, UI tests + typecheck, hosted CI green, clean Codex review with zero unresolved threads. Scope is strictly conversation-management tools. Do **not** touch `tracking` tool / Ember tracking-card rendering (a parallel PR owns it). Never `pkill` host-wide; sibling conversations are building here.

## Problem (verified in code)

In the web transcript, the Compact pill (`agentTurnToolStrip.ts`: `resultSummary ?? inputSummary`) and the Expanded card (`ToolUseBlock` in `MessageComponents.tsx`) only special-case a few tools. Everything else falls to `firstScalarInput` / `JSON.stringify(input)` and the raw result text.

- `inspect_task_proposal`, `decide_task_proposal`, `answer_conversation_question`, `create_conversation`, `rename_conversation`, `continue_conversation`: no summary, no card. Compact shows the first scalar input (for inspect/decide on a peer that is the `instance` UUID or a conversation ID).
- `send_conversation_message`: `sendOutcome` requires a top-level `'outcome' in structuredResult`. The federated receipt has `outcome` nested under `receipt`, so it dumps raw JSON.
- `watch_conversation` / `unwatch_conversation` / `list_watched_conversations` are wired to `WatchingResultView` / `UnwatchResultView`, which only understand **local** shapes. Worse than raw JSON: a remote list (`{subscriptions, has_more, next_cursor}`) and a remote unwatch (`{reference, ..., remote_confirmed}`) currently fall into `WatchingResultView`, which filters them out and prints a false **"No active watches."** A remote watch receipt (flat `RemoteSubscription` + `snapshot`) lacks `current_transcript_id` and also prints "No active watches." These are correctness bugs, not just polish.

## Server shapes to match (read before coding; re-verify against source)

Parsers must be validated against these Rust structs, not guesses. Tool results arrive as JSON text in the tool-result message; failures are plain text with `is_error`.

**`inspect_task_proposal`** — `Inspection` in `crates/phoenix-ide/src/task_proposal_actions.rs`, internally tagged by `state`:
- `state: "pending"` flattened `PendingProposal`: `product_conversation_id, transcript_id, task_file, title, priority (string, e.g. "p1"), kind ("taskmd"|"plain_markdown"|null), body, guard: {occurrence:{assistant_message_id, tool_use_id}, body_sha256} | null, decisions: {availability:"available", approve:{availability:"ready"|"blocked", reason?}} | {availability:"unavailable", reason}`.
- `state: "not_pending"`: `product_conversation_id, transcript_id, conversation_state`.
- `state: "withheld"`: `product_conversation_id, transcript_id, reason` (credential-shaped text, or plan too large).
- NOTE: the original request mentions a `not_waiting` state; the server's states are only `pending`, `not_pending`, `withheld`. Use the server's names.
- Remote results use the same shape; peer text may be wrapped by `PeerSuppliedText` markers — render as plain text.
- Peer identity is NOT in the result. Only the input `instance` (saved name or UUID) identifies the peer. `instance` is omitted or `"local"` for local.

**`decide_task_proposal`** — input `{instance?, product_conversation_id, transcript_id, guard, decision: approve|reject|request_changes, feedback?}`; result `DecisionOutcome`, tagged by `outcome` (`snake_case`):
- `applied {decision, occurrence}`, `replayed {decision, occurrence, claimed_at_us}`
- `stale {reason: "transcript_changed", current_transcript_id}` | `stale {reason: "proposal_changed", current: guard|null}`
- `not_pending {conversation_state}`
- `conflict {reason: "source_call_reused", prior_decision}` | `conflict {reason: "occurrence_decided_by_another_call", decision, claimed_at_us}`
- `refused {reason}`
- `decision` values: `approve|reject|request_changes` → label `Approved|Rejected|Requested changes`.
- Source of truth for the Coordinator-attribution caveat: tool description says the decision is recorded as made by a Coordinator, never the user.

**`send_conversation_message`** (`coordinator_tools.rs`):
- Local: `SendConversationMessageOutput`, tag `outcome`: `delivered|queued_as_steering {target:"@conv:…"|"@transcript:…", conversation_id, message_id}`, `rejected {target?, conversation_id?, message_id, reason_code, message}`. `display_data.recipient_identity` carries name/slug. Already handled by `SendConversationMessageView`; keep its behavior.
- Federated (`RemoteSendMessageResponse` in `api/federation.rs`): `{destination_instance_id, caller_instance_id, target: {kind:"product_conversation", product_conversation_id} | {kind:"transcript", transcript_id}, operation_id, receipt}` — `target` is an **object**, not an `@conv:` string. `receipt` is tagged by `outcome`: `accepted {acceptance}` | `duplicate {acceptance}` | `rejected {code, message}`. `acceptance = {admitted_message_id, accepting_transcript, stable_destination:{instance_id, product_conversation_id}, stable_navigation, accepting_transcript_navigation, accepting_message_navigation, disposition: "delivered"|"queued"}`. After the client rewrite each navigation is `{kind:"peer", url}` (absolute URL built from the peer base URL); `{kind:"app_local", path}` should still be parsed safely. `rejected.code` ∈ destination_mismatch, invalid_target, sender_not_allowed, target_not_found, idempotency_conflict, target_unavailable, authority_inactive, admission_rejected, busy, internal; `message` is peer-supplied text.
- The message preview comes from the tool **input** (`message`), not the receipt. Remote transport failures are plain-text errors ("remote send failed (delivery may be uncertain …)") — keep the uncertainty wording.

**`answer_conversation_question`** — input `{instance?, transcript_id, request_id, answers: {<full question text>: <answer>}, notes?}`; result tagged `outcome`: `answered`, `replayed`, `source_call_reused`, `not_handed_over`, `not_waiting {conversation_state}`, `stale_request {current_request_id}`, `answers_mismatch`, `stale_transcript {current_transcript_id}`, `refused {reason}` (`AnswerOutcome` in `api/federation/question_answers.rs`; verify the local path in `coordinator_tools/answer_question.rs` returns the same shape). Question count / first question come from the **input** `answers` keys. Local refusals can be plain-text errors; a peer without the capability returns an error JSON `{status:"peer_lacks_capability", capability, message}`.

**Watch family** (`coordinator_tools.rs`, `api/federation/subscriptions.rs`, `phoenix-db/src/federation_subscriptions.rs`):
- Local watch: existing `WatchSnapshot`. Local unwatch: `{product_conversation_id, ended}`. Local list: array of snapshots.
- Remote watch: `RemoteWatchReceipt` = flattened `RemoteSubscription {reference:{instance_id, product_conversation_id}, subscription_id, state: active|failed_gap|unsubscribed|revoked|source_closed, admitted_cursor, enrolled, pending_unsubscribe, event_profile: terminal_v1|terminal_and_waits_v2}` plus `snapshot: {transcript_id, state:{kind:"nonterminal"}|{kind:"terminal", outcome}}`.
- Remote unwatch: `{reference, subscription_id, local_stopped, remote_confirmed}`.
- Remote list: `{subscriptions:[RemoteSubscription], has_more, next_cursor}` (input `request: {op:"remote", instance, after}` / `{op:"local"}`; note the list input is wrapped in `request`).

**Create / rename / continue** (`conversation_action_tools.rs`, `conversation_action_tools/continuation.rs`; these use a single `request` object with an `op` discriminator, so input summaries must read `request.op`):
- `create_conversation` ops `options|read|create`; create input has `cwd`, `objective`, `workspace` (`managed_worktree` default | `use_this_checkout`), `start`, `request_id`. Results: `{status:"accepted", request_id, product_conversation_id, next}`, `{status:"options", cwd, projects, models, …}`, `{status:"unknown", request_id}`, and the read status `NativeCreationStatus {request_id, product_conversation_id, status, provisioning_stage, error, publication:{kind:"available", conversation_id, canonical_route}|{kind:"historical"}|null, …}`. The status words in the request (`published`, `ready`) are approximate; use the real ones above. A remote create returns an acceptance with `caller/destination` fields removed.
- `rename_conversation` ops `detail|read|rename`; rename results `{status: applied|replayed (historical)|stale|conflict|not_found|unavailable, receipt?:{operation_id, product_conversation_id, title, …}}`; detail returns `{status:"detail", canonical_route, detail, …}`.
- `continue_conversation`: inspect `continuation.rs` for the exact input/result (tests at the bottom show valid shapes).
- Verify whether these are also federated (`RouteTool`/`instance` selector) and whether `canonical_route` / `/c/<id>` links are available for link rendering.

## What to build

New isolated modules; only thin dispatch hooks in shared files.

- `ui/src/components/coordinatorToolSummary.ts` — pure functions: `summarizeCoordinatorToolInput(name, input)` and `summarizeCoordinatorToolResult(name, input, resultText)` returning a one-line string or `null`; plus the shared parsers/types for every shape above (hand-written type guards; valibot only if it is already the local convention for tool results — keep tolerant: unknown shape → `null` → existing fallback).
- `ui/src/components/CoordinatorManagementToolViews.tsx` (+ colocated `.css` imported from it, per CSS-ownership rule) — one card per tool, plus an exported safe-link helper.
- Hooks only:
  - `agentTurnToolStrip.ts`: in `summarizeToolInput` / `summarizeToolResult`, delegate for the covered tool names. Do not change `deriveToolStripItems` otherwise.
  - `toolInputDisplay.ts`: a `default`-adjacent delegation in `formatToolInput` so the expanded card's input line is `Approve · <title> · P1` style text rather than JSON.
  - `MessageComponents.tsx`: in `ToolUseBlock`, one branch in the existing result ternary (after the `toolActiveHighlight` branch so search highlighting keeps working, before the raw fallbacks). Replace the narrow `sendOutcome` / `watchJson` plumbing by delegating those names to the new module; keep `SendConversationMessageView`, `WatchingResultView`, `UnwatchResultView` exports working for existing tests (move or re-export, do not break `MessageComponents.test.tsx` imports).

### Per-tool presentation

Compact summary = one line, ≤ ~100 chars, leads with the substantive thing, never a bare instance UUID. Peer label rule: show the saved peer **name** when `instance` is a name; when it is a UUID show `peer ·` + first 8 chars with the full UUID in `title`/details. The UI has no peer-name lookup, so do not invent one.

1. `inspect_task_proposal`: `<title> · P1 · pending · <task_file> · on <peer>`; for `not_pending`/`withheld`, `Not waiting on a plan` / `Withheld` + reason. Expanded: header (title, priority badge, state, task file, peer, kind, decision availability incl. approve-blocked reason). `<details>` "Reviewed plan" containing the body as **plain text in a `<pre>`** (untrusted agent text: no markdown rendering, no HTML, no auto-links) and `<details>` "Guard" with `body_sha256` and `occurrence`.
2. `decide_task_proposal`: `Approved · Applied · <title-or-conv> · on <peer>`; `Requested changes · Applied · "<feedback preview>"`; stale/conflict/not_pending/refused with the reason. The proposal title is not in the input or result, so lead with the decision and outcome, then `product_conversation_id` short form, then peer. Expanded: decision + outcome headline with a distinct visual state (applied/replayed vs stale/conflict/refused), feedback preview (bounded, plain text), explicit caveat that the decision is recorded as made by a Coordinator, not by the user; `<details>` for guard, IDs, raw JSON.
3. `send_conversation_message`: Compact `Delivered|Queued|Rejected → <display name or short target> · on <peer> · "<message preview>"`. `duplicate` receipts read as a replay of an earlier acceptance (`Delivered (duplicate)` / `Queued (duplicate)`), not a new delivery. Expanded: recipient, peer, outcome, preview (bounded), links to the conversation and the accepting message, existing honest caveat "Accepted by Phoenix; recipient understanding or completion is not implied" for accepted outcomes, rejection code + peer text for rejected, `<details>` IDs/receipt. Keep local rendering (recipient identity from `display_data`, `Link` to `/c/…`) identical.
4. `answer_conversation_question`: `Answered · "<first question>" → "<answer>" (+N more) · on <peer>`; non-applied outcomes by name with their reason/ID. Expanded: question → answer rows (bounded, plain text), notes behind details, outcome heading, peer.
5. Watch family: unify local and remote shapes. Compact: `Watching <conv> · terminal_and_waits_v2 · active`, `Watch ended (remote confirmed)` / `Stopped locally; remote not confirmed`, `N watches on <peer>` (+ `more`). Expanded: `RemoteSubscription` rows (conversation link, state, event profile, enrolled/pending-unsubscribe flags, cursor), paging footer (`has_more`, `next_cursor` behind details), remote unwatch honest about `remote_confirmed=false`. Fix the false "No active watches" fallthrough: an unrecognized shape must fall back to raw output, not an empty-list claim.
6. `create_conversation` / `rename_conversation` / `continue_conversation`: Compact verb + subject (`Create · <cwd> · Use this checkout`, `Rename → "<title>" · applied`, `Continue · …`). Expanded: structured card with verb, cwd, workspace mode label (`Use this checkout` vs `Managed worktree`), objective preview (bounded), status, link to `/c/<conversation>` when the result gives a route/id. `accepted` must be worded as accepted-not-ready (the server's own `next` says "accepted does not imply ready").

### Safe rendering rules

- All text from peers or agents (plan body, feedback, message preview, reasons, titles) is untrusted: render as React text nodes only; truncate previews on grapheme-safe boundaries (`safePrefix` from `utils/textBounds`).
- One shared `safeNavigationHref(value)` that accepts only: app-relative paths matching `^/c/[^\s]*` (internal `Link`), or absolute `http:`/`https:` URLs (plain `<a target="_blank" rel="noopener noreferrer">`, shown with host). Reject `javascript:`, `data:`, protocol-relative `//`, userinfo-bearing URLs, control characters. Rejected values render as inert text.
- Never throw on an unexpected shape, cleared result, or error result: parsers return `null` and the existing generic rendering (with copy buttons and highlight support) takes over. Errors keep the red error styling; do not reinterpret `is_error` text as JSON success.
- Preserve the copy buttons and `toolActiveHighlight` / `inputActiveHighlight` behavior already in `ToolUseBlock`.

## Tests

- `ui/src/components/coordinatorToolSummary.test.ts` — table-driven parser/summary tests with realistic JSON for each tool in local and federated form, including: pending/not_pending/withheld; every decision outcome (`applied`, `replayed`, `stale` ×2, `not_pending`, `conflict` ×2, `refused`); send: local delivered/queued/rejected, remote accepted-delivered/accepted-queued/duplicate/rejected-with-code, transport error text; answer outcomes; all watch shapes; create/rename/continue shapes; malformed JSON, wrong types, empty result, arrays, huge strings.
- `ui/src/components/CoordinatorManagementToolViews.test.tsx` — component tests for each card: headline, peer label, `<details>` collapsed by default, link `href`s, `rel="noopener noreferrer"` on external links, `javascript:`/`data:`/`//` URLs rendered inert, plan body rendered as text (a body containing `<script>`/markdown/`[x](javascript:…)` stays literal), no crash on garbage.
- Extend `agentTurnToolStrip.test.ts` (Compact summaries incl. in-flight input-only summary, error result, cleared result), `toolInputDisplay.test.ts`, and `MessageComponents.test.tsx` (federated send now renders the card; local send/watch tests unchanged; remote list no longer says "No active watches").
- Add a fixtures-harness scenario (`ui/src/fixtures/toolResults/scenarios.ts`, family e.g. `coordinator-management`, `full` and `compact` densities) with realistic local + federated calls so the visual check is reproducible and `scenarios.test.ts`/`renderFixture.test.tsx` still pass.

## Verification

1. `cd ui && pnpm vitest run` (touched files first, then full), typecheck, lint; `./dev.py check` before pushing (use `PHOENIX_CHECK_WORKERS=1` if the host is busy; no host-wide `pkill`).
2. Rendered check with the fixtures harness in a browser at **1440×900** and **390×844**, Compact and Expanded: no horizontal overflow (assert `document.documentElement.scrollWidth <= innerWidth` and per-card `scrollWidth <= clientWidth`), long unbroken IDs/URLs wrap or truncate, `<details>` open/close works. Attach screenshots to the PR.
3. Open the PR, wait for hosted CI green, request/trigger Codex review, address every thread to zero unresolved. Do not merge or deploy. If `ui/src/generated` or Rust is untouched, say so; this task should be UI-only (no Rust, no wire changes).

## Out of scope

- `tracking` tool / `EmberTrackingCard` / observation messages.
- Any Rust or wire-format change; any new peer-name lookup API.
- Redesigning existing local cards beyond what unification requires.
