# Conversation UI

## Scope

This spec governs the conversation experience: list, chat view, message
composition, agent-activity display, and the responsive layout that
holds them. It does **not** govern the broader UI surface — see
`specs/conversation-ui/executive.md` for the boundary list and the
specs that own adjacent surfaces (file explorer, command palette,
viewer slot, voice input, notifications, etc.).

## User Story

As a user on mobile or desktop, I need a responsive web interface to interact with Phoenix so that I can have conversations with the AI agent, monitor its progress, and manage my conversations—even with unreliable network connectivity.

## Transparency Contract

The user has delegated a complex task to an autonomous agent. The single worst outcome
is not a failed task — it is a user who cannot determine which outcome occurred. Every
UI requirement exists to help users confidently answer these questions.

**During execution:**
1. Is the agent still running, or has it stopped?
2. What is it doing right now — which specific operation is in flight?
3. How long has it been in the current operation?
4. What has it completed so far, in what order?
5. Are sub-agents running? Which ones finished?
6. Has anything gone wrong that I should know about, even if execution continues?

**Immediately after completion:**
7. Did the task succeed or fail?
8. What did the agent actually do? (All steps, in order, with results.)
9. For each tool call: what was the input, what was the output, did it succeed?
10. If it failed: where, and what was the error?

**Days later on review:**
11. What was the original request?
12. What did the agent do in response?
13. What model was used? How many tokens were consumed?
14. Were there timeouts, retries, or partial failures?

This contract is the acceptance test for UI completeness. If a question cannot be
answered confidently from the UI, that is a missing or incomplete requirement.

## Requirements

### REQ-CONV-001: Conversation List

WHEN user opens the app
THE SYSTEM SHALL display a list of active conversations
AND order conversations by most recently updated

THE SYSTEM SHALL render each conversation row on a single line containing only its state indicator, title, unread indicator, pull request badges, and actions affordance
AND SHALL wrap a row onto additional lines only when its pull request badges cannot fit beside a minimally truncated title

WHEN the conversation list is displayed on a mobile-sized viewport
THE SYSTEM SHALL make the list itself the primary vertically scrollable region
AND SHALL allow the user to reach the oldest loaded conversation row by direct touch scrolling without first collapsing unrelated chrome or transferring scroll focus to an outer page container
AND SHALL preserve reliable tap targeting on conversation rows while the list is scrolled

WHEN user taps a conversation
THE SYSTEM SHALL navigate to that conversation's chat view
AND preserve the URL for deep linking (`/c/{slug}`)

WHEN a conversation's work scope has a cached pull request
THE SYSTEM SHALL show its number, state, and feedback status as a badge on that conversation's row

WHEN the conversation list cannot be refreshed from the server
THE SYSTEM SHALL keep rendering the last successfully loaded list and indicate that it is cached

WHEN the conversation list stream connects or reconnects
THE SYSTEM SHALL reconcile the list from the stream's first event, without a separate list request

WHEN the conversation list stream sends a later list
THE SYSTEM SHALL reconcile the list from it, without reading the list on a timer

**Rationale:** Users need to find and resume conversations. Deep links enable sharing and bookmarking. On mobile, the list is often used as a rapid switching surface; if scrolling belongs to the wrong container, users cannot reliably reach older conversations or select one without fighting the page.

---

### REQ-CONV-002: Chat View

WHEN viewing a conversation
THE SYSTEM SHALL display all messages in chronological order
AND visually distinguish user messages from agent messages
AND group tool calls with their results
AND auto-scroll to newest content

WHEN opening a conversation with history beyond the initial view
THE SYSTEM SHALL display the newest messages without waiting for the complete transcript
AND automatically acquire the complete earlier history as the reader approaches the beginning of the loaded view
AND preserve the reader's viewport position, chronological order, and message identity without gaps or duplicates
AND conceal transcript batching and acquisition progress while acquisition succeeds

The initial conversation metadata and newest bounded transcript tail SHALL be authoritative only after a validated SSE init event. Route resolution SHALL select the conversation identity without duplicating conversation metadata or transcript content. Conversation opening SHALL NOT read browser-persisted transcript data before route resolution or stream connection.

Earlier transcript history SHALL remain server-owned and SHALL be requested lazily when reading or deep-link navigation requires it.

IF automatic earlier-history acquisition fails
THEN THE SYSTEM SHALL present a transcript-local action to retry the acquisition

WHEN agent message contains markdown
THE SYSTEM SHALL render basic markdown (code blocks, bold, italic, paragraphs)

WHEN web or Phoenix.app renders Markdown in a conversation or the shared document viewer and encounters a paired inline `$…$` formula or a standalone `$$…$$` formula on one or more lines
THE SYSTEM SHALL typeset supported TeX math and center display formulas that fit the available width
AND SHALL leave unmatched delimiters, unsupported formulas, escaped dollars, ordinary prices, and code readable
AND SHALL retain the original Markdown in the message and document copy actions
AND SHALL NOT allow math to grant access to HTML or external resources

WHEN the web client or Phoenix.app renders Markdown in the owner UI of a conversation or a Markdown file in the document viewer
AND a standalone Markdown HTML block contains a complete SVG accepted by the [static SVG validation rules](../present-svg/requirements.md)
THE SYSTEM SHALL display it as an image without interpreting it as document HTML or granting file or network access
AND SHALL keep fenced code, incomplete source, and rejected drawings readable
AND SHALL leave the stored Markdown and its copy actions unchanged.

WHEN a share-link viewer encounters an inline SVG block
THE SYSTEM SHALL display the SVG source as text without requesting owner-only validation.

WHEN the shared viewer renders a Markdown file with a relative image destination and a known document path
THE SYSTEM SHALL resolve the destination from the document's directory under existing file-preview authority, without retrying from the workspace root
AND SHALL show the image caption, if supplied, and an unavailable-image message if the image cannot be loaded.

WHEN a Markdown link destination is a root-relative or same-origin absolute URL whose parsed path matches `/c/:slug`, `/product-conversations/:slug`, `/chains/:root`, `/global`, or `/global/:slug`
THE SYSTEM SHALL recognize it before local-file detection and navigate in the current application context
AND SHALL preserve its query string and fragment
AND SHALL retain native anchor keyboard and modified-click behavior

Protocol-relative and document-relative destinations SHALL NOT be promoted to application routes. Links from the Coordinator to `/product-conversations/:slug` SHALL carry the same Coordinator return origin as links to `/c/:slug`; chain and Global destinations SHALL NOT acquire that return origin.

WHEN agent prose contains a recognized local file path as raw text
OR a Markdown link has that same recognized local file path as its destination and is not a supported application route
THE SYSTEM SHALL present the reference as an in-application file action
AND SHALL open the path through the conversation's file viewer when activated
AND SHALL preserve the Markdown label as the visible link text when one is present

WHEN a Markdown link destination is neither a supported application route nor a recognized local file path
THE SYSTEM SHALL preserve ordinary safe browser-link behavior

The local-path shapes recognized in raw text and Markdown destinations SHALL be identical. Path-shape recognition only identifies a file candidate; the server-side viewer-openability classification defined by `specs/file-explorer/requirements.md` remains authoritative for the resolved content.

WHEN agent Markdown embeds an image using the browser screenshot attachment URI produced for a `/tmp/phoenix-screenshot-<uuid>.png` artifact
THE SYSTEM SHALL render that screenshot inline in both streaming and finalized prose
AND SHALL NOT extend attachment-URI rendering to arbitrary temporary files

