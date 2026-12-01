# Render the current Project / WorkScope architecture as a build-bundled D2 living document

## Milestone and review gate

Produce a readable, physical current-state architecture diagram from in-tree D2, served on a static documentation page linked from About. Show the rendered result to the user as the next milestone. Stop for review before mapping the next-state architecture or committing. The user explicitly wants to map `next` together and commit together; do not auto-commit this milestone.

This is documentation and build/UI wiring only. Do not implement the discussed domain refactors. The separate /new crowding hotfix belongs to conversation d2061fd5-d6a4-44e9-ade8-d8b1958f5fa7 and is out of scope.

## User-visible contract

Each build serves its own in-tree diagram, not a diagram fetched from main or an external renderer. About links to an architecture page that works in development and in the production embedded UI. The page is static documentation of that build's implementation, not a live deployment/resource inventory. All rendering assets are local; no runtime network rendering, installed D2 requirement on the deployed host, or filesystem access to the source checkout.

## Current evidence and entrypoints

- About: `ui/src/pages/AboutDeploymentPage.tsx`, with tests and colocated CSS.
- Routes: `ui/src/App.tsx`.
- Build: `ui/package.json`, `ui/vite.config.ts`, `dev.py`; UI output is embedded via `crates/phoenix-ide/src/api/assets.rs`.
- No D2 files, D2 build integration, or available local `d2` executable were found during Explore. Select a small, reproducible, pinned rendering approach compatible with local/CI/release UI builds; do not add a diagram platform.
- Domain/environment: `crates/phoenix-core/src/work_scope.rs`, `domain/product_conversation.rs`, `domain/db_schema.rs`.
- Ordinary creation: `crates/phoenix-ide/src/runtime/creation_worker.rs`, `crates/phoenix-db/src/product_creation.rs`.
- Scope persistence and continuation: `crates/phoenix-db/src/lib.rs`, including `insert_work_scope_tx`, `persist_approved_task_authority_inner`, `continue_conversation_tx`.
- Execution and approval: `runtime/executor.rs`; continuation services and state-machine transitions.
- Ownership and Close: creation reservations/owner markers, published worktree identity/fingerprint, `runtime/close_retirement.rs`, `specs/work-lifecycle/`.
- Git consumers: `api/git_handlers.rs`, `runtime/pr_status_poll.rs`, `git_ops.rs`.
- Read the owning deployment-info and other relevant specs before changing specified behavior. GitHub roadmap #806 could not be retrieved in Explore because network is blocked; retry in Work and report if still unavailable.

Reverify checkout reality at implementation time: earlier conversation findings are evidence locators, not a substitute for inspecting the source that this build will contain.

## Implementation

1. Author a physical D2 current-state view in a clear in-tree architecture documentation location. Use actual containment, locations, ownership boundaries, and labeled references; not merely a lifecycle flowchart. Give supporting flows separate panels/views if needed for readability rather than one unreadable graph.
2. Cover the system slice discussed: logical records in SQLite; ProductConversation and transcript segments; WorkScope environment/authority/resources; selected source checkout; real managed worktree layout and Git administrative ownership data; unowned Direct directory; runtime/tools; creation, approval, continuation, and Close relationships. Distinguish references from physical containment and ownership.
3. Document awkward current reality honestly: ordinary creation bypasses legacy Project; a scope environment currently represents one worktree or unowned cwd; approval currently performs Git mutations; approval's separate-environment action differs from same-scope context continuation; child cwd overrides currently exist. Verify each assertion against the checked-out implementation.
4. Distinguish live legacy Project authority from the dormant GitRepository model. Do not label live Close dormant merely because implementation symbols contain `foundation`. Show dormant pieces in a clearly separate note/panel, not as live runtime authority.
5. Include a concise legend and source-symbol references/evidence notes so the authored diagram can be maintained with code changes. This is descriptive architecture documentation, not a new normative specification. Label it as current implementation, not the agreed target.
6. Generate a static SVG (or equivalent static D2 output) from the in-tree source as part of the normal development/build pipeline. Use one authored source of truth; no independently maintained diagram image. Missing/invalid source or render failures must not silently ship stale output. Keep rendering deterministic where supported; no unnecessary renderer in the application runtime bundle.
7. Provide a static architecture page with readable labels, a practical full-size/open-diagram affordance, a textual legend/summary, and access to the exact bundled D2 source. Link from About. Preserve readability on desktop/mobile without building a custom diagram editor or interaction framework.
8. Ensure assets are version-bound through the normal build and cache behavior. Prefer existing build identity rather than a separately authored version field. Verify a new build does not display an older cached diagram. Keep backend changes minimal; use the existing UI/static asset delivery where suitable.
9. Add a short maintenance instruction explaining source ownership, how to render/validate, and that implementation changes should update this document. Do not claim automated semantic drift detection.

