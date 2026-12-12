Part of 04007. Renderers for planning tools: `propose_task` (Explore mode: the proposed task's title and body, collapsed) and `skill` invocations (the skill name and arguments; the skill message itself is already rendered). Cover: proposed, rejected or error.

## Resolution (2026-12-12)

- **propose_task:** the call carries only `task_file`. Its result is "Plan submitted for review" or a refusal. The title and body exist only in the approval message that may follow ("Task approved … ## Approved plan: …"), which has nothing that ties it to the call.
  - The card shows the task file.
  - When the name is a taskmd one, it also shows the task's id, priority, status and slug, read from the name.
  - Its result says it went up for review.
  - The approval and rejection messages keep their own rows.
- **skill, external_skill:** the call shows the skill and its arguments. The result shows the loaded text, collapsed past six lines; for an external skill, a note that it is reference content Phoenix does not trust.
- Refusals keep the generic card.
- Fixture `planning`; `PlanningResultTests`.