The screenshot preview transport SHALL admit only regular browser screenshot artifacts with that exact filename shape directly under the server's temporary directory. It SHALL canonicalize the requested file before admission so a matching symlink cannot expose a file outside that directory.

**Rationale:** Users need to read the conversation history and understand tool execution. Long transcripts must not delay access to the newest activity, and transcript batching must not interrupt continuous reading.

---

### REQ-CONV-003: Message Composition

WHEN user types in the input field
THE SYSTEM SHALL auto-resize the input up to a maximum height
AND persist draft text to localStorage per conversation
AND restore draft text on page load or navigation

WHEN user presses Enter (without Shift)
THE SYSTEM SHALL send the message

WHEN user presses Shift+Enter
THE SYSTEM SHALL insert a newline

WHEN the agent is busy and accepts steering messages
THE SYSTEM SHALL present the message action as Steer, which submits the composed message as a steering message delivered at the next steering drain point: the next model request after a tool round, or when the agent returns to idle
AND SHALL describe that delivery timing in the action's tooltip while keeping its accessible name "Steer"
AND keep cancellation independently accessible when cancellation is also available

WHEN the agent is working
THE SYSTEM SHALL NOT display the composer quick action

WHEN composer controls are displayed at any supported responsive width
THE SYSTEM SHALL keep every control outside the editable and selectable text region

WHEN the composer is empty on a mobile-sized viewport
THE SYSTEM SHALL begin as one compact control row
AND SHALL expand the editable area only as its content grows up to the maximum height
AND SHALL keep send, steer, and cancellation actions directly accessible as compact controls without reserving a second action row

WHEN desktop navigation enters a live conversation whose message composer is the active interaction surface
THE SYSTEM SHALL focus the composer after authoritative conversation state and viewer restoration settle
AND SHALL NOT reinterpret background refresh, viewport changes, or later viewer restoration as new focus requests

IF a higher focus scope, route-owned viewer, message deep-link reading target, archived state, or other interaction surface owns keyboard input
THEN THE SYSTEM SHALL preserve that owner's focus instead of focusing the composer

IF a transient conversation phase has not rendered a focusable composer
THEN THE SYSTEM SHALL retain the navigation focus request until the same route renders one

WHEN an explicit user action requests composer focus
THE SYSTEM SHALL consume that request only after the writable composer receives focus
AND SHALL retain the request while the composer is absent, cannot receive focus, or a higher focus scope or viewer owns interaction
AND SHALL NOT replay a consumed request when the composer remounts or background state changes

An explicit review Send Notes action MAY hand focus to the composer after returning to the same originating review pane. Interruption by another interaction owner SHALL revoke this special handoff while preserving the ordinary pending request until ownership is released.

**Dependencies:** `specs/keyboard-interaction/` REQ-KB-001, REQ-KB-002A, and REQ-KB-008 define topmost interaction ownership; `specs/viewer_slot/` defines when a route-owned viewer has settled and owns the interaction surface.

**Rationale:** Users expect standard text input behavior. Draft persistence prevents frustrating message loss.

---

### REQ-CONV-004: Message Delivery Confidence

WHEN user sends a message
THE SYSTEM SHALL immediately display the message optimistically
AND preserve the message until it is either reflected by the server or explicitly dismissed by the user

THE SYSTEM SHALL distinguish delivery states that users can trust:
- **not yet accepted**: local send is queued, offline, or request/SSE confirmation is still in flight
- **accepted/durable or server-reflected**: authoritative server history contains the message, or later server activity is causally tied to the accepted send
- **failed/retryable**: the send attempt failed and the user can retry or recover the draft

WHEN server behavior proves a message was accepted
THE SYSTEM SHALL NOT leave that message indefinitely marked as pending
AND SHALL either reconcile it to authoritative history or surface an explicit recoverable inconsistency

WHEN message delivery fails
THE SYSTEM SHALL display retry affordance
AND allow user to retry or recover the message text and attachments

WHEN user sends message while offline
THE SYSTEM SHALL queue the message locally
AND display a not-yet-accepted state
AND automatically retry when connection is restored
AND persist queued messages to localStorage scoped to the conversation

**Rationale:** Users on unreliable networks need durable confidence that their words were not lost. A POST acceptance response is not by itself the visual source of truth; SSE/history reconciliation must either reflect accepted messages or make recovery explicit rather than silently stranding a pending bubble.

---

### REQ-CONV-005: Connection Status

WHEN SSE connection is established
THE SYSTEM SHALL show "ready" indicator (green)

WHEN SSE connection is lost
THE SYSTEM SHALL immediately show "reconnecting" indicator (yellow)
AND attempt reconnection with exponential backoff (1s, 2s, 4s, ... max 30s)
AND show attempt count: "Reconnecting (attempt N)..."

WHEN reconnection fails repeatedly (3+ attempts)
THE SYSTEM SHALL show "offline" banner
AND display countdown to next retry attempt
AND continue retrying indefinitely (ceiling at 30s interval)

WHEN `navigator.onLine` transitions to false
THE SYSTEM SHALL immediately show offline state
AND pause reconnection attempts until online

WHEN connection is restored
THE SYSTEM SHALL show brief "reconnected" confirmation
AND resume normal "ready" state

**Rationale:** Users on subway commutes experience frequent, unpredictable disconnections. Clear feedback about connection state and automatic recovery reduces frustration.

---

### REQ-CONV-006: Reconnection Data Integrity

WHEN reconnecting to SSE stream
THE SYSTEM SHALL track the last applied SSE event sequence
AND reconnect with that event cursor and the transcript generation that the current view represents
AND deduplicate replayed events and messages by their stable sequence and message identities

WHEN reconnection succeeds
THE SYSTEM SHALL seamlessly merge missed messages into the view
AND NOT show duplicate messages

**Rationale:** Users should never see duplicate messages or miss messages due to reconnection. Event-cursor replay owns reconnect correctness; transcript coverage is independent of the event cursor and older persisted history remains lazy.

---

### REQ-CONV-007: Agent Activity Indicators

The live "is the agent working right now" indicator is owned by the StateBar
and nothing else. No other conversation surface may duplicate, summarize, or
compete with that live-activity answer. The conversation navigation surface
(strip or rail, REQ-CONV-023) is not a live-activity trail and not a per-turn
step trail; it carries whole-conversation chapters whose role is fixed across
cold load and streaming.

WHEN agent is working
THE SYSTEM SHALL show the activity indicator (yellow pulsing dot) in the StateBar
AND display current state description with an explicit label for every possible state
AND NOT use a catch-all or generic label for unrecognized states

WHEN state is `llm_requesting` before the first streamed token
THE SYSTEM SHALL show "model wait" in the collapsed compact StateBar and "awaiting LLM response" in the detailed activity display
AND SHALL surface retry details as specified by REQ-WPV-003

WHEN state is `tool_executing`
THE SYSTEM SHALL show the representative unresolved tool and the count of other unresolved calls
AND SHALL distinguish pending, genuinely started, and settled calls within the owning assistant round
AND SHALL NOT label a running sibling as queued solely because it follows the representative call in unresolved membership.

WHEN accepted sibling output is available before the whole round checkpoint
THE SYSTEM SHALL display that output without waiting for earlier unresolved siblings
AND SHALL correlate activity and output by the owning assistant message and tool identity
AND SHALL keep a later assistant round with a reused provider tool ID separate.

WHEN state is `awaiting_sub_agents`
THE SYSTEM SHALL show sub-agent progress in the detailed activity display
AND SHALL use the compact count when it fits the compact label budget

WHEN state is `cancelling`, `cancelling_tool`, or `cancelling_sub_agents`
THE SYSTEM SHALL show "cancelling"

