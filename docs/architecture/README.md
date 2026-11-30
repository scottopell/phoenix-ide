# Current Phoenix architecture

These diagrams describe the implementation in the containing checkout/build. They are descriptive documentation, not normative requirements, live host inventory, or the proposed multi-directory design.

- `runtime.d2` — **Code & runtime**: the master software map. Client/API, durable orchestration, conversation runtime, pure event/effect decisions, storage, models/tools, host engines, delegation, and adjacent terminal/chain paths. It shows selected responsibilities and exchanges, not workflow steps or a complete import graph. A crate is not a separate process. The dashed type-dependency arrow denotes shared code, not runtime traffic.
- `physical.d2` — **Physical**: what runs where. Physical storage/layout, persisted relationships, ownership, and runtime boundaries. Boxes distinguish host filesystem containment from logical SQLite grouping; arrows are explicitly labeled.

`runtime.d2` replaces the shipped lifecycle view. The earlier `lifecycle.d2` source is retained but is not shipped or an active maintenance target.

## Read the current model accurately

Ordinary Git-backed `/new` creates one detached worktree at `<common-anchor>/.phoenix/worktrees/<product-id>`. The anchor is derived from the repository's common Git directory: the parent of a `.git` directory, or the common directory itself otherwise (falling back to the source root when discovery fails). For a linked source checkout this can be elsewhere, not below the selected checkout. The physical diagram illustrates a main-checkout layout. The selected repository's source files are not the execution cwd. The scope environment's cwd and worktree path refer to the allocated worktree. A non-Git selection uses a Direct, unowned cwd instead. The diagram does not imply that every conversation has an allocated filesystem root.

A ProductConversation can have several transcript segments; normal context continuation retains its ProductConversation and WorkScope identities. Multiple scope attachments can occur over a product lifecycle; the physical diagram shows the ordinary attached environment, not a claim of exactly one scope forever.

Legacy `Project` means a repository association, not a named directory composition. Ordinary product creation bypasses it, while older paths still use it. Hidden `GitRepository` tables and their singular nullable scope attachment are dormant. Live Close runs on the stateless, re-runnable `runtime/close_simple` + `phoenix-db/rerunnable_close` core (ADR-300), reusing topology lookup from `close_foundation` and the positive-evidence external-writer probe / broadcast helper from `close_retirement.rs`; none of that makes dormant `GitRepository` records live authority.

Initial/follow-up approval still performs Git operations in relevant paths. Detached-approved checkpoints are an exception: they settle approval without the initial branch-promotion path. This is not a guarantee that every approval creates a branch/commit. The separate-environment approval option provisions a new product/scope and copies the reviewed artifact. It is not normal same-scope context continuation.

Ownership during provisioning is recorded through a creation reservation/token and an owner marker in the worktree Git administrative directory. Published scope identity/fingerprint is a separate record. A normal `.git` directory is illustrated; linked source checkouts may use a common Git administrative directory elsewhere. This is schematic physical layout, not a promise that every Git admin path has the literal spelling shown.

Scope ownership does not mean everything is safe to lose. Close is a stateless, re-runnable inspect-then-retire loop shared by user HTTP routes (Close, Abandon, Mark-merged, Archive, Archive chain), Coordinator `close_conversation`, and an ordinary conversation's own self-close tool (which must be the sole tool call in its response). Ignored and build files (for example `target/`, `node_modules/`) block retirement and are reported by ignored or untracked root with counts and byte totals; there is no discard override. A blocked Close has no side effects and lists running owned processes separately. An unblocked Close stops owned processes, renames the worktree aside (`.<name>.closing`), rechecks for positive-evidence external writers and late writes, deletes the moved copy and its exact Git registration (moving back on a late blocker), and moves the conversation to History; retrying is calling Close again. Startup worktree reconciliation (ADR-298) and About → Disk inventory (ADR-299) are non-destructive and do not reclaim worktrees. User-owned Direct cwd is not a managed worktree to delete. Shared-directory members and an outer composed root are proposed future behavior and are deliberately absent here.

Execution isolation and tool dispatch also evolved beyond a static global registry: Work Bash and stdio MCP servers receive explicit allow-listed child environments (`phoenix_core::child_env::child_env`, ADR-310) rather than inheriting server secrets; automation Chromium launches are owner-bound to the Phoenix process with guardian cleanup and durable `LaunchRecords` (ADR-308); ordinary `ForegroundExecution::Concurrent` tool rounds run through an 8-slot sliding-window barrier (`OrdinaryBatch`, ADR-283/284); MCP and all 12 browser tools are deferred behind route-qualified `ToolDiscoveryMode` and `ToolSearch` (ADR-278/294); and `ModelRegistry` merges built-in Anthropic, OpenAI/Codex, and Google Gemini models with external `[[models]]` from user TOML / `PHOENIX_LLM_MODELS` (ADR-269). New conversations default to automatic context continuation (ADR-256).

## Reading on a laptop

