# Consolidate the three sub-agent summary renderers

Three hand-copied functions render sub-agent outcomes as text for the parent LLM:

- `render_sub_agent_summary` in `crates/phoenix-ide/src/runtime/executor.rs` (live fan-in)
- `build_sub_agent_fan_in` in `crates/phoenix-db/src/lib.rs` (fan-in rebuilt after restart)
- `render_continued_child_result` in `crates/phoenix-core/src/domain/sub_agent_result.rs` (`continue_subagent`)

They already disagree: the executor prints Task/Child/Run/outcome while the db copy prints Task/outcome/Child/Run, and the executor prints `r.agent_id` for both `Child:` and `Run:` instead of the child conversation id. Only the failure line is shared (`render_sub_agent_failure`).

Do: move one renderer into `phoenix-core` and use it from all three call sites, print the real child id, and pin the exact text with tests (success, failure, budget exhausted, timeout, implicit completion). Check whether the line order change affects any persisted-summary comparison or materialization test.
