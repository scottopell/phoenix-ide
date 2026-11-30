# Maintain the current Phoenix architecture

This is the bounded brief for a future weekly LLM maintenance run. Run it once under review before scheduling. This file does not schedule a job or grant permission to merge changes.

## Goal

Keep the active `physical.d2`, `runtime.d2`, and `evidence.json` accurate, useful, and readable as implementation evolves. `lifecycle.d2` is an unshipped earlier source, not an active maintenance target. The published page and its click-to-evidence cards use these same artifacts. Current-state documentation must reflect the checked-out implementation, not the agreed future design.

## Inputs and authority

1. Read repository guidance and this directory's README, both D2 sources, and evidence JSON.
2. Identify the most recent reviewed change to this directory using Git history. Inspect implementation changes since that point, prioritizing evidence-linked paths and their callers. If no reviewed baseline can be established, report that limitation and inspect the current slice directly; do not invent a checkpoint.
3. `evidence.json` uses stable IDs shared with D2 `link: "#evidence-..."` references. Paths are repository-relative and symbols are literal search anchors, not manually maintained line numbers. The build verifies existence and resolves line links. It does NOT prove semantic accuracy.
4. Implementation anchors support current reality. Tests corroborate only the behavior they actually exercise. Specifications describe required behavior; report disagreements with code instead of treating them as implemented. Existing types or dormant tables alone do not establish a live execution path.

## Procedure

- Select affected claims from changed code and evidence. Follow each relevant path through admission, execution, persistence, and consumption far enough to verify the claim. Keep this bounded to the selected software boundaries (client/API/SSE, admission, durable worker, pure reducer, runtime adapters, models/tools, host engines, terminal/chains and alternate CLI) and the physical ownership model (Project, ProductConversation, WorkScope, directories/worktrees and Close). Do not expand the master map into a complete import graph or reintroduce workflow timelines.
- Check exceptions: ordinary versus older creation, allocated versus unowned cwd, approval versus normal continuation (now defaulting on for new conversations), initial/follow-up versus detached approval, live re-runnable Close (ignored paths block, non-destructive reconciliation and read-only Disk inventory) versus dormant GitRepository Foundation, explicit child environments for Work Bash / stdio MCP, owner-bound browser launches, deferred tool discovery, and the bounded concurrent foreground tool barrier.
- Distinguish pure event/effect decisions from durable turn claims; the interactive terminal from tool Bash/tmux; the viewer browser from automation Chromium/CDP; and conversation SSE from the chain stream. Crate boundaries are not process boundaries. Keep shared-type dependencies visually distinct from runtime exchanges.
- Correct inaccurate nodes/edges/qualifications and stale anchors. Add one clearly useful omission if found. Stable IDs should survive rewording. Prefer precise labels and small layout changes; do not churn styling to manufacture a weekly diff.
- Keep diagram source and evidence synchronized. Cite edges that assert behavior, not only boxes that define types. Every newly introduced evidence link must resolve to a card; every anchor must exist. Record absent corroborating tests honestly.
- Do not mirror current Git HEAD/branch state or query private production data to author a build-static model. No implementation fixes, schema changes, or normative policy changes in this run. Record discovered bugs separately with actionable evidence and return to documentation.
- Use `./dev.py check --lanes tsc,ui-lint,vitest,pkglock` and `pnpm --dir ui build` and focused renderer tests. Open the actual generated page through About, select representative elements/edges, verify version-pinned code links, and visually inspect desktop and narrow-screen screenshots. Distinguish generation correctness from semantic review. Do not claim tests passed merely because their names occur in evidence.

## Output and review

Prepare a reviewable PR only if there is a substantive improvement. Explain:

- What changed in the implementation or what misleading omission was found.
- What changed in the diagram and evidence, with source anchors.
- Which validation ran and its actual results; include rendered visual evidence.
- Remaining uncertainty, code/spec disagreements, and separately recorded issues.

If no update is justified, report a no-op with inspected scope and evidence. No diff is a valid weekly outcome. Do not claim the whole architecture was checked when only a subset was inspected.

Never auto-merge. For the initial milestone in this conversation, do not commit or open a PR until the user reviews the current diagram; mapping the target design and committing are joint subsequent steps.

## Scheduling boundary

A later weekly trigger may invoke this brief against the repository and request review. Scheduling, credentials, and PR automation are deliberately outside this document. Establish those only after the first dry run is reviewed; no architecture database, semantic-confidence score, or custom indexing service is needed.