## Validation

- Render valid D2 using the pinned tooling.
- Test the About link and architecture page/source asset references.
- Exercise the normal UI build and confirm page, rendered diagram, and matching D2 source are included in its output and usable through production-style serving, not only Vite dev fallback.
- Check missing/stale artifact and caching behavior at the actual serving boundary; do not accidentally ship an immutable fixed-name asset that survives upgrades with old contents.
- Run focused UI/build tests and applicable `./dev.py check` validation; classify failures.
- Use browser screenshots and inspect them. Present an actual rendered preview plus a reachable local page URL to the user. Review label legibility, arrows, containment, legend, desktop and narrow-screen usability. No production deployment required.
- Review physical/identity/lifecycle assertions against implementation. Generation proves source/image parity, not truthfulness of the authored model.

## Agreed target design to preserve for the later joint `next` session

These are discussion decisions, NOT current-state claims and NOT implementation scope here:

- Project is a named directory composition. ProductConversation identity/lifecycle remains unchanged.
- WorkScope owns one physical execution root, authority, and runtime resources.
- A Git worktree component instantiates from a source into that root, records ownership, supports explicit repository targeting/live observation, and supplies loss inspection/retirement to one scope-level Close ritual.
- Shared non-Git directory references may be writable. Shared originals are never deleted by Close. Root-level files also participate in loss inspection.
- SQLite is the approval source of truth. Reviewed artifact validation precedes approval; task-file status updates are subsequent safely repeatable bounded-retry effects. File-effect failure does not invalidate durable approval. No approval-triggered staging, commits, branch creation/switching, or Git prerequisite. Task tool eligibility and registries change together.
- `Continue` resumes normally; `Compact and continue` composes existing same-ProductConversation/same-WorkScope continuation. Chosen next operation is durable; explicit choice is independent of automatic continuation preference. Remove approval-specific separate-environment provisioning.
- All ordinary subagents inherit the parent's configured execution environment, including absence of a filesystem. Remove cwd overrides in public/internal admission; Explore/Work selects permissions. Existing read-only/authorization protections remain; starting cwd is not sandbox confinement.
- Multiple repository-aware PR associations and one focused viewer are developer conveniences, not atomic cross-repository delivery. Keep minimal authoritative membership/ownership state and observe current Git state. Preserve purpose-specific starting baselines without mirroring current HEAD.
- Remove implicit pathname-derived identity/authority and assess dormant repository machinery for deletion, not activation.

## Non-goals

No domain/schema/approval/subagent/Close refactor, no multi-directory feature rollout, no new-page hotfix, no target-state D2 yet, no runtime topology scanner, no external documentation service, no generic plugin framework, no production deploy, and no commit before the user's review gate.

## Deliverable

Show the user the rendered current-state architecture page, explain the most consequential couplings it makes visible, and list any evidence gaps. Then pause so the user and agent can map `next` together.

## Evidence and maintenance extension

The current-state page also includes linked evidence cards generated from `docs/architecture/evidence.json`: code/spec/test anchors, explicit qualifications, and revision-aware source links. The same metadata supports the bounded `MAINTAIN.md` agent brief. Run that brief once before scheduling weekly automation; no weekly job is authorized at this milestone. Keep the page static, with native SVG links and no live architecture inventory or diagram application.

## Current review milestone

Current-state D2, evidence metadata, build generation, and About integration are implemented but intentionally uncommitted pending user review. The initial read-only maintenance dry run found no reviewed Git baseline yet; its corrections include common-Git-anchor worktree placement, the detached-approval no-Git path, and ordinary-child cwd rules. It did not execute the cited runtime tests. UI renderer/interaction validation is recorded in the conversation; source anchors establish existence, not semantic proof or comprehensive test coverage.

