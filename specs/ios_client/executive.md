# iOS Client — Executive Summary

## Current Status

The native companion implementation is shipped on `main`. The app lives in
`ios/PhoenixMobile/` (SwiftUI,
iOS 17+; its one third-party dependency is the Rust parser in
`phoenix-markdown`, with what that links; Xcode project generated via XcodeGen
from `project.yml` — see `ios/README.md` for build instructions).

Swift is outside `./dev.py check` (Linux lanes); the iOS client has its
own CI job (`.github/workflows/ios.yml`, macOS runner) that generates the
Xcode project and runs the unit-test target on a simulator for any change
under `ios/`.

The connection, foreground/background, delivery-ownership, replay, cache,
and hard-deletion lifecycle is normative in `ios_client_lifecycle.allium`.
It composes with the existing server SSE and user-message queue contracts
rather than duplicating their state machines.

The shipped client still consumes legacy server project/mode vocabulary where the server emits it. The normative grounding surface instead binds files to exact attached WorkScopes and does not expose Project or hidden GitRepository as a mobile grouping or lifecycle object; the full file-browser and file-review annotation suite (`REQ-IOS-019` through `REQ-IOS-021`) remains deferred per ADR-309, while ADR-406 adds a narrow tap-only, root-bound read-only document sheet for in-conversation file links and an explicit same-origin web handoff for allowlisted web-only SPA routes.

Unit coverage follows a contract-test pattern (see `ios/README.md`
"Testing"): pure components get one test per rule of the contract they
implement. An opt-in live-server XCUITest covers first-run TLS setup, mock
conversation creation, optimistic-send reconciliation, and cold relaunch;
it is isolated from the ordinary CI scheme. Coverage includes SSE framing and typed
hard-delete decoding, the outbox delivery and real-disk durability rules,
versioned-store downgrade protection, typed conversation states and chat
eligibility, question encoding, image processing, attention diffs, bash
result parsing, certificate-pin decisions, legacy conversation decoding,
and reducer ordering/hard-delete behavior. Remaining verification steps:
on-device build and an airplane-mode queue/drain test pass.

Slack gateway input provenance is a typed origin with an exact request source
link. Scheduled reminders retain their reminder ID and label without human-input
authority or cross-source navigation. Conversation snapshots use version 3 and
migrate version-1 and version-2 envelopes; older writers are fenced from
overwriting the expanded origin vocabulary.
Wire-model type checking is available locally; simulator execution remains a
separate qualification when no simulator runtime is installed.

The reminder-origin and snapshot-version regressions compile with the full app
and unit-test target under Xcode's iOS 26.5 simulator SDK. Local execution is
unqualified: the simulator runner failed with `IDEPseudoTerminalDomain` code 7
and `NSPOSIXErrorDomain` code 6 because the host exhausted its pseudo-terminals.
The hosted iOS job remains responsible for executing these unit regressions.

## Requirement Coverage