WHEN the desktop StateBar is displayed
THE SYSTEM SHALL order its status items as run state, context used and limit, then next reminder wake
AND SHALL keep PR identity and the active-PR selector on the primary lines
AND SHALL place model, effort, and speed, and on the Coordinator the watch, running-command, and automatic-continuation activity, behind one details control

WHEN the compact StateBar is collapsed
THE SYSTEM SHALL show run state, a non-interactive context usage readout, and any next reminder wake in the collapsed StateBar
AND SHALL limit the run-state label to 14 characters including spaces, with a 90 CSS pixel width budget and a separate elapsed or countdown slot of at least 50 CSS pixels when a timer is present
AND SHALL prioritize the reason and timer over the conversation title text and use a reminder icon at phone widths
AND SHALL keep the Coordinator identity, run state, context usage and any reminder icon on one row
AND SHALL place the Coordinator's available project files action in the expanded status drawer
AND SHALL treat a tap on any of those as expanding the StateBar

WHEN a new backend state variant is added
THE SYSTEM SHALL require an explicit display label before it can be rendered

WHEN agent is idle, in error, or in a terminal state
THE SYSTEM SHALL NOT show the activity indicator

**Rationale:** Users need confidence the system is making progress (transparency questions 1-2). Exhaustive state labels prevent silent degradation when backend states evolve. The "is the agent working?" question must have exactly one detailed answer derived from one source. The StateBar owns that full activity label and elapsed phase detail; compact attention markers in the conversation list and collapsed sidebar remain available under REQ-CONV-012 and REQ-CONV-016 for locating conversations that need attention. A slot that changes role between cold load and streaming blurs two visually-similar but semantically-distinct things; each detailed concern therefore has a single fixed home — live activity in the StateBar, whole-conversation navigation in the navigation surface (strip or rail, REQ-CONV-023), and per-turn tool detail inline in the message list (REQ-CONV-022).


---

### REQ-CONV-008: Cancellation

WHEN agent is working and cancellation is available
THE SYSTEM SHALL show a Stop action
AND enable user to cancel the current operation
AND keep the Steer action available when the current state accepts steering messages
AND deliver pending steering messages when cancellation returns the agent to idle

WHEN cancellation is in progress
THE SYSTEM SHALL show "Stopping..." state
AND disable further stop attempts
AND keep the Steer action available when the cancellation state accepts steering messages

**REQ-CONV-008a: Exact-turn Stop and audit boundary**

The ordinary and Ember conversation UI SHALL NOT display settled cancellation history or automatically request it on load, update, or reconnect. This does not change current-operation or Stop error feedback.

WHEN history expansion merges a response without a Stop occurrence while the live SSE phase carries one
THE SYSTEM SHALL retain that phase and occurrence as a pair, including when a successor became active while the history request was in flight.

The owner-only audit read identifies the newest retained cancelled direct turn by turn ID within the product conversation, including predecessor transcripts. It distinguishes explicit Stop, runtime interruption, and unknown cause, and is not acknowledgement of the latest Stop request. A request, late or stale Stop, or unsourced cancellation SHALL NOT be treated as confirmation that the owner stopped a turn. Shared and peer views SHALL NOT receive the owner receipt.

**Rationale:** Users need escape hatch for runaway operations or mistakes.

---

### REQ-CONV-009: New Conversation

**DEPRECATED:** Replaced by REQ-CONV-015 (mobile bottom sheet), REQ-CONV-017 (desktop full page), and REQ-CONV-018 (desktop inline sidebar).

**Deprecation Reason:** Original requirement was too generic. New conversation flows differ significantly by viewport and context, requiring separate requirements for each mode.

---

### REQ-CONV-010: Responsive Layout

WHEN viewport is mobile-sized (< 768px)
THE SYSTEM SHALL use full-width single-column layout
AND ensure touch targets are at least 44px
AND respect safe area insets for notched devices

WHEN a conversation terminal is available on a mobile-sized viewport
THE SYSTEM SHALL omit persistent terminal chrome from the conversation column
AND SHALL expose terminal status and a launcher in the expanded mobile state drawer
AND SHALL open the live terminal in a dismissible large-screen surface
AND SHALL preserve the terminal session and scrollback while that surface is closed

WHEN viewport is tablet-sized (768px - 1024px)
THE SYSTEM SHALL use mobile layout patterns
AND support keyboard navigation where available

WHEN viewport is desktop-sized (> 1024px)
THE SYSTEM SHALL use sidebar layout per REQ-CONV-016
AND support full keyboard navigation

**REQ-CONV-010g:** When an existing conversation is in a settled phase that permits model changes, the compact conversation layout SHALL provide one touch-friendly dialog in the browser top layer for independently staging model, compatible reasoning effort, and supported request speed choices and SHALL submit the final configuration atomically only after explicit confirmation. The dialog SHALL disclose Fast mode's increased usage and SHALL reset a staged Fast choice to Standard when the staged model does not advertise Fast capability.

**REQ-CONV-010h:** When an existing conversation cannot change model configuration, the compact conversation layout SHALL keep its current model, effort, and Fast status visible, SHALL distinguish active-operation locks from states awaiting user response or approval, and SHALL NOT represent the locked configuration as editable or queue a deferred change. Terminal states SHALL NOT claim an operation or user response can unlock the configuration.

**REQ-CONV-010i:** A compact StateBar selection dialog SHALL remain within safe-area and viewport bounds, SHALL scroll its choices internally, SHALL provide controls at least 44 by 44 CSS pixels, SHALL prevent interaction with obscured background controls, and SHALL restore focus to its invoking control when dismissed or completed.

**REQ-CONV-010j:** The ordinary desktop StateBar and expanded mobile StateBar drawer SHALL preserve conversation mode, task identity and path while omitting standalone branch names, base names, PR status badges and GitHub setup hints. The fallback active-PR selector SHALL remain available as specified by REQ-WAB-012.

**REQ-CONV-010k:** WHILE Ember monitors an ordinary conversation, the desktop StateBar and expanded mobile StateBar drawer SHALL link to Ember independently of Git and PR status.

**Rationale:** Phoenix serves both mobile (on-the-go monitoring) and desktop (primary development) use cases. Each viewport size gets optimized layout rather than one-size-fits-all responsive scaling.

---

### REQ-CONV-011: Local Storage Schema

WHEN persisting data to localStorage
THE SYSTEM SHALL use keys namespaced by conversation ID:
- `phoenix:draft:{conversationId}` - draft message text in input
- `phoenix:queue:{conversationId}` - array of unsent messages (sending or failed)
- `phoenix:lastSeq:{conversationId}` - last seen sequence_id for reconnection

WHEN persisting the conversation list for offline rendering
THE SYSTEM SHALL store the last successful ProductConversation list response under `phoenix:product-conversation-list:v1`

WHEN localStorage is unavailable or full
THE SYSTEM SHALL degrade gracefully without crashing
AND log warning to console

**Rationale:** Structured storage enables reliable persistence and cleanup. Namespace prevents conflicts.

---

### REQ-CONV-012: Conversation State Indicators

WHEN displaying the conversation list
THE SYSTEM SHALL show a visual state indicator for each conversation
AND use distinct colors/icons for idle (green), working (yellow/pulsing), and error (red) states

WHEN user views the conversation list
THE SYSTEM SHALL enable at-a-glance identification of which conversations need attention (error) or are actively running (working)

**Rationale:** Users managing multiple conversations need quick visibility into what's running, what's waiting for input, and what has failed—without opening each conversation individually.