Initial milestone validation (before the typography/layout redesign): 51 focused renderer/About tests passed; the production UI build and frozen-lockfile install passed. Applicable `./dev.py check` steps passed except `pkglock-clean`, which rejects the intentionally uncommitted lockfile change. The local debug Rust assets handler served all eight generated artifacts with matching bytes/content hashes, correct content types, and immutable caching; an unknown hash returned 404. This verifies the serving route, not a newly deployed release binary. Desktop/mobile screenshots were inspected, native diagram-to-evidence navigation worked, and a 390px viewport had no body overflow while readable-scale diagram scrolling remained contained. No cited Rust runtime tests were executed by this documentation task.

Typography/layout redesign validation: 53 focused renderer/About tests and the production UI build passed. The applicable `./dev.py check` lanes passed except `pkglock-clean`, which still rejects the intentionally uncommitted lockfile. Diagram labels now use bundled IBM Plex Sans; page chrome and diagram themes are neutral monochrome. Chromium and WebKit screenshots were inspected at 1512×860 and 390×844. Both engines showed no body-width overflow, supported native two-axis wheel scrolling at intrinsic SVG scale, and followed a lifecycle SVG link to its evidence card. Rendered physical-diagram fill/stroke probes found no chromatic colors. All eight generated assets matched disk bytes and filename content hashes through the local debug Rust handler. The generated page has no gesture scripts or restrictive viewport settings; physical Safari pinch and the public Phoenix preview were not manually verified. The file-viewer HTML link is the review entry point, not an asserted working direct public preview URL.

Evidence-panel / flow-navigation refinement: sources and qualifications now open in a native fragment-targeted right-side panel, with a bottom sheet on narrow screens and an explicit close link. All 31 diagram flows (14 physical, 17 lifecycle) carry evidence links on both the label and a widened connection-path target. Missing flow evidence fails the build. Each implementation/test/contract anchor expands to an escaped, line-numbered source excerpt bounded to 25 lines, so source inspection does not require new-tab navigation blocked by Phoenix's preview sandbox. Dirty-build excerpts and base-revision GitHub links are distinguished.

Validation for this refinement: 56 focused tests and the production build passed. Chromium and WebKit, with JavaScript disabled, exercised line-path mouse clicks, keyboard activation, evidence close/index round trips preserving nonzero native pan offsets, inline source disclosure, 1512×860 laptop and 390×844 mobile layouts, and an iframe with Phoenix's `sandbox="allow-same-origin"` policy. All 31 connection paths have single, unnested flow anchors; full SVG XML reparsing succeeded in both engines. The eight current artifact URLs matched served bytes and filename hashes. Applicable `./dev.py check` lanes passed except the same intentionally uncommitted `pkglock-clean` gate. A bounded independent read-only review found no concrete introduced defect; it did not rerun the browser evidence. No physical Safari gesture test, commit, deployment, or public-preview-route verification is claimed.

## Master code/runtime replacement

Following the user's request for a master code and runtime system map rather than lifecycle timelines, the second view is replaced by `runtime.d2` and is now the default **Code & runtime** view. Physical is retained. The map separates client/API, admission, durable turn claims, the pure reducer and conversation runtime, database/LLM/tool adapters, host engines, delegation, terminal/chain channels, and the alternate CLI. Selected code responsibility and exchange boundaries are descriptive, not a complete import graph or separate processes per crate. The earlier lifecycle source remains unshipped. README and maintenance instructions now identify the active maps.

Validation: 57 focused renderer/About tests pass, including a real-source D2 rendering regression comparing every authored flow with its linked path and evidence card. The production UI build passes. Chromium (system Chrome) and WebKit with JavaScript disabled validate all 36 flows (14 physical, 22 runtime), full SVG XML parsing, no nested anchors or missing evidence, native two-axis wheel pan, component and line-path clicks, keyboard activation, inline source excerpts, and close/index round trips preserving pan. Laptop 1512×860 and mobile 390×844 screenshots were inspected. The Phoenix-style `allow-same-origin` iframe preview sandbox works for map-to-source disclosure. All eight current content-hashed artifacts match served bytes and filename SHA-256 prefixes through the local Rust assets handler; an unknown hash returns 404. The reviewed HTML is `ui/dist/assets/architecture-fbe2cf472029a8f9.html`. A bounded independent source review found no materially misleading backend claim at the map's selected granularity. It is not executed runtime coverage.

Applicable `./dev.py check` lanes pass except `pkglock-clean`, which rejects the deliberately uncommitted architecture dependency lockfile change. Rust/E2E/Allium lanes are path-gated out. `git diff --check` and task validation pass. Physical Safari hardware pinch and the public preview route remain unverified. No runtime implementation changes, commit, schedule, or deployment were made. Continue to hold this task in-progress for the user's current-state visual review.

