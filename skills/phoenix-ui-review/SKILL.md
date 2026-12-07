---
name: phoenix-ui-review
description: Run a broad adversarial visual and usability review of rendered Phoenix UI. Use for UI polish sweeps, screen-by-screen critiques, or visual acceptance. Fix and verify clear defects, ask the user about consequential design choices, and deliver the verified changes when authorized.
---

# Phoenix UI Review

Review what the user actually sees and does. Ask whether each region looks deliberate, earns its space, and helps the user understand or act. The user should spend their time on consequential design choices. The reviewer owns discovery, evidence, scoped repairs, and verification.

## Map the review

- Default to a broad sweep of Phoenix's web and native iOS UI. Honor named surfaces, devices, workflows, budgets, and review-only requests. Read [Phoenix capture paths](references/phoenix-capture.md) for the starting inventory and fixture entry points.
- Create a Markdown report and evidence directory in the requested location or a fresh local artifact directory outside the tracked tree. Record the build or revision, target, scope, and budget if supplied. Reuse a prior report's inventory, known issues, and explicit design decisions when available. Confirm their applicability to the target. When reviewing a candidate against an earlier build, capture equivalent states on both builds before calling a difference a regression.
- Build a coverage table from the app's navigation, real workflows, and fixture or route inventory. A row names a surface, meaningful UI state, and relevant device or presentation variant. Include the app shell, major views, overlays and menus, and the distinct regions inside them. Cover shared components in context and sample their materially different uses.
- Capture the normal populated experience for each surface. Sample edge states where layout, meaning, or actions change, such as empty, loading, failure, pending, long content, dense data, narrow width, keyboard up, and large text. Include theme variants where supported and relevant. Traverse primary workflows to catch problems that appear only when a panel opens, content arrives, or focus moves.
- For forms, dialogs, and other surfaces with a primary action, inspect both the initial state and the state where the action is available in each supported theme. Stage a valid change where needed. One representative viewport per theme is enough for this check unless a responsive variant changes the presentation.
- Cover the full inventory before spending the remaining budget on deeper exploration of one area. Keep the table current with reviewed, blocked, and deferred rows, including evidence or the reason. Resume from it after interruption. Coverage is complete when the planned rows are accounted for and accessible in-scope rows have been inspected within any supplied budget.

## Challenge the presentation

View rendered captures at readable scale. Inspect the whole screen for composition, then each distinct region in context. Use interaction, geometry, accessibility inspection, or source tracing where those can confirm a specific observation.

- **Hierarchy and visual quality.** What draws the eye first, and does that match the user's current task? Inspect alignment, type scale and weight, contrast, icon consistency, border weight, and competing emphasis. When contrast is questionable, compare the rendered foreground with the background actually visible behind it. Compare sibling surfaces and decide which inconsistencies are visible enough to matter.
- **Space and fit.** Check alignment between neighboring regions, gutters, margins, padding, scroll boundaries, low-information gaps, crowding, clipping, wrapping, overflow, and truncation. Ask what the whitespace does for grouping or reading comfort, and what useful content or action would gain room if it changed.
- **Usefulness and comprehension.** Ask what each region lets the user understand or do. Look for redundant chrome, ambiguous labels and icon-only actions, buried primary controls, unclear status, and weak empty or error states. Exercise keyboard or touch behavior where the affordance or usability claim depends on it.
- **Strain.** Try realistic long paths and titles, low and high item counts, and meaningful viewport or device boundaries. Compare settled and transitional states where content or controls move. Check that important information stays recoverable when summarized or truncated.

Try to disprove each candidate before acting on it. Reproduce it, compare a nearby variant or established pattern, and consider the strongest reason the current design might be intentional. Check whether the problem belongs to the product, the fixture, or the capture conditions. Keep aesthetically weak presentation in scope and articulate the visible effect, such as a heavy divider making related controls look disconnected. Drop unsupported taste claims. Write recurring symptoms once with links to representative cases.

## Repair and verify

- **Clear defect.** Fix locally when the expected result follows from the existing design or behavior, the scope is bounded, and the fix keeps semantics intact. Examples include a clipped required action, accidental double borders, or inconsistent spacing between equivalent controls. Capture the original first. Prefer a shared fix when the renderings share an owner, and check every materially affected usage. Follow repository implementation and validation guidance.
- **Design choice.** Ask the user during the run when credible options trade off density, visual direction, information hierarchy, workflow, or platform conventions. Use the interactive question tool when available. Give concrete options, a recommendation, visible evidence, and what each option costs. Use side-by-side crops or local mockups where they make the decision faster. Continue independent work while decisions are pending. Record the user's decisions and apply and verify approved choices before delivery.
- **Review only.** When requested, or when reviewing captures or a target without editable source, gather the same evidence and describe bounded repairs with acceptance criteria. Leave implementation to a run with an editable target. Use disposable test data for interactions and keep review artifacts local unless the user authorizes sharing.

For each repair, state an observable acceptance criterion. Recreate the original state on the changed build, inspect paired before and after captures using equivalent data and device settings, and check adjacent widths, states, or uses that could regress. Exercise the real interaction when the issue depends on scrolling, focus, timing, or state transitions. A screenshot can support a layout claim and an interaction check can support a behavior claim. Record any acceptance that still depends on a specific device or a live environment.

## Deliver

Keep the report and coverage table current so another reviewer can resume without rediscovering the UI. Give each finding a stable ID, impact, location and state, reproduction conditions, evidence, and a testable acceptance criterion. Link the repair and verification where applicable. Add a clip or step sequence when timing or interaction matters.

- A review-only run delivers the report and evidence. A full iteration delivers the verified repairs and applied design decisions.
- When the user authorizes a pull request, open it with the verified changes and a concise summary of the acceptance evidence. When asked to land it, follow repository merge rules, monitor required checks, address failures in scope, and verify that the PR merged into the requested branch.
- In the final response, give the verified delivery state, link the evidence and any PR, and identify meaningful coverage gaps or remaining decisions.

Example invocations in Phoenix

- `/phoenix-ui-review Run a full web iteration. Ask me about design tradeoffs, then open a PR and land it.`
- `/phoenix-ui-review Review the native iOS conversation list, transcript, and composer. Review only.`