---

### REQ-CONV-013: Per-Conversation Scroll Position Memory

**DEPRECATED:** Removed wholesale. The feature accumulated bugs at the
boundary between the virtualized window, ack-time promotion of pending
messages, and DOM-anchor capture; the recurring user-visible symptom was
that acknowledgement of a sent message produced a viewport jump away
from the content the user was reading. Rather than keep patching, the
requirement and its supporting machinery (saved unit anchor, ack-time
DOM snapshot, sessionStorage height-cache persistence) were removed in
a single pass.

**Deprecation Reason:** The implementation surface for "remember where
the user was scrolled when they last looked" was structurally entangled
with virtualization geometry and pending→sent transitions. Each bugfix
introduced a new edge case. The product cost of dropping the feature is
that returning to a conversation lands the user pinned to the bottom
(per REQ-CONV-002 auto-scroll-to-newest), which is acceptable and
predictable. If the feature is re-introduced, the design must be
correct-by-construction — likely by keying restore to a single
canonical timeline unit identity that does not change shape on
acknowledgement.

---

### REQ-CONV-014: Desktop Message Readability

THE SYSTEM SHALL constrain message content width to a readable maximum (approximately 800px) at every layout tier; the maximum is a cap, not a guaranteed width
AND center the constrained content within the column that remains after the navigation rail and right margin (REQ-CONV-023), or within the pane when neither is shown

WHEN viewport is desktop-sized (> 1024px) and the conversation pane is wide enough for the navigation rail
THE SYSTEM SHALL spend the additional width on the rail and the right margin rather than on a wider message column
AND place the right margin inside the transcript's scroll container, so it scrolls with message rows
AND size the margin as a 36px icon gutter in the desktop-narrow arrangement and as a 240px card column in the desktop-wide arrangement
AND reserve the margin by insetting row content horizontally, so the margin adds no height to the transcript and an empty margin receives no pointer input
AND span the composer row across the full conversation pane, from its left edge beneath the rail to its right edge beneath the margin, so neither takes width from the message input
AND align the composer's annotation chip and the jump-to-newest control with the message column's center
AND omit the margin whenever the navigation strip is shown
AND keep the StateBar at full pane width, outside the rail, message column and margin

WHEN code blocks or wide content appear
THE SYSTEM SHALL allow horizontal scroll within the block rather than expanding the container

**Rationale:** Unconstrained line lengths on wide displays harm readability, so spare width serves navigation and margin content ([ADR-304](../adrs/304_three-slot-desktop-conversation-layout.md)). The rail and margin end above the composer, whose input keeps the full pane width ([ADR-349](../adrs/349_the-composer-spans-the-conversation-pane.md)). Centering in the remaining column keeps the text equidistant from its neighbors when the rail and margin differ in width. Comfortable reading width (60-80 characters for prose) reduces eye strain during long sessions.

---

### REQ-CONV-015: Mobile New Conversation Bottom Sheet

WHEN user initiates new conversation on mobile viewport
THE SYSTEM SHALL present a bottom sheet overlay (not full-page navigation)
AND include directory picker, model selector, and initial message input
AND provide "Send" button to create and navigate to conversation
AND provide "Send in Background" option to create without navigating
AND allow dismissal via swipe-down or backdrop tap

WHEN bottom sheet is open
THE SYSTEM SHALL keep the current view visible behind the sheet (dimmed)
AND NOT lose context of what user was viewing

WHEN user chooses "Send in Background"
THE SYSTEM SHALL create the conversation and start agent processing
AND close the bottom sheet
AND keep user in current conversation
AND show brief confirmation toast

**Rationale:** Full-page navigation for new conversation breaks user's mental context. Bottom sheet maintains awareness of current state. "Send in Background" enables spawning tasks without context-switching, consistent with desktop inline sidebar mode.

---

### REQ-CONV-016: Desktop Sidebar Layout

WHEN viewport is desktop-sized (> 1024px)
THE SYSTEM SHALL display conversation list as a persistent sidebar alongside the main content
AND show the active conversation highlighted in the sidebar
AND place "+ New" button at the top of the sidebar
AND allow collapsing the sidebar to a narrow strip via toggle

WHEN sidebar is visible and user clicks a conversation
THE SYSTEM SHALL switch the main content to that conversation without full-page navigation

WHEN sidebar is collapsed
THE SYSTEM SHALL show conversation state indicators (dots) for recent conversations
AND expand on click or hover

**Rationale:** Desktop users have screen real estate to see both conversation list and active conversation simultaneously. This eliminates the multi-step navigation to switch contexts and provides ambient awareness of other conversations' states.

---

### REQ-CONV-017: Desktop New Conversation — Full Page Route

WHEN user navigates to `/new` on desktop with sidebar visible
THE SYSTEM SHALL render the full new-conversation form in the main content area
AND show the conversation list in the sidebar (no active highlight)

WHEN user clicks Phoenix icon in sidebar
THE SYSTEM SHALL navigate to root route (`/`) — the conversation list view

WHEN user submits the new conversation form
THE SYSTEM SHALL create the conversation and navigate to `/c/{slug}`
AND highlight it in the sidebar

WHEN user submits with "Send in Background" option
THE SYSTEM SHALL create the conversation and start agent processing
AND remain on `/new` so the user can spawn another
AND show brief confirmation toast

**Rationale:** A dedicated `/new` route gives the new-conversation form complete settings access without space constraints and a stable URL the sidebar can navigate to from any view. Background send enables batch-spawning multiple conversations.

---

### REQ-CONV-018: Sidebar "+ New" Entry Point

WHEN user clicks "+ New" button in the sidebar while viewing a conversation (`/c/:slug`)
THE SYSTEM SHALL navigate to `/new`
AND keep the previous conversation reachable via browser back or sidebar click

WHEN user clicks "+ New" button while already on `/new`
THE SYSTEM SHALL treat the click as a no-op (the new-conversation form is already presented)

**Rationale:** A single new-conversation route serves every entry point — the sidebar, direct navigation, browser bookmarks. Earlier drafts of this spec proposed an inline-form mode that expanded inside the sidebar without navigating; the implementation simplified to route-based navigation, which preserves browser history (the previous conversation is one back-button away) and removes the dual-mode form complexity. The previous conversation remains intact in the React tree behind the route, so SSE streams stay alive and a click back to it does not refetch.

---

### REQ-PROJ-001A: Suggest Recent Repository Locations for New Conversations

WHEN the user opens the new-conversation surface
THE SYSTEM SHALL derive repository-location suggestions only from successful published Open or History conversation activity whose attached `WorkScope` still resolves to a present server-side repository management-root locator
AND SHALL project one suggested location per hidden `GitRepository` using that current management-root locator rather than a Phoenix-managed worktree path or arbitrary in-repository working directory
AND SHALL collapse linked worktrees attached to the same hidden `GitRepository` into one suggestion
AND SHALL keep separate local clones as separate suggestions even when their remotes, names, or commit graphs match
AND SHALL rank suggestions first by the number of distinct surviving successful published Open or History conversations supporting the hidden `GitRepository` and then by the most recent supporting conversation or WorkScope activity
AND SHALL allow the user to select a suggested server-side location as the conversation working directory

WHEN deletion removes all conversation and WorkScope activity that supported a suggestion
THE SYSTEM MAY forget that suggestion
AND SHALL NOT retain a hidden user-visible repository catalog solely to preserve it

**Rationale:** Recent locations reduce repeated path entry without recreating a Project or Repository product collection. The suggestion is a derived convenience, not lifecycle or ownership authority.

---

