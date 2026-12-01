The mock model's `[[scenario:spawn_agents]]` sends a `model` field on each task. `spawn_agents` rejects unknown fields, so the call fails with "unknown field `model`" and no sub-agent is created. Seen running the mock on a disposable instance; the same lines are in `crates/phoenix-llm/src/mock.rs` on main.

Removing the field created two children, which ran on the mock when the parent did. Also: the mock never calls `submit_result` or `submit_error`, so a submitting sub-agent cannot be seen in development without editing it.