The HTML uses a compact, light, square-edged layout with one diagram visible at a time. **Overview** fits the diagram to the canvas width; turn it off for the SVG's intrinsic readable scale. The canvas uses native two-axis overflow. Browser pinch/page zoom is left unrestricted: there are no gesture handlers, zoom scripts, `touch-action` overrides, or maximum-scale restrictions. The page delegates trackpad pinch behavior to Safari rather than providing its own gesture implementation. Physical Safari trackpad gestures and the public Phoenix preview have not been manually verified.

Diagram labels use bundled IBM Plex Sans, measured by D2 with the same font bytes it embeds into the SVG. Page controls use the platform system font. Font provenance and the SIL Open Font License are under `fonts/`; rendering does not fetch fonts from the network. The diagrams use a neutral grey theme rather than D2's default lavender/blue palette.

## Inspecting sources without leaving the map

Click a linked component, flow line, or flow label to open its evidence in a right-hand panel (a bottom sheet on narrow screens). The panel overlays the canvas without changing its size or resetting its pan position. **Close ×** returns to the map; **All evidence** opens the index. Native fragment navigation and disclosure controls work without page scripts.

Each source entry expands in place to show a bounded excerpt from this build, with its actual source line numbers. GitHub links remain available, but Phoenix's sandboxed HTML preview blocks ordinary new-tab clicks; the inline excerpt does not depend on them. Use a link's context menu to open it outside the preview. Dirty-build excerpts include local changes while GitHub links deliberately show the base revision without potentially false line fragments. Excerpts are context, not complete function bodies or proof of executed coverage.

Every D2 connection must carry a labelled evidence link. The build widens the connection's click target to 14 screen pixels and links its line and label together; it fails if a rendered connection lacks evidence rather than silently producing an unclickable flow. Standalone SVG exports omit those interactive wrappers.

## Evidence anchors

`evidence.json` is the shared input for the page's evidence cards and the maintenance agent. D2 elements and edges use stable `#evidence-...` links to those cards. The build checks source-path and literal-anchor existence and broken diagram references; it prefers a Rust declaration when resolving line links. Clean builds link to the exact source revision. Dirty builds identify that limitation and omit potentially misleading line fragments. Test anchors are corroboration locators, not results or full-coverage claims.

`MAINTAIN.md` defines a bounded, no-op-friendly maintenance run. Its initial dry run must be reviewed before any weekly automation is scheduled.

Use symbols rather than line numbers. Recheck the whole relevant path before updating the diagrams; a type's existence alone does not establish a live call path.

