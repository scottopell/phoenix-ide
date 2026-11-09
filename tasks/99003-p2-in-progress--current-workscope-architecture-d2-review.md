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
