# Current Phoenix architecture

These diagrams describe the implementation in the containing checkout/build. They are descriptive documentation, not normative requirements, live host inventory, or the proposed multi-directory design.

- `runtime.d2` — **Code & runtime**: the master software map. Client/API, durable orchestration, conversation runtime, pure event/effect decisions, storage, models/tools, host engines, delegation, and adjacent terminal/chain paths. It shows selected responsibilities and exchanges, not workflow steps or a complete import graph. A crate is not a separate process. The dashed type-dependency arrow denotes shared code, not runtime traffic.
- `physical.d2` — **Physical**: what runs where. Physical storage/layout, persisted relationships, ownership, and runtime boundaries. Boxes distinguish host filesystem containment from logical SQLite grouping; arrows are explicitly labeled.

`runtime.d2` replaces the shipped lifecycle view. The earlier `lifecycle.d2` source is retained but is not shipped or an active maintenance target.

## Read the current model accurately

Ordinary Git-backed `/new` creates one detached worktree at `<common-anchor>/.phoenix/worktrees/<product-id>`. The anchor is derived from the repository's common Git directory: the parent of a `.git` directory, or the common directory itself otherwise (falling back to the source root when discovery fails). For a linked source checkout this can be elsewhere, not below the selected checkout. The physical diagram illustrates a main-checkout layout. The selected repository's source files are not the execution cwd. The scope environment's cwd and worktree path refer to the allocated worktree. A non-Git selection uses a Direct, unowned cwd instead. The diagram does not imply that every conversation has an allocated filesystem root.

A ProductConversation can have several transcript segments; normal context continuation retains its ProductConversation and WorkScope identities. Multiple scope attachments can occur over a product lifecycle; the physical diagram shows the ordinary attached environment, not a claim of exactly one scope forever.

Legacy `Project` means a repository association, not a named directory composition. Ordinary product creation bypasses it, while older paths still use it. Hidden `GitRepository` tables and their singular nullable scope attachment are dormant. Live Close uses some `foundation`-named helpers; that naming does not make Close dormant.

Initial/follow-up approval still performs Git operations in relevant paths. Detached-approved checkpoints are an exception: they settle approval without the initial branch-promotion path. This is not a guarantee that every approval creates a branch/commit. The separate-environment approval option provisions a new product/scope and copies the reviewed artifact. It is not normal same-scope context continuation.

Ownership during provisioning is recorded through a creation reservation/token and an owner marker in the worktree Git administrative directory. Published scope identity/fingerprint is a separate record. A normal `.git` directory is illustrated; linked source checkouts may use a common Git administrative directory elsewhere. This is schematic physical layout, not a promise that every Git admin path has the literal spelling shown.

Scope ownership does not mean everything is safe to lose. Close inspects identity and loss and coordinates runtime-resource retirement. User-owned Direct cwd is not a managed worktree to delete. Shared-directory members and an outer composed root are proposed future behavior and are deliberately absent here.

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
| Same-scope context continuation | `runtime/executor.rs::request_continuation`; `crates/phoenix-db/src/lib.rs::{commit_continuation_tx, continue_conversation_tx}`; `continuation_service/manual.rs` |
| Ordinary child cwd overrides and permissions | `crates/phoenix-core/src/domain/sm_state.rs::SubAgentTask`; `runtime/executor.rs::handle_spawn_agents_tool`; `runtime.rs::admit_sub_agent_batch`; `crates/phoenix-db/src/sub_agent_lifecycle.rs::admit_sub_agent_batch_atomically` |
| One checkout selected by Git consumers | `crates/phoenix-ide/src/api/git_handlers.rs::{get_conversation_git_status, get_conversation_diff, get_active_pr_diff}`; `runtime/pr_status_poll.rs::collect_targets` |
| Live Close and retirement | `api/lifecycle_handlers.rs::close_product_conversation_with_active_work`; `run_legacy_close_compat`; `runtime/close_retirement.rs` |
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