### REQ-PROJ-019: Conversation List Filtering and Explicit Close

WHEN the conversation list contains more than 20 conversations
THE SYSTEM SHALL provide filtering by lifecycle and conversation shape
AND provide filtering by repository

WHEN the user applies a filter
THE SYSTEM SHALL show only conversations matching the selected filter
AND persist the filter selection across page navigation

THE SYSTEM SHALL NOT automatically archive or auto-close conversations based on age alone
AND SHALL keep closed conversations accessible through History after explicit Close

**Rationale:** Users need list controls as activity grows, but the unified lifecycle requires an explicit Close decision rather than age-based automatic archival.

---

### REQ-CONV-019: Streaming Text Display

WHEN LLM is generating a text response
THE SYSTEM SHALL display partial text as it arrives, below the conversation history
AND render the text with basic formatting as it accumulates

WHEN LLM response completes and the message is saved
THE SYSTEM SHALL replace the streaming display with the finalized rendered message
AND the transition SHALL NOT produce visible duplication, flickering, or content loss

WHEN user scrolls up during streaming
THE SYSTEM SHALL NOT force auto-scroll back to the streaming text
AND SHALL provide affordance to jump to live output

**Rationale:** Progressive text display confirms the system is working and lets users start reading during generation. Clean transition to the finalized message ensures the streaming view is never a "different version" of the response — the saved message is always authoritative.

---

### REQ-CONV-020: Navigation Persistence

WHEN user navigates away from a conversation and returns within the same session
THE SYSTEM SHALL restore the conversation state without a full re-fetch
AND reconnect the SSE stream from the last seen sequence ID
AND NOT show a loading flash for recently-visited conversations

WHEN user navigates back to a conversation with an active agent
THE SYSTEM SHALL resume displaying the current state immediately
AND pick up any missed events via sequence-based reconnection

WHEN user navigates back to a conversation where streaming was in progress
THE SYSTEM SHALL show the current agent state (streaming may have completed during absence)
AND NOT attempt to reconstruct missed token events

**Rationale:** Navigation between conversations should feel instantaneous for recently-visited conversations. The reconnection cursor (`lastSequenceId`) must survive navigation — it cannot live in component state that unmounts. Missed streaming tokens during navigation are acceptable; the finalized message will arrive via normal reconnection.

---

### REQ-CONV-021: Error Resume Affordance

WHEN a persisted conversation enters an error state whose typed error policy is user-resumable
THE SYSTEM SHALL display a retry/resume affordance in the conversation error banner
AND that affordance SHALL send `continue` through the normal chat message path

WHEN a persisted conversation error is not user-resumable (for example content filtering or context exhaustion)
THE SYSTEM SHALL NOT display the same retry/resume affordance
AND SHALL display recovery guidance appropriate to that error kind

WHEN a provider invalid-request error enters a persisted error state
THE SYSTEM SHALL retain the diagnostic and offer manual retry, dismissal, and revised input in the same conversation
AND SHALL NOT automatically retry the rejected request

WHEN the client detects that it cannot decode a conversation state or its error classification
THE SYSTEM SHALL represent that failure separately from provider error states
AND SHALL display reload guidance without inferring chat, retry, dismissal, cancellation, or model-change authority

WHEN an authentication failure enters a persisted error state
THE SYSTEM SHALL treat it as non-auto-retryable but user-resumable after credentials are refreshed or fixed

WHEN a provider prompt rejection enters a persisted error state
THE SYSTEM SHALL explain that the assembled prompt was rejected
AND SHALL keep the message composer available for revised input
AND SHALL offer an explicit `continue` retry without claiming that the identical rejected request will be replayed automatically

**Rationale:** Runtime automatic retry safety and user-triggered resume are separate capabilities. Auth failures must not spin in an automatic retry loop, and prompt rejection must not automatically replay the same refused request, but neither condition should force users to abandon the conversation and its accumulated work.

---

### REQ-CONV-022: Conversation View Density

THE SYSTEM SHALL expose a conversation view-density preference with two values, `full` and `compact`, defaulting to `full`
AND persist the chosen value across sessions and conversations
AND apply the active density to the rendering of every conversation

WHEN density is `full`
THE SYSTEM SHALL render every message other than a system-generated input at full fidelity, identical to a conversation viewed with no density preference set
AND SHALL render each system-generated input as the collapsed row of REQ-CONV-023a, expandable in place to full fidelity ([ADR-302](../adrs/302_machine-generated-inputs-are-not-navigation-stops.md))

WHEN density is `compact`
THE SYSTEM SHALL collapse each agent turn's tool calls into a single inline pill strip, one pill per tool call in invocation order, reusing the conversation's pill styling and tool-type colors
AND SHALL render consecutive tool-only agent messages from the same agent run in responsive grids of at most eight message members so lightweight tool cards share a row when space permits
AND SHALL reduce the grid column count as available width narrows without horizontal page overflow
AND for bash tool calls, span the available grid width and preserve command or handle-operation identity, lifecycle status, and elapsed or final duration within the collapsed card rather than reducing the card to a generic completion summary
AND for bash tool calls, render a bounded inline output tail from the best available live or final structured bash output, including a visible truncation indication when older output has fallen out of the bounded tail
AND render every assistant text block in full without truncation or folding
AND render user messages at full fidelity, except that each system-generated input renders as the collapsed row of REQ-CONV-023a, as at `full` density
AND treat density as a presentation choice only, not as permission to omit assistant prose or live tool facts available to the other density

WHEN a collapsed tool-call pill is clicked
THE SYSTEM SHALL reveal only the full detail for that selected tool call and bring it into view
AND SHALL keep every unrelated tool call in the grouped run compact, interactive, and in invocation order

THE SYSTEM SHALL NOT hide any content without a visible click-to-expand affordance
AND SHALL NOT discard any content as a result of the active density

WHILE an agent turn is still streaming
THE SYSTEM SHALL preserve the full-fidelity rendering of assistant prose and finalized tool detail regardless of the active density
AND MAY keep tool cards spatially compact during the active turn so long as the same live tool facts remain visible in both densities

**Significance threshold:** "significant" assistant prose is a text block whose
length is at or above a single named cutoff (`SIGNIFICANCE_THRESHOLD`,
280 characters). That cutoff determines which assistant prose is a navigable
chapter (REQ-CONV-023); it does not affect prose visibility at either density.

**Rationale:** Long conversations are dominated by tool calls; the user's
prompts and the substantial assistant prose — findings, plans, summaries — get
buried. Compact density makes the scrollback skimmable by reducing tool chrome,
not by hiding the agent's commentary. Density changes layout, not truth: if the system
already knows which bash command is running, how long it has run, and what tail
it has produced, compact mode must remain able to answer those questions rather
than collapsing to a lower-information badge.

---

### REQ-CONV-023: Conversation Navigation

THE SYSTEM SHALL display persistent conversation navigation as exactly one surface at a time: a horizontal strip above the message list, or a rail to its left
AND populate it with chapters from the available conversation history in conversation order
AND extend the surface as older history becomes available
AND assign the surface a single fixed role that does not change between cold load and streaming, across tiers, or when the surface switches
AND give both surfaces the same item model: chapters, filters, ordering, accessible provenance, scroll-spy result and positioning command; each surface truncates the conversation text in labels and accessible names, and the rail may fold earlier replies

WHEN the viewport is compact (<= 1024px), or the conversation pane is narrower than 756px, or no measurement of the pane exists
THE SYSTEM SHALL show the strip