| Requirement | Surface |
|---|---|
| REQ-IOS-001 offline rendering | `DiskStore`, `ConversationListStore`, `ConversationSession` snapshot load |
| REQ-IOS-002 offline queue | `Outbox` (contract), `ConversationSession.send/drainOutbox` |
| REQ-IOS-003 idempotent delivery | `Outbox.enqueue` (localId = message_id), `ConversationSession.inFlight` |
| REQ-IOS-004 auto drain | drain triggers in `ConversationSession` + `ConnectivityMonitor` observers |
| REQ-IOS-005 SSE + reconnect | `ios_client_lifecycle.allium`, `SSEParser`, `PhoenixEvent`, `ConversationSession.streamLoop`; the list stream: `AppModel.startAggregateEventStream`, `readListStream`, `applyStreamList` (`ForegroundReconnectTests`, `ReconciliationIdentityTests`). Pull to refresh and Retry connect the stream anew (`AppModel.refreshList`); Close takes its list change from the stream and reads the conversation itself. The read cursor still reads the list over HTTP for each advance (REQ-IOS-023) |
| REQ-IOS-006 steering visibility | `Outbox.markAccepted(steering:)`, `OutboxEntryView` |
| REQ-IOS-007 connectivity transparency | `OfflineBanner`, `ConnectionStateBar`, composer send tint |
| REQ-IOS-008 auth/TLS | `PhoenixAPI` (Bearer), `ServerTrustDelegate` + `CertPinStore` (TOFU pinning), `Keychain` |
| REQ-IOS-009 creation flow | `NewConversationView`, `ConversationCreation` (ADR-345), `NewChatDraft` (the form's draft per server; `NewChatDraftTests`) |
| REQ-IOS-010 rendering | Block Markdown and sub-range selection not started (`tasks/04008-p1-ready--ios-vnext-markdown-rendering.md`); otherwise `MessageViews.swift` (generic fallback), `ToolViews.swift` (dispatch + native bash/think renderers), `ConversationSession.toolUseIndex` (result join) |
| REQ-IOS-011 typed state | `ConversationState.swift` (decode + fallback, tested), `StateViews.swift` (rendering, `BoundedStateCard`), `StateDetail.swift` (the one value shown, tested) |
| REQ-IOS-012 action policy | `ConversationAction.swift` (policy axis), `ConversationSession.perform`, `AppModel.archive` |
| REQ-IOS-013 task approval | `TaskApprovalCard` (StateViews.swift), approve/reject/feedback actions |
| REQ-IOS-014 versioned persistence | `DiskStore.saveVersioned/loadVersioned` (tested), per-store schema version constants |
| REQ-IOS-015 image attachments | `AttachmentViews.swift`, `ImageProcessing` (tested), composer PhotosPicker, outbox `images` |
| REQ-IOS-016 question answering | `QuestionCard.swift`, `QuestionAnswers` encoder (tested), respond/dismiss actions |
| REQ-IOS-017 coordinator access | `ConversationListView` pinned Ember button → `AppModel.openCoordinator`; `ConversationView.navigationTitle` uses session identity before the first snapshot |
| REQ-IOS-018 advisory nudges | `AttentionMonitor` (diff tested), `BackgroundRefresh`, `NotificationRouter` |
| REQ-IOS-019 grounding/files | Deferred (ADR-309) (`tasks/04009-p3-blocked--ios-vnext-grounding-files.md`) |
| REQ-IOS-020 prose reader | Deferred (ADR-309); `tasks/04010-p3-blocked--ios-vnext-prose-reader-comments.md` |
| REQ-IOS-021 prose comments | Lifecycle specified in `ios_prose_feedback.allium`; deferred (ADR-309), `tasks/04010-p3-blocked--ios-vnext-prose-reader-comments.md` |
| REQ-IOS-024 compact rows | `ConversationRow`, `PrBadge`, `ConversationListState` (shape, color and words; tested) |
| REQ-IOS-025 message annotations | Implemented, device checks pending: notes in the draft with stable numbers, the web's message format (`AnnotationFormat`, checked against `ios/PhoenixMobile/Tests/Fixtures/annotation-format-vectors.json` with the web test), Add note in the edit menu, on a selection across the blocks of a message (`TranscriptSelection`, `TranscriptSelectionTests`), and as an accessibility action on finalized agent text, the note dock above the composer (`NoteDock`), and annotated passages highlighted with their numbers after them, spoken with their notes (`MarkdownAnnotationBadge`), and the chip and sheet to open, edit, jump to and remove them (`AnnotationSheet`; `DraftAnnotationTests`, `MarkdownAddNoteTests`, fixture UI tests). Not yet: the physical-device checks listed in `tasks/42005-p1-done--ios-message-annotations.md` |
| REQ-IOS-026 durable draft | Partial: text and images per transcript row are kept across navigation, backgrounding and relaunch (`Store/DraftStore.swift`, `ComposerView`; `DraftStoreTests`). A send records a submission before the queue entry is written and clears it only after; delivery waits for the clear, and a relaunch finishes or returns an interrupted send (`ConversationSession.sendDraft`; `DraftSubmissionTests`). An entry made from a recorded submission carries a stored mark until the server accepts it, and waits while its draft cannot be read. Not yet: server relations and read-only blocks, removal on deletion and sign-out (`tasks/42003-p1-ready--ios-durable-composer-draft.md`, leaves c and d). Lifecycle: `ios_draft.allium` |
| REQ-IOS-028 tail follow | The collection transcript (`TranscriptCollection.swift`, ADR-370) owns its offset. `TranscriptScroll` is the follow mode (table tested); `TranscriptPlacement` is every placement decision as a value: what is followed, when a layout pass places it, the reader told by `UIScrollViewDelegate` (a drag, a move that leaves the tail, letting go, a status-bar tap), opening at the end, "New messages" (`TranscriptPlacementTests`: a named case per reviewed defect and a property test of random event sequences). Hosted through the delegate: `TranscriptFollowTests` (following, a reader left in place, a tall queue below the reply with the reply's end followed above it and a reader inside it left in place, the keyboard, VoiceOver's moves) and `TranscriptCollectionFollowTests` (late parses, text size, pulling past the bottom, another reply). Real swipes in `testASwipeBackToTheTailFollowsAgain`; arrivals while reading in `testAMessageThatArrivesWhileReadingIsOffered` and, with the fixture's timer, `testWhatArrivesByItselfIsFollowedOrOffered`. A message that arrives during a reply without ending it is drawn below the reply until it ends, then in sequence order (`ConversationSession.streamStartSequence`, `ConversationTranscriptView.rows`; `ConversationSessionReducerTests`, `testASteerAboveTheReplyLeavesTheReaderInPlace`, `testAMessageThatArrivesDuringAReplyIsBelowItUntilItEnds`). A drag of the scroll indicator is a `UIScrollView` drag, told by the same delegate call; it is not driven by a test. The status-bar tap, the announcement and reduced motion are not covered by a test. |
| REQ-IOS-029 machine inputs | `SystemInputRow`, `ContinuationBoundaryRow` and `CollapsedInputRow` in `MachineInputViews.swift`, routed by `MessageView` on `InputOrigin.systemGenerated`; summary and time rules in `MachineInput` / `EmberTracking` (`MachineInputTests`); collapsed, opened and closed rows, the event and reminder bubbles, on iPhone 17 Pro and SE simulators in `testMachineInputsAreOneLineUntilOpened`. VoiceOver state is set but not driven by a test. |
| REQ-IOS-030 compact tool activity | `TranscriptUnit.build` and `ToolRun` (`ToolRunTests`), `ToolRunRow`, the `CompactToolActivity` setting in Settings, on by default (`CompactToolActivity.defaultOn`, `testTheDefaultIsOn`). Runs collapsed and opened, the run under way drawn call by call, and the switch off in `testRunsOfToolCallsAreOneRowEach`; closing an opened run, with the main-thread watchdog, in `testAnOpenedRunClosesAgain`. A reused tool id is matched to its own call (`testAReusedCallIDIsAnsweredOnlyByItsOwnResult`). Turns with prose: `AgentTurn`, `AgentTurnRow`, `ToolChip`, `BashChip`, how a call ended in `ToolOutcome` (`AgentTurnTests`), chips and single-call reveal in `testATurnsCallsAreChipsThatOpenOneAtATime`; they follow the same switch and default. Jumps into a collapsed run open it; not covered by a test. |
| REQ-IOS-031 assistive responsiveness | The collection transcript (`TranscriptCollection.swift`, ADR-370) is the only transcript. Seeded-cache watchdog `testALongCachedConversationOpensWithoutBlockingTheMainThread` (passes; the lazy stack it replaced failed it 3 of 3 at 0abef3468); cells bounded by the screen in `testAnAccessibilityQueryBuildsCellsForWhatIsInViewOnly`; text reaching assistive clients in `TranscriptCollectionAccessibilityTests` (strict walk, both embeddings, and a row following its tool index); the 100 ms open is verified by structural bounds in `testAllOfALongConversationOpensBuildingOnlyTheRowsInView` (rows made and sized only for those shown plus two, at most four layout passes, no height corrected after placing) and by a device measurement, not by a timer on CI; the simulator measures a warm open of 484 messages at about 50 ms. Streaming configures no cell per token (`testAStreamedTokenConfiguresNoCell`). VoiceOver and scroll hitches on a device are Scott's checklist in `tasks/42040`; not yet run. |

## Planned iOS vNext Program

iOS vNext first establishes an independent deterministic native fixture
harness, then migrates the client to the shipped ProductConversation REST
aggregate while preserving ordinary transcript-row sessions as the sole owners
of live SSE, cache, reducer, and outbox behavior. Follow-up/source retrieval, grounding, and comments are later capabilities and
do not block that migration.

| Section | Status | Task |
|---|---|---|
| Program completion owner | Closed: the sections are tracked by their own tasks | `tasks/04011-p1-done--ios-vnext-productconversation-expansion.md` |
| ProductConversation migration | List, cache, navigation identity and History shipped; an open conversation's earlier contexts are not shown (`tasks/43012-p2-ready--ios-open-conversation-earlier-contexts.md`) | `tasks/04004-p1-done--ios-vnext-productconversation-migration.md` |
| Deterministic rendering fixture harness | Complete | `tasks/04005-p1-done--ios-vnext-rendering-fixture-harness.md` |
| Conversation status and actions | Ready | `tasks/04006-p2-ready--ios-vnext-conversation-status-actions.md` |
| Tool-output rendering | Ready | `tasks/04007-p2-ready--ios-vnext-tool-output-rendering.md` |
| Durable composer draft | Ready | `tasks/42003-p1-ready--ios-durable-composer-draft.md` |
| Status indicator and state row | Complete; glanceability, VoiceOver, the real keyboard and iOS 17 unverified | `tasks/42004-p1-done--ios-status-indicator-and-state-row.md` |
| Message annotations | Complete; physical device checks pending | `tasks/42005-p1-done--ios-message-annotations.md` |
| Polish | Ready | `tasks/42006-p2-ready--ios-companion-polish.md` |
| Markdown rendering | Finished agent text renders natively (`MarkdownView.swift`, `SelectableTextBlock.swift`); tables included (`MarkdownTableView.swift`), disclosures open and close, streaming text uses the same views (`MarkdownStream.swift`) | `tasks/04008-p1-ready--ios-vnext-markdown-rendering.md` |
| Grounding and file browsing | Deferred (ADR-309) | `tasks/04009-p3-blocked--ios-vnext-grounding-files.md` |
| Prose reader and comments | Deferred (ADR-309) | `tasks/04010-p3-blocked--ios-vnext-prose-reader-comments.md` |

The fixture harness is one bounded implementation task. The remaining rows are
umbrella section owners, not broad implementation instructions; they are split
only when separate source ownership and scheduled concurrent work justify the
coordination cost. Markdown, tool
rendering, the durable draft and the status indicator do not depend on the
migration.

## Known Gaps / Future Work

- Real-time push does not exist yet. The nudge tier (REQ-IOS-018) is
  best-effort BGAppRefresh polling with local
  notifications, bounded by iOS's ≥15-minute opportunistic cadence. The
  intended end state is server-side APNs on durable inbox observations —
  tracked as `tasks/20004` (blocked on the durable-workflows stack) — at
  which point the stopgap is deleted, not extended.
- Steering-queue entries are not reorderable/deletable server-side from the app.
- No archived-conversations view, rename, or delete (archive itself is
  wired via swipe).
- Task approval and question answering are resolvable in-app; commission
  review approval renders as a generic needs-action card and resolves from
  the web UI. Complete state/action coverage belongs to the blocked iOS vNext
  status/actions section.
- Question responses omit option previews and per-answer notes
  (annotations); the server accepts answers without them.
- Markdown rendering is inline-only (no fenced code blocks or tables); the
  iOS vNext Markdown section owns the comprehensive pass.
- Native tool renderers cover `bash` and `think` only; all other tools
  (patch, browser, keyword_search, tmux, …) hit the generic JSON cards. The
  iOS vNext tool-output section owns the renderer catalog and queue.
- Grounding/file browsing and the prose reader/commenting interface
  (`REQ-IOS-019` through `REQ-IOS-021`) are not implemented in the native
  client and are deferred by ADR-309.
- The `recoverable_inconsistency` trigger is time-based rather than
  causally proven (deviation recorded in REQ-IOS-002).

A pinned entry above the conversation list identifies Ember with “Global coordinator” as the secondary role description, retaining `openCoordinator()` navigation, in-flight protection, and cached-offline gating. The destination navigation title also identifies Ember from Coordinator identity rather than stored title text (REQ-IOS-022, ADR-229). Native simulator tests pass; visual qualification of the native list at large Dynamic Type sizes remains unverified.

Rows and the Ember entry show the server read state from `GET /api/product-conversations` (solid dot for new activity, hollow for an explicit mark). `ConversationView` acknowledges on open and observes new messages while the app is active (`ReadCursor`). Each attempt fetches the list, because conversation payloads carry no identity and the server advances through the newest row; it sends only while the conversation is on screen, its stream is live, and the list names its row as newest. Closed conversations are never unread, so their history advances nothing. A leading row swipe and an Ember long-press toggle read/unread online-only (REQ-IOS-023, ADR-252, ADR-317). Read state is not persisted to the offline cache. CI builds the app and runs `ProductConversationReadStateTests` and `ReadCursorTests` on the simulator; on-device visual qualification is pending.

Conversation rows render on one line (`ConversationRow` with `ViewThatFits`): state dot, title, unread dot, and the work scope's cached PR badge (`PrBadge`, carried from `ProductConversationListRow.cached_pr` into `ConversationListStore.cachedPrs`, not persisted). The badge wraps to a second line only when it cannot fit (REQ-IOS-024). Closed rows show no unread dot and have no read/unread swipe (`Conversation.canBeUnread`, REQ-IOS-023). CI builds the app and runs the PR-badge `ProductConversationReadStateTests` cases on the simulator; on-device visual qualification is pending.

`scripts/ios_release.py` archives, checks, signs and uploads the app, from `.github/workflows/ios-testflight.yml` or by hand with the Xcode account (REQ-IOS-027, ADR-316). iOS CI makes and checks an unsigned Release archive; `tests/devpy/test_ios_release.py` covers the gate, checks and credential handling. The workflow builds in a job without an environment and signs in a second one. The local route has uploaded builds, including the exact entitlement check. The hosted workflow has not run: it needs the `ios-testflight` environment, which only the account owner can create.

### REQ-IOS-032 — connected-host dictation

The phone and iPad composer uses one selection-aware UITextView on iOS 17 and later. Selection is captured as UTF-16 offsets against the matching draft revision. One tap starts the remembered speech model or a sole first choice. The adjacent sliders open the host, model picker and saved recordings. An unavailable choice requires explicit replacement. A blank field stays mounted behind the recorder; populated drafts and image chips stay visible. The native owner API checks the same connected-host model as web, denies speech redirects, and sends bounded mono PCM segments after explicit Stop, Transcribe or Retry. `DictationTests` covers byte conversion, duration, Unicode selection, stale revisions and owner request construction. The isolated Mac proof exercised the Swift PCM and selection logic and replayed synthetic PCM through the authenticated server route. Simulator SDK compilation is not a device microphone or accessibility pass.

The iPhone and iPad recorder writes a protected, backup-excluded journal under the server cache. The 60-second wire bound is not a session limit. Pause or an interruption stops the microphone; Resume is explicit. Keep audio or Escape frees the composer without uploading. Discard asks before deleting a nonempty recording, with Keep audio as the default. Open the sliders on the same row for the saved take. WAV export is in parts of up to five minutes and works independently of the transcription model. Cache clearing and sign-out remove recordings. `DictationTests` covers long sample conversion, checkpoint replay, partial tail recovery, exclusion of the wrong row, model rejection and export. `DictationLifecycleTests` exercises one-tap and repeat selection, editor visibility, final buffered samples, late permissions and results, editing authority, discard confirmation, draft insertion and undo with a synthetic input and speech service. The simulator SDK typecheck does not exercise the rendered phone and iPad layouts, hardware keyboard, VoiceOver, physical interruptions or lock-screen timing.
