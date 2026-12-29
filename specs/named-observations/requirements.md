# Source-backed observations for named Coordinators

**User need:** Return to an earlier subject with the owner's corrections and their sources, without supplying the previous conversation to the model again.

### REQ-NOBS-001 — Independent opt-in

While owner authentication and exactly one named product's trusted `named-observations.toml` selection are in force, Phoenix shall offer that product four observation tools: `memory_observe`, `memory_list`, `memory_read`, and `memory_revise`. The selection shall include its stable product ID, an archive namespace, and an MCP extension read separately allowlisted for that product. An absent or invalid selection shall not offer these tools or disable existing named tools. It shall not affect Ember, ordinary work, or other named products. Enrollment shall pin the product, namespace and reader together. Removing the selection shall disable the tools without deleting history or moving that pin.
### REQ-NOBS-002 — Committed owner evidence

When one of these tools executes, Phoenix shall bind it to the current named head and the host-selected generation of a materialized literal direct owner turn. Phoenix shall recheck the binding when storing or selecting a view. Only `memory_revise` may attach a correction; it shall retain the exact committed owner text by reference, never a replacement supplied by the model or MCP. The model chooses the reference and interprets the user's words; a valid receipt does not verify that interpretation. Retrying the same correction shall not add another correction or undo a later one.
### REQ-NOBS-003 — Check each reference at reuse

When observing, reading, or revising a reference, Phoenix shall ask the selected reader for the exact occurrence/artifact/turn and validate its bounded response. Without a current valid witness it shall return no view. It shall not report archive attribution as owner authentication. A validated change shall preserve but supersede the old recorded revision. Returning an already superseded revision shall not restore its view. A separate explicit observation of a revision never enrolled may start without a prior correction. Unavailable evidence shall withhold the view without permanently superseding it. One reference's state shall not affect other references.
### REQ-NOBS-004 — Explicit access only

Phoenix shall list own-product labels and references, not claims, and offer no automatic memory injection, discovery, or scheduling. A returned claim shall be supported as of its last verified source revision, not a distributed atomic snapshot. Existing retained transcript results remain historical evidence. New observation tables shall not be exposed through generic Coordinator SQL. This does not redact existing transcript reads or alter their access policy.

See [operator setup and connector contract](executive.md) and [ADR-405](../adrs/405_named-observations-use-owner-turns-and-verified-archive-revisions.md).