WHEN the viewport is desktop-sized (> 1024px) and the conversation pane's own measured width is at least 756px
THE SYSTEM SHALL show the rail in place of the strip
AND use the desktop-narrow arrangement (150px rail) on a 1025-1279px viewport, or on a wider viewport whose pane is narrower than 1260px
AND use the desktop-wide arrangement (180px rail) on a viewport of at least 1280px whose pane is at least 1260px
AND show one line of recognizable text per row at rest, in both arrangements, small and at regular weight
AND make prompts the most legible text in the rail, except the one pending question, with replies, count rows and every other question indented and more muted, and context boundaries set apart by space
AND draw no border, divider, background, shadow or box around the rail, and no fill, box, bar or kind marker on any row in any state, except that a question begins with a plain "?" text character in its row's own text color and weight, so the rail shares the transcript's background
AND distinguish the current row by accent-colored text alone, and keep a visible ring on a keyboard-focused row
AND keep prompts and the current row at a contrast of at least 4.5:1 in both themes, without dimming any row by opacity
AND fade content that overflows the rail at its top and bottom edges, and keep its scrollbar hidden unless the rail is hovered, without the scrollbar changing the layout
AND emphasize a pending question at rest, by text color alone and ahead of every row but the current one, as the only row so treated
AND raise the rail's text, other than a pending question, one step of contrast while the pointer is over it or a row has keyboard-visible focus, moving and reflowing nothing
AND scroll the rail independently of the transcript while keeping the current chapter, or the count row standing in for it, in view as chapters or the rail's size change; expanding or collapsing a group does not scroll the rail to it
AND make every loaded chapter operable from the keyboard, directly or after expanding its group
AND take the first measurement before the first paint

WHEN a pointer rests on a rail row or a rail row receives keyboard-visible focus
THE SYSTEM SHALL, after a short delay, show a supplementary card to the right of the rail with up to two lines of the row's prompt, up to three lines of the row's text, and its origin without opaque identifiers
AND float the card over the transcript within the viewport, without moving the transcript or the rail, taking focus, or covering rail rows
AND associate the card with its row as a description while it is shown, and leave every row fully operable without it
AND keep the card while the pointer is over it, and dismiss it on Escape, on rail scrolling, when the pointer leaves both row and card, on press and on blur
AND dismiss it when its row leaves the rail and when the window is resized
AND consume only the Escape that dismisses it, ahead of every other Escape action, and not show the card for touch input
AND neither open nor keep the card while a pointer button is held

WHEN a transcript selection is dragged or released over the rail
THE SYSTEM SHALL resolve it to the line at the pointer's height, as over the transcript's own margin, so that it never includes card, rail or status text and can still be annotated (REQ-PF-019)
AND leave the rail responsive to the pointer once the press is over, however it ends

WHEN a drag begins on the rail or its card
THE SYSTEM SHALL select no transcript text

WHEN the pointer wheel turns over the rail
THE SYSTEM SHALL scroll only the rail, and scroll nothing once the rail has reached its end

WHILE the rail is shown
THE SYSTEM SHALL treat as one reply group every maximal run of assistant prose chapters with no other chapter, unloaded boundary or operator input between them, and SHALL NOT fold anything in the strip
AND end a group at every question, and at every operator input whose provenance is navigable, including one that yields no chapter, such as a skill invocation or an attachment-only message
AND NOT end a group at a machine-generated input, so a sub-agent result continues the turn and a reply to a tracking update, reminder or subscription event joins the preceding group
AND treat prose before the first loaded prompt as a group with no prompt
AND show a group of one reply as that reply alone, and a larger group as a count row naming its earlier replies followed by its latest reply, which is its last in loaded order and is never called final
AND count loaded chapters only, so loading older history can grow a group at its start
AND collapse every group by default and expand or collapse it only when the user activates its count row, never because of scrolling, find or a jump
AND keep a group expanded while replies are appended or older replies are prepended, and after a split keep expanded only the part that was expanded by the user's activation
AND reset expansion when the conversation changes, on unmount and on reload, but not when the surface switches
AND present the count row as a disclosure, its state exposed to assistive technology, that neither selects a chapter nor moves the transcript, with the prompt, count row, earlier replies when expanded, and latest reply in that focus order
AND keep keyboard focus on the row that stands for the focused chapter when folding removes the focused row

WHEN the conversation pane changes width, such as when the sidebar, file explorer or a split-pane viewer opens or closes
THE SYSTEM SHALL choose the surface again from the new pane width without remounting the transcript
AND preserve the reader's position, or keep following the tail when the reader is at the tail