## Rebase onto `origin/main` (`fa8efa66d`) and evidence refresh

Opened PR #1265 with the pre-rebase work as-is, then rebased onto `origin/main` (`fa8efa66d`, 191 commits ahead of the previous baseline `0d9f2ac05`) and updated both diagrams, evidence cards, reading notes, maintenance brief, and boundary text from the actual source diff:

- Renumbered this task from `99003` to `05005` after `main` claimed `99003`.
- Rewrote the `close` evidence card, `physical.d2` managed-worktree note, `README.md`, and inline boundaries for ADR-300 (stateless re-runnable inspect-then-retire loop across user HTTP routes, Coordinator `close_conversation`, and own-agent self-close; ignored/build paths block by ignored/untracked root; move-aside + positive-evidence writer probe + move-back on late blocker), ADR-298 (non-destructive worktree reconciliation), and ADR-299 (read-only About → Disk inventory).
- Updated `delegation` and `runtime-agents` for the two-phase native spawn admission/activation handoff (`start_selected_spawn_agents_tool`, `start_spawn_agents_tool_from_selection`, `NativeSpawnHandoff`, `NativeSpawnControl`, `close_native_spawn_batch`) and restart recovery of committed child terminal submissions (`recover_sub_agent_terminal_acknowledgement`).
- Updated `runtime.d2` and `runtime-llm`, `runtime-state`, `runtime-tools`, `runtime-browser`, `runtime-mcp`, `runtime-host`, `runtime-resources`, `runtime-core`, `runtime-storage`, `runtime-transport`, `continuation`, `creation`, and `approval` for removed Fireworks / added Google Gemini + user TOML external model catalog (ADR-269), per-route `ToolDiscoveryMode` + `ToolSearch` + 12 deferred browser tools + `deferred_tool_hint` (ADR-278/294), 8-slot bounded concurrent foreground tool batch barrier (`OrdinaryBatch`, ADR-283/284), explicit allow-listed child environments for Work Bash and stdio MCP (ADR-310), owner-bound Chromium launches with `LaunchRecords` and shutdown/startup cleanup (ADR-308), default-on automatic context continuation (ADR-256), `ReviewedProposal` provenance, `ProductCreationOrigin`, and expanded federation/Slack/Coordinator seams.
- Fixed anchor declarations that previously matched comments or re-exports (`pub fn transition(`, `phoenix-browser/src/session.rs`, `phoenix-mcp/src/stdio.rs`, `phoenix-mcp/src/http.rs`).

Validation on `fa8efa66d`: 57 focused tests pass, production UI build passes (`ui/dist/assets/architecture-84457512d8e8ffb8.html`), and Chrome + WebKit with JavaScript disabled verify all 8 content-hashed served artifacts, 36 flows (14 physical, 22 runtime), full SVG XML parsing, updated Close/LLM evidence panels, native two-axis wheel pan with pan preservation, and `allow-same-origin` sandbox iframe disclosure.

## Second refresh onto `origin/main` (`5d5baca6e`)

Rebased again after 63 more commits and resolved the `ui/vite.config.ts` import conflict. Source-diff-driven content changes: approval now persists in one transaction with a best-effort task-file rename, no Git operations or Git requirement, and Continue / Compact and continue only (ADR-313/314/315; the separate-environment handoff is no longer an approval choice); the `continuation`, `approval`, `close`, `delegation`, `runtime-state`, `runtime-storage` and `dormant-repository` cards and README/physical labels were updated accordingly. Close no longer retains attempt records or uses `close_foundation` / `close_retirement` (ADR-338; topology is in `product_admission.rs`, the writer scan in `close_simple/writer_scan.rs`). Child submissions record their receipt with their terminal state (ADR-335) and startup repair reads newest rounds (ADR-337). The unshipped `lifecycle.d2` source was deleted because its workflows no longer exist.

Validation: 57 focused tests, production build, Chrome and WebKit (JavaScript disabled; 14 physical + 22 runtime flows, line-path click, source excerpts, pan retention, sandbox iframe, 8 served hashed artifacts), and `./dev.py check` (all 18 lanes) pass.

Do not map the target state, schedule maintenance, commit, or deploy before the user's current-state review gate.