| Diagram claim | Source anchors |
|---|---|
| Product identity versus transcript row and scope | `crates/phoenix-core/src/domain/product_conversation.rs::ProductConversation`; `domain/db_schema.rs::Conversation`; `crates/phoenix-db/src/lib.rs::continue_conversation_tx` |
| Scope authority/environment shape | `crates/phoenix-core/src/work_scope.rs::{WorkScopeRecord, EnvironmentContext, WorkScopeEnvironmentRecord}` |
| Legacy Project fields | `crates/phoenix-core/src/domain/db_schema.rs::Project`; `crates/phoenix-db/src/ddl.rs` projects table |
| Ordinary creation bypasses Project; Git/default pin; Direct alternative | `crates/phoenix-ide/src/runtime/creation_worker.rs` ordinary product branch; `strict_product_creation_pin`; older branch's `find_or_create_project` |
| Creation ownership marker and cleanup | `creation_worker.rs::{write_product_creation_owner_marker, read_product_creation_owner_marker, verify_existing_product_creation_staging}` and unpublished staging cleanup; `crates/phoenix-db/src/product_creation.rs` resource reservations/publication |
| Published scope identity | `crates/phoenix-db/src/lib.rs::insert_work_scope_tx`; `crates/phoenix-core/src/git.rs::observe_worktree_fingerprint` |
| Runtime cwd projection and tools | `crates/phoenix-db/src/lib.rs::get_conversation_on`; `crates/phoenix-ide/src/runtime/executor.rs` ToolContext construction; `conversation_cwd.rs` |
| Approval Git operations and durable settlement | `runtime/executor.rs::{execute_approve_task, approve_follow_up_in_existing_scope, persist_fresh_approved_task_artifact_blocking}`; `crates/phoenix-db/src/lib.rs::persist_approved_task_authority_inner` |
| Separate-environment approval artifact transfer | `crates/phoenix-core/src/task_handoff.rs::ApprovedTaskSnapshot`; `runtime.rs::create_and_start_task_handoff`; `creation_worker.rs::materialize_approved_task_snapshot` |
| Same-scope context continuation (default-on automatic continuation, manual, Coordinator/federated) | `crates/phoenix-core/src/domain/product_conversation.rs::AutoContinueOnContextExhaustion`; `runtime/executor.rs::request_continuation`; `crates/phoenix-db/src/lib.rs::{commit_continuation_tx, continue_conversation_tx}`; `continuation_service/manual.rs`; `continuation_service/native.rs::continue_from_federated_coordinator` |
| Ordinary child cwd overrides, two-phase native spawn, and restart recovery | `crates/phoenix-core/src/domain/sm_state.rs::SubAgentTask`; `runtime/executor.rs::{start_selected_spawn_agents_tool, start_spawn_agents_tool_from_selection}`; `runtime/executor/native_spawn.rs::NativeSpawnHandoff`; `runtime/native_spawn.rs::{NativeSpawnControl, close_native_spawn_batch}`; `runtime.rs::admit_sub_agent_batch`; `crates/phoenix-db/src/sub_agent_lifecycle.rs::admit_sub_agent_batch_atomically`; `crates/phoenix-db/src/lib.rs::recover_sub_agent_terminal_acknowledgement` |
| One checkout selected by Git consumers | `crates/phoenix-ide/src/api/git_handlers.rs::{get_conversation_git_status, get_conversation_diff, get_active_pr_diff}`; `runtime/pr_status_poll.rs::collect_targets` |
| Live re-runnable Close, worktree preservation, and read-only Disk inventory | `runtime/close_simple.rs::close_worktrees`; `runtime/close_simple/inspect.rs::inspect_worktree`; `runtime/close_simple/host.rs::close_product_conversation`; `crates/phoenix-db/src/rerunnable_close.rs::finish_rerunnable_close`; `api/product_conversations.rs::close_for_user`; `coordinator_tools/close_conversation.rs::{CloseConversation, SelfCloseConversation}`; `crates/phoenix-ide/src/lib.rs::reconcile_worktrees_with_terminalized`; `api/deployment.rs::managed_worktrees_disk` |
| Concurrent foreground tool barrier, tool discovery, and deferred tools | `runtime/executor/tool_preparation.rs::begin_tool_preparation`; `runtime/executor/tool_preparation/batch.rs::{OrdinaryBatch, fill_ordinary_batch}`; `crates/phoenix-state-machine/src/transition.rs::complete_ordinary_sibling`; `crates/phoenix-tools/src/tool_search.rs::ToolSearch`; `crates/phoenix-core/src/domain/tool_discovery.rs::ToolDiscoveryMode`; `runtime/executor.rs::deferred_tool_hint` |
| Explicit child environments and owner-bound browser launches | `crates/phoenix-core/src/child_env.rs::child_env`; `crates/phoenix-tools/src/bash/child_env.rs::bash_child_env`; `crates/phoenix-mcp/src/stdio.rs::server_command`; `crates/phoenix-browser/src/process_group.rs::enter_chrome_exec`; `crates/phoenix-browser/src/owner_guard.rs::spawn_from_shim`; `crates/phoenix-browser/src/launch_records.rs::LaunchRecords`; `crates/phoenix-browser/src/session.rs::{BrowserSessionManager, start_reclaiming_abandoned_launches, shutdown_all}` |
| Model registry, user TOML models, and provider transports | `crates/phoenix-llm/src/registry.rs::ModelRegistry`; `crates/phoenix-llm/src/model_config.rs::load_external_models`; `crates/phoenix-llm/src/models.rs::ModelBackend`; `crates/phoenix-llm/src/service.rs::{LlmServiceImpl, tool_discovery_mode}`; `crates/phoenix-llm/src/openai.rs::{complete_streaming, complete_streaming_chat}`; `crates/phoenix-llm/src/anthropic.rs::complete_streaming` |
| Dormant repository Foundation versus live legacy authority | `specs/git-repository/executive.md`; ordinary product publication tests in `crates/phoenix-db/src/product_creation.rs` |

The authoritative behavior specs remain under `specs/`, including `conversation-creation`, `bedrock`, `subagents`, and `work-lifecycle`. If code and a normative spec disagree, report the disagreement; do not hide it by drawing the proposed behavior as implemented.

## Build and maintenance

The build-only dependency `@terrastruct/d2` is exactly pinned in `ui/package.json` and the pnpm lockfile. Its WASM compiler runs in short-lived Node subprocesses through `ui/scripts/renderD2.mjs`. No system D2 executable, network renderer, or application runtime compiler is needed after dependency installation.

`ui/scripts/architectureDocs.ts` is a Vite plugin. Normal `./dev.py up` development and UI builds render both sources. It emits the page, SVGs, exact D2 source bytes, and these evidence notes under content-hashed `/assets/architecture-*` URLs. About imports the generated page URL. The existing static-assets handler can therefore use immutable caching safely; changes create new URLs. A source read/render error fails the build rather than falling back to old output.

Run `./dev.py check --lanes tsc,ui-lint,vitest,pkglock` for UI checks, including renderer tests, and `pnpm --dir ui build` for the normal UI build. For a quick isolated rendering diagnostic from the repository root:

```sh
node ui/scripts/renderD2.mjs < docs/architecture/physical.d2 > /tmp/phoenix-physical.svg
node ui/scripts/renderD2.mjs < docs/architecture/runtime.d2 > /tmp/phoenix-runtime.svg
```

Whenever implementation boundaries in this slice change, update D2 and evidence notes in the same change, render, and visually inspect the result. Generation verifies source/output correspondence; it does not automatically detect semantic drift against Rust or specifications. Keep evidence notes current, and keep a future/target diagram explicitly separate if one is added after review.
