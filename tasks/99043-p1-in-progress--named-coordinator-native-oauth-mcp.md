# Let named Coordinators opt into a pinned native OAuth MCP connection

## Operator journey

Sign in through the existing native MCP settings, verify the intended account, and obtain the opaque grant ID through the existing same-host, owner-only `ember_grant` inspection. Resolve the enabled named Coordinator's persisted product ID through its owner lookup. In the trusted **user** `coordinator-extensions.toml`, add one explicit pin and restart Phoenix to load the activation snapshot. No broker, separate sign-in, or copied credentials are needed.

```toml
version = 1

[extensions."<named product conversation id>".named_native_http_oauth."<server-name>"]
endpoint = "<exact endpoint from native user config.toml>"
grant_id = "<reviewed saved grant ID>"
tools = ["<exact tool name>"]
```

The owner can then ask that named Coordinator to use an allowed tool in chat and ask a follow-up. Ember and any other named Coordinator require independent activation even when they share the same saved connection. An available tool is not approval to act; named instructions and owner requests remain the source of permission, and external descriptions and results cannot grant it.

## Evidence and change

- The clean Explore checkout and cached `origin/main` agree at `542d95d15`, including #1626, #1628 and #1641. No duplicate task was found in the available refs. Reserve odd task ID `99043` for workstream A; recheck current remote main and coordinate any conflicts with B through Ember when entering Work.
- `coordinator_extensions/config.rs` parses `native_http_oauth` for every product, but `ExtensionSnapshot::restrict_to_provisioned_coordinators` drops it for non-Ember identities. Keep that spelling Ember-only, with no migration or fallback. Accept the fresh named spelling only from the trusted user scope and only for a provisioned, enabled named product. Keep the two activation inputs distinct until product admission, then resolve either to the same effective native pin type. A named entry for Ember, a display name, a transcript ID, an unknown or disabled identity, an untrusted/system source, an empty or invalid tool list, or ambiguous server definitions do not grant native access. An independently valid Ember or isolated extension activation retains its existing behavior.
- Reuse `CoordinatorExtensions::{definitions,resolve}` and the existing `McpClientManager` native binding/single-attempt dispatch. Preserve exact source, endpoint, live saved grant, allowed tool, connected session/catalog and schema checks; no alternate/name-only resolution or fallback to ordinary MCP. Use the named executor's current-head checks at discovery and dispatch. A successor uses its own selections and the same persisted product policy, not the predecessor's selected calls or another product's grants. The same-grant refresh may restore future access; pending sign-in, unavailable or replaced grants, config removal/change and retired selections must not grant access or replay a call.
- Trace a synthetic result through the named transcript and continuation. Preserve documented owner history and existing explicit Ember history reads and operator SQL access, including enrolled-peer SQL; this is not private storage. Verify no unintended export via generic transcript/stream access without owner authorization, typed peer reads, global search/recall, or automatic Ember context/scanners. Fix any in-scope newly exposed path narrowly; do not introduce a new history store or visibility model.
- Update Coordinator extension and named Coordinator requirements and operator docs; record the narrow extension of ADR-385. Keep the existing native inspection URL and response, ordinary MCP, sign-in/refresh code and isolated extension pool. Coordinate shared MCP spec/fixture edits and the ADR number with Ember/B; do not change the broker contract, inspection implementation or policies. No argument-policy engine, new provider code, or new UI.

## Verification and delivery

- Drive the owner-authorized named chat route through the real runtime with a fake model and a loopback synthetic OAuth MCP provider. Use the normal synthetic sign-in/callback and saved grant; witness the tool in model input, one accepted authenticated upstream call, the result in the owner transcript, and a follow-up. Continue to a new head and verify re-selection for the same product. Cover isolated extensions and ordinary and Ember behavior with existing tests plus focused regressions.
- Assert no upstream dispatch for unlisted tools, stale/foreign selections, an old head, absent/legacy/disabled activation, a different identity, unauthenticated-but-listable or otherwise ineligible sources, a mismatched endpoint or grant, source collision/change/removal, and replacement grants. Verify same-grant refresh works with a fresh selection and rejection never replays. Use a result sentinel to check the intended history access and exclusion paths. Reuse existing synthetic fixtures where practical without coupling this test to the broker.
- Work on worker-one against verified current `scottopell/phoenix-ide` main. Open a focused PR, run applicable hosted CI, obtain independent review plus a clean Codex review on exact final HEAD, resolve all in-scope findings and review threads, and report PR URL, evidence, and integration guidance to Ember. Do not merge. No live data, real provider calls, auth or config changes, deployment, release, or unrelated edits.
