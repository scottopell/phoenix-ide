# Complete iOS vNext tool-output rendering

## Outcome

Give every current Phoenix tool invocation and result an intentional, legible native presentation.

## Dependencies

Unblocked now that message annotations (42005) are done: this is audit Phase 3 work, and both edit the message views. The `patch` renderer comes first. The fixture harness is done, and renderers do not depend on the migration.

## Scope

Inventory the shipped tool registry and wire payloads, group tools by renderer family, and create numbered leaf tasks such as `ios-tool-010-...`. Each leaf task owns one narrow renderer or shared family, representative lifecycle/error cases, and focused fixture/test evidence.

Preserve a conspicuous generic fallback for genuinely unknown future tools; do not use it to hide known unimplemented tools.

## Acceptance

- Every shipped tool is cataloged as specialized, intentionally shared, or explicitly queued.
- Pending, running, completed, failed, malformed, empty, long, and unknown cases remain visible.
- Invocation/result pairing and typed payload distinctions are preserved.
- Agents can take the next ready numbered tasks without reopening renderer-wide design.

## Out of scope

Grounding/file browsing and prose-reader interactions.

## Catalog

Leaf tasks 42025 to 42037 (ios-tool-010 to 130) catalog every shipped tool by renderer family; 42037 (patch) comes first.
