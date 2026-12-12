Part of 04007. Renderer for `browser_profile`, whose actions (run_scenario, throttle, trace_start/stop, heap_snapshot, reset) return structured `display_data` (crates/phoenix-tools/src/browser/profile.rs). Show the action and its key figures as the web does; fall back to the shared browser card for an action it does not know.

## Resolution (2026-12-12)

`browser_profile` results show each action's figures in the words the web's `buildBrowserProfileVisibleText` uses (`ProfileSummary`, `ProfileResultCard`), read from its `display_data`:
- **run_scenario:** outcome, runs and warmup, warnings, the blocked step, and min/max/last per metric. A blocked run is shown even though it is an error.
- **heap_snapshot:** the diff (nodes, self size, detached DOM).
- **metrics:** each metric.
- **cpu_stop and cpu_summary:** sampled time and the top functions by self and total time.
- **trace_stop:** events and long tasks.

The call line is the web's (`profile: scenario (2 steps × 3 runs, 1 warmup)`). An action with no figures of its own (throttle, trace_start, reset) falls back to the shared browser card (42029). Fixture `profile`; `ProfileSummaryTests`.