THE SYSTEM SHALL treat as a chapter every prompt except machine-generated inputs, and every assistant text block at or above the significance threshold (REQ-CONV-022)
AND SHALL treat as machine-generated exactly the inputs whose stored provenance is system-generated (including sub-agent results and saved tracking observations), a scheduled-reminder delivery, or a subscription event
AND SHALL keep every other provenance navigable, including inputs sent by another local or remote conversation or Coordinator (such as a created conversation's opening objective), a sub-agent's opening task assigned by its parent, and inputs with no recorded provenance
AND SHALL determine this classification solely from typed provenance, not from message text, so a user prompt quoting a system-input label remains navigable
AND SHALL require every provenance kind to be explicitly classified, so a new kind cannot become a navigation stop or be excluded by default
AND SHALL exclude machine-generated inputs from navigation stops without removing them from the chronological transcript or changing message anchors
AND render each chapter that is not folded as an item distinguishing a user prompt, assistant prose, an agent question, and a continuation boundary: by type styling in the strip, and by indentation, text color, spacing and a question's leading "?" in the rail
AND label prompt and prose items with human-meaningful conversation text — the opening of the prompt or prose, truncated by each surface when it renders rather than in the chapter itself
AND on both surfaces show assistant prose as the transcript displays it, without its Markdown syntax but keeping list ordinals, and show prompt text as typed, changing only whitespace and length
AND label continuation items as context boundaries in aggregate chronological order
AND NOT expose opaque internal display identifiers, render-unit keys, sequence numbers, or placeholder IDs as the chapter label

THE SYSTEM SHALL treat as a chapter every accepted blocking structured question ([ask-user-question](../ask-user-question/requirements.md) REQ-AUQ-001), labelled with its first question's text
AND SHALL NOT treat as a chapter a question rejected by validation (REQ-AUQ-005) or a Coordinator question (REQ-AUQ-010)
AND SHALL show the question as pending exactly when the newest member awaits a response to that asking message, as answered or dismissed when its resolution is recorded (REQ-AUQ-014), and otherwise as closed
AND SHALL begin every question with the same "?" in its item's own text color, whatever its state, give each state its own accessible name, and say "Question" and its state as text in the rail's card
AND SHALL show a dismissed or closed question without a reply entry of its own
AND SHALL keep an answer as its own prompt chapter by provenance, including when the question it answers is in unloaded history
AND SHALL give a question its own navigation identity when its message also holds significant prose, ordering it after that prose
AND SHALL keep a pending question visible in the strip at whichever edge it would leave by, including when queued prompts follow it, fitting every other item beside it
AND SHALL NOT scroll the strip when the pending question becomes current
AND SHALL present pending as the state of that history entry, not as a live activity indicator (REQ-CONV-007)

THE SYSTEM SHALL use the same persisted continuation-message identity for the chronological boundary marker and its navigation stop
AND SHALL make unloaded boundaries selectable from aggregate topology without eagerly fetching their message history
AND SHALL treat an unresolved boundary representation as unknown until the page holding its accepted opening resolves it, rather than as no represented opening
AND SHALL resolve such a selection through the bounded earlier-history loader and exact-message positioning authority
AND SHALL present completed boundaries as compact native web markers with handoff text and provenance disclosed on demand, not as ordinary conversational prose

WHEN a chapter item is activated
THE SYSTEM SHALL issue one virtualizer-owned positioning command to that chapter's message, including when the loaded target is outside the rendered window
AND SHALL give the reader durable scroll ownership so later tail growth does not displace the selected chapter
AND SHALL briefly highlight the selected message once its row is rendered
AND SHALL NOT use delayed DOM scroll-position corrections to land or highlight the target

WHEN another chapter item is activated before the prior selected row is rendered
THE SYSTEM SHALL make the newest selection authoritative for both positioning and highlighting

WHILE the user scrolls the conversation
THE SYSTEM SHALL highlight exactly one chapter currently in view, or the count row standing in for it, and none when no chapter is in range (scroll-spy)
AND SHALL treat the first chapter of a transcript row as that row's heading, and highlight a later chapter of the same row only once the row starts above the viewport

WHILE an agent turn is streaming
THE SYSTEM SHALL surface that turn as the newest chapter as its significant prose accumulates, without changing the surface's role

**REQ-CONV-023a:** THE SYSTEM SHALL render a system-generated input in the chronological transcript as one muted line by default, naming its origin and a short summary (at widths of 768px and below the summary sits beneath the origin line and may wrap to two lines, [ADR-303](../adrs/303_compact-system-input-summary-may-wrap.md)), and SHALL let the user expand it in place to its full content and collapse it again. The collapsed line SHALL keep the input's message anchor, SHALL be a touch target of at least 44px on touch input and in the compact layout, and SHALL expand when find-in-conversation highlights its text or one of its attachments. Only system-generated inputs collapse: scheduled-reminder deliveries and subscription events are excluded from navigation (REQ-CONV-023) but keep their own transcript presentations, and a sub-agent's opening task renders as an ordinary prompt.

**Rationale:** The whole-conversation chapter surface is the navigation aid for a
long scrollback — it answers "what happened, and how do I get back to it"
(transparency questions 4, 8, 11-12). Sharing the significance threshold with
the compact-density upper bound (REQ-CONV-022) keeps a single definition of
"significant," so a prompt or substantial finding is exactly the content the
user can both skim to and jump to. The chapter label must be human-meaningful
because the surface is a reading/navigation aid, not a debugger surface; showing
an opaque internal identifier would force the user to decode implementation
state instead of recognizing the moment they want. A fixed role — navigation
always, on cold load and while streaming — avoids the ambiguity of a slot that
means different things at different moments; live activity is the StateBar's
job (REQ-CONV-007). Users navigate by their own prompts and assigned objectives; machine-generated
inputs (tracking snapshots, sub-agent results, reminders, subscription events)
would crowd those prompts out of the surface and interrupt reading in the
transcript, so they stay chronological and anchored but leave navigation;
system-generated inputs additionally render collapsed. Classifying by typed provenance rather than text keeps a user
prompt that quotes such an input navigable, and an exhaustive classification
forces each new provenance kind to be decided rather than defaulted ([ADR-302](../adrs/302_machine-generated-inputs-are-not-navigation-stops.md)). Agent questions are moments the user decided something, so they are stops
too; their state comes from the recorded resolution rather than from adjacent
text ([ADR-306](../adrs/306_question-resolutions-are-a-persisted-relation.md)).
A rail shows enough of a prompt to recognize it and uses side space that the
reading maximum leaves empty; the strip remains wherever that space does not
exist. The pane's measured width decides, because the sidebar, file explorer
and split-pane viewers consume viewport width. The rail must not read as one
more pane beside the sidebar and file explorer, so it is text without chrome;
recognizable text at rest is what makes it worth its width. A tool-heavy turn yields many
prose chapters, so the rail folds all but the latest to keep prompts close
together; the strip has no room for a count row and keeps them all ([ADR-304](../adrs/304_three-slot-desktop-conversation-layout.md)).

---

### REQ-CONV-024: Automatic Context Continuation Control

WHEN the user views a stable ordinary ProductConversation or the stable Global Coordinator aggregate
THE SYSTEM SHALL expose one aggregate-scoped automatic context continuation control
AND SHALL show that aggregate's saved preference, including ON initialized for a new aggregate and OFF retained for an existing preference or explicit opt-out
AND SHALL allow explicit opt-out without treating a loading or failed read as an established ON preference
AND SHALL explain that the control applies only to future entries into context exhausted state
AND SHALL NOT imply that enabling it starts, wakes, or resumes a row that is already context exhausted
AND SHALL NOT imply that disabling it cancels already-admitted continuation work

WHEN the viewed route is a subordinate conversation, sub-agent, legacy row-only fallback, or another aggregate kind
THE SYSTEM SHALL NOT expose the automatic continuation control

WHEN one admitted automatic continuation operation opens its bounded no-progress breaker or cannot complete
THE SYSTEM SHALL show the actionable failure persisted for that admission
AND SHALL keep the predecessor's accepted generated handoff visible
AND SHALL present an explicit safe retry or fallback through the shared manual continuation operation using that same payload and opening-message identity
AND SHALL NOT imply that the failure disables later automatic continuations for the aggregate
AND SHALL NOT silently loop, fabricate progress, or introduce a separate automatic-retry action

**Rationale:** Automatic continuation configuration belongs to the durable conversation users recognize, not to a replaceable transcript segment. Prospective semantics prevent a toggle from misrepresenting already-exhausted or already-admitted work, while the shared continuation operation remains the single recovery path.

---

### REQ-CONV-025: Bounded Markdown Disclosures

WHEN conversation Markdown contains a complete top-level, non-nested `<details>` envelope with one leading `<summary>` element
THE SYSTEM SHALL render a native disclosure whose summary contains Markdown phrasing content and whose body contains Markdown block content
AND SHALL preserve native summary focus and keyboard activation
AND SHALL default to collapsed unless the details opening contains the `open` attribute
AND SHALL retain only boolean `open` from source wrapper attributes, with presence meaning true regardless of its value
AND SHALL NOT enable raw HTML execution or raw HTML reparsing to provide this feature.

Whitespace MAY precede the leading summary. Same-line and multiline summary/body boundaries SHALL use the same recognition rules. Summary content SHALL be parsed as phrasing, not as a block document, and SHALL NOT introduce reference definitions. Source attributes other than boolean `open`, including event handlers, styles, and identifiers, SHALL NOT become disclosure DOM properties. Existing Markdown URL safety policy SHALL remain in force.

WHEN a candidate is malformed, incomplete, nested, lacks a leading summary, or occurs inside a native Markdown container rather than at document root
THE SYSTEM SHALL NOT promote that candidate to a disclosure
AND SHALL keep rejected wrapper syntax and ordinary following content visible under the surrounding Markdown interpretation, without swallowing the remainder of the message or manufacturing a closing delimiter.

A completed outer wrapper SHALL suppress promotion of nested descendants even when the outer wrapper is malformed. An unclosed prefix MAY expose a subsequent complete envelope only when its summary has already ended and native document-root ownership was established before that envelope began. Candidates found under an unfinished summary or a missing-summary prefix SHALL NOT be retroactively promoted.

Native code, escaped literals, link/image resources and titles, definitions, and opaque HTML contexts SHALL retain ownership of their contents; tag-shaped text in those contexts SHALL NOT become disclosure boundaries or definitions. This ownership SHALL NOT enable rendering of otherwise suppressed raw HTML. Rejected wrapper syntax outside such native-owned contexts SHALL remain literal text in its surrounding paragraph rather than forcing artificial block breaks.

WHEN a native-complete reference-label construct contains disclosure-shaped text
THE SYSTEM SHALL shield that text from disclosure recognition based on syntactic completeness, independently of whether a matching definition exists before or after it
AND SHALL retain native literal rendering for undefined references
AND SHALL NOT treat malformed or incomplete reference syntax as a blanket shield.

This syntax-first shielding is explicit Phoenix extension precedence, not a CommonMark requirement that undefined references resolve. Recognition membership SHALL remain separate from actual reference definitions.

WHEN rendering, streaming, selecting source ranges, or finding text in conversation Markdown
THE SYSTEM SHALL derive disclosure boundaries, rendered nodes, and searchable text from one canonical interpretation of the same source and Markdown configuration
AND SHALL retain original UTF-16 source offsets and line/column coordinates, including BOM and CRLF input
AND SHALL keep accepted disclosure envelopes intact when selecting rendered chunks
AND SHALL NOT rediscover definitions or boundaries through an independent chunk interpretation or by appending definition source to rendered chunks. A canonical interpretation MAY compile disjoint, native-owned source regions once with a shared real-definition context.

Ordinary Markdown SHALL preserve native semantic behavior for the selected basic or GFM configuration; GFM SHALL NOT be enabled implicitly. Real document and body reference definitions SHALL be decoded by the native parser, collected in source order with first definition winning, and shared globally across summaries, bodies, and surrounding content, including forward references. Original-source coordinates SHALL take precedence over native BOM-stripped offsets. Standard Markdown file and plan viewers SHALL retain their own renderer configuration; their find projections SHALL NOT promise conversation-only disclosure transformations that those renderers cannot display or mark.

For each source interpretation, let N be source length, E the native event count, and R any actual reference-context bytes copied. The extension SHALL bound character traversal by cN and event traversal by dE for fixed constants independent of candidate count, with O(N+E) auxiliary storage and O(N+E+R) extension overhead, or O(N+E log N+R) when indexed position relocation uses binary search. Native submissions over disjoint source regions SHALL have a documented fixed total source-volume bound. The extension SHALL NOT use input-dependent fixed-point rounds, overlapping ancestor/child reparsing, or per-candidate suffix parsing. These bounds govern extension work, not native speculative tokenization or downstream rendering internals; they SHALL NOT be represented as a whole-parser linear-time guarantee. Each streaming update is a separate interpretation, not a promise of incremental parsing across updates.

**Rationale:** Authors can make long explanations skimmable without losing inspectable content. A single native-context interpretation prevents rendering, source selection, and find from disagreeing, while fixed extension work avoids candidate-dependent reparse amplification.

### REQ-CONV-026: Continuous Aggregate History

WHEN viewing an ordinary ProductConversation or Global Coordinator on the web
THE SYSTEM SHALL present its continuation members as one chronological history
AND SHALL acquire older aggregate pages lazily for scrolling, chapter selection, and exact-message deep links
AND SHALL preserve original message identities, ordering, and reader anchors across acquisition and live continuation
AND SHALL keep boundary selection and browser back/forward navigation under the same message-positioning authority

WHEN a reader explicitly selects a prompt, prose, question, or context-boundary chapter
THE SYSTEM SHALL make that selection supersede earlier unresolved chapter-positioning intent
AND SHALL NOT position the reader at a superseded boundary when its delayed history page arrives
AND SHALL retain valid acquired pages for the same aggregate independently of the superseded positioning intent

WHILE a reader inspects a historical member
THE SYSTEM SHALL keep the composer attached to the newest writable member independently of the reader's selected history
AND SHALL retain exact source-transcript and source-tool evidence selection until the reader explicitly selects a different anchor
AND SHALL preserve unrelated query parameters and browser history when navigating boundaries

Aggregate history SHALL expose one `latest_opening` authority sum rather than a parallel pending boolean. Pending authority SHALL permit temporary deferral only of its exact reserved opening identity. Accepted generated context with boundary presentation SHALL settle that identity as represented by the named boundary; accepted user-authorized or edited content SHALL remain separately visible. Neither message role nor equal text without a completed handoff receipt SHALL authorize suppression.

A committed live opening observation SHALL settle opening readiness without requiring a successful aggregate refresh. Refresh failure SHALL remain visible without reverting that accepted edge to pending. Delayed pending snapshots SHALL NOT undo an accepted observation for the same edge. A content-update observation SHALL recompute presentation while retaining the accepted edge and message identity. A delayed accepted-opening content update whose durable transcript generation has been superseded SHALL deliver a coherent committed content, generation, and presentation envelope for that same identity in both live and reconnect replay paths. It SHALL retain its event cursor and unrelated owed replay events. Missing or future generations and wrong content at the current generation SHALL NOT borrow newer opening authority. These reconciliation rules SHALL preserve reader anchors, message order, and independent composer authority under REQ-CONV-002 and REQ-CONV-006.

Global aggregate history SHALL NOT acquire ordinary Open/History lifecycle, Close actions, work identity, or ordinary mutation authority. Native Swift navigation is outside this web contract.

---

### REQ-CONV-027: Unread Conversations and Mark Unread

WHEN an ordinary ProductConversation or the Global Coordinator receives agent, tool, error, or system output that the user has not viewed
THE SYSTEM SHALL show that conversation as unread in the conversation list and on the Global entry

WHILE the user views a conversation in a visible, focused window
THE SYSTEM SHALL mark it read through its latest message, including messages that arrive while it is being viewed

WHEN the user marks a conversation unread from the list or from the conversation itself
THE SYSTEM SHALL show it as unread on every client until the user opens it again or marks it read
AND SHALL NOT clear the mark because that or any other client keeps the conversation on screen

WHEN the user marks an unread conversation read from the list
THE SYSTEM SHALL show it as read without opening it

WHEN a client asks to mark a closed ordinary ProductConversation unread
THE SYSTEM SHALL store nothing and answer that it is read

Read state SHALL be stored by the server per ProductConversation so every client sees the same state and continuation does not reset it. A conversation whose latest message is user-authored SHALL NOT be unread solely because of that message. The list SHALL distinguish an explicit unread mark from new activity.

A closed conversation SHALL never be shown as unread or offer to be marked unread.

---

### REQ-CONV-028: Back and Forward Between Conversations

WHEN the user goes back
THE SYSTEM SHALL return to the conversation visited immediately before the current one, at the location last held there
AND SHALL replay every earlier visit in order on repeated use, including repeated visits to the same conversation

WHEN the user goes forward after going back
THE SYSTEM SHALL retrace those visits in the opposite order

WHEN the user opens a different conversation by any other means after going back
THE SYSTEM SHALL discard the visits that were ahead

THE SYSTEM SHALL count ordinary conversations and Ember as visits
AND SHALL NOT count other pages, navigation within one conversation, or a redirect to a conversation's canonical route

WHEN the user goes back from a page that is not a conversation
THE SYSTEM SHALL return to the conversation most recently left

THE SYSTEM SHALL offer both directions as sidebar buttons that name their destination when it is known and are disabled when there is none
AND SHALL offer them as the global shortcuts of REQ-KB-002, including while the user is typing

THE SYSTEM SHALL keep the visits per browser tab or app window across page reloads
AND SHALL NOT share them between tabs or windows

WHEN a conversation whose creation never finished is discarded while it is open
THE SYSTEM SHALL remove its visits

**Rationale:** A native app window has no browser back control, and browser history also records movement within a conversation, so it cannot answer "take me to the last chat". Navigation inside a conversation remains governed by REQ-CONV-026.
