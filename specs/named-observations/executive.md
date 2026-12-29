# Named observations: operator setup and connector contract

This is a small opt-in experiment. It adds no UI, background reads, or memory injection. Existing named Coordinators and Ember do not get the tools. The first slice supports one enrolled product per database and bounded per-reference history (32 references, 16 revisions per reference, 16 corrections per revision).

## Set up a separate named assistant

1. Enable a new name in [`/etc/phoenix-ide/coordinators.toml`](../named-coordinators/requirements.md#req-nco-001-opt-in-at-startup-and-retain-identity). Use authenticated `GET /api/coordinators/<name>` to obtain `product_conversation_id` and `writable_transcript_row_id`. Do not enroll an existing assistant's product ID.
2. Verify a compatible reader on a disposable instance, then grant it through [Coordinator extensions](../coordinator-extensions/requirements.md#req-cext-009-explicit-tool-allowlist-for-named-coordinators). For example, `/etc/phoenix-ide/coordinator-extensions.toml`:

   ```toml
   version = 1
   [mcp_servers.archive]
   command = "/path/to/archive-adapter"

   [extensions."11111111-1111-4111-8111-111111111111"]
   mcp_servers = ["archive"]
   mcp_tools = { archive = ["read_observation"] }
   ```

   Place the matching `/etc/phoenix-ide/named-observations.toml` under the trusted system root (owned by root or the Phoenix service account, not group- or world-writable, and readable by the Phoenix process):

   ```toml
   version = 1
   product_id = "11111111-1111-4111-8111-111111111111"
   archive_namespace = "example-archive"
   tool = "archive__read_observation"
   ```

   Use the actual product ID from lookup. Restart the usual installed binary with the normal service controls. The file does not grant the MCP tool, and activation does not prove the reader is ready or implements this response contract. The first enable pins the product, namespace, and tool together. A different reader or dataset needs a fresh trial DB; do not repoint an existing alias under the same namespace. Use a non-native extension reader. No meeting identifiers belong in this file. Invalid or untrusted selection leaves observations off without disabling other tools.
3. With owner authentication, `POST /api/conversations/<writable_transcript_row_id>/chat`, send literal owner chat with a fresh `message_id` and `expansion_policy: "literal_text"`. Ask the assistant to retain a source it has read, then correct it in ordinary language. A later answer can use `memory_list` and `memory_read` and cite both sources. No special phrase or new endpoint is required.

## Minimal read adapter

The reference is the connector's stable `{occurrence_id, artifact_id, turn_id}` triple. The model can discover these IDs through any approved reader tool. The configured observation reader accepts exactly that triple, applies its own archive access rules, and returns exactly one MCP `result.content` block with `type: "text"` and at most 16 KiB of text. Omit `structuredContent`; `isError` is absent or false on success. The `text` is strict JSON (no extra fields), for example:

```json
{"occurrence_id":"occ-1","artifact_id":"doc-1","turn_id":"t-17","revision":"r2","title":"Example checklist","speaker":"Participant A","text":"I can publish the checklist."}
```

Each identity, revision, title, and speaker is at most 256 UTF-8 bytes. IDs and revisions cannot include a slash, whitespace, or control characters; passage text is at most 4 KiB. A revision is opaque and must not be reused for edited material. Changed title, speaker, or text is also a mismatch. Return an MCP error when the passage cannot be verified; do not return cached text as current. Phoenix validates the reference and records the observed revision. The reader does not receive the owner correction or Phoenix turn identifiers. `speaker` is archive attribution, not a verified owner identity. Matching the correct passage and interpreting a correction are model decisions, not attestation.

`memory_observe {reference}` records a verified passage; `memory_list {}` returns labels and handles only; `memory_read {reference}` rechecks a previously observed source; `memory_revise {reference,expected_revision}` rechecks it and uses the active committed owner turn as the correction. `unavailable` and `superseded` return no current claim. Older transcript outputs are historical; they do not become current again without a new successful read.

## Disablement and rollback

Stop the process, remove `named-observations.toml`, and restart the same version to remove just the four tools. Named chat, history, and separately granted connector reads remain; disablement does not erase stored rows. Explicit opt-in initializes the observation tables; no tables are created on an unconfigured startup. Do not assume an older binary protects those tables. Before replacing it with an older binary, stop all users and restore the paired pre-trial backup, or discard a disposable DB, per [REQ-COMP-003](../compatibility/requirements.md#req-comp-003--database-recovery-is-offline-and-feature-scoped).

## Synthetic smoke check

Use a disposable DB and a synthetic reader with one reference. Verify an owner turn has no observation tools before installing the file. Enable the test product, observe and correct that reference, then continue with a generic handoff. On a later direct turn, read from the new head and follow the exact owner citation. Make the reader unavailable, then return a revised witness and verify both cases withhold the view. A different named product and Ember must not have these tools. Remove only the file and verify the trial product still has its original reader grant and history.

## Verification

| Requirement | Evidence |
| --- | --- |
| REQ-NOBS-001 | Isolated normal-runtime opt-in and disablement rehearsal; other named products and Ember are controls. |
| REQ-NOBS-002 | Literal owner receipt, stale turn, exact history and correction replay tests. |
| REQ-NOBS-003 | Strict MCP parser, per-reference revision and withdrawal tests, and a synthetic restart rehearsal. |
| REQ-NOBS-004 | Fresh-head model request and explicit read tests; generic Coordinator SQL denies the new tables. |
