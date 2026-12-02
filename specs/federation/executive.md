# Federation — Executive Status

## Summary

Phoenix has saved-peer enrollment, authenticated peer reads, optional-instance conversation read/resolve support, and optional-instance `send_conversation_message`, `read_goal`, Coordinator `query_database`, Coordinator Goal prepare/apply, native ordinary-conversation create/rename, and Coordinator `read_automatic_continuation`/`set_automatic_continuation` routing through destination-owned admission. Omission and exact `"local"` use local services; the preference tools reject explicit `null` even on read, while other read tools treat it as local. Other strings select an exact saved peer without fallback. Ordinary ProductConversation and ordinary sub-agent query registrations remain local-only; trusted inline Coordinator research receives the saved-peer read selector (ADR-247). Durable remote watches provide destination-owned enrollment, continuation following, accepted-delivery deduplication, restart and bounded-gap recovery, ordered unsubscribe, and revocation-aware closure.

## Requirement status

| Requirement | Status | Current evidence |
|---|---|---|
| REQ-FED-001–003 | Implemented | Shared local/remote selection covers send, read, resolve, Goal read, and Coordinator database query. Tool-level regressions cover authority-specific schemas, local parity, delivery/steering replay and provenance, target and Coordinator restrictions, local paging/message context, Goal waits/history, UUID/name remote routing, and retained remote failure behavior without local fallback. |
| REQ-FED-004–006 | Implemented | Authenticated remote attribution, peer-scoped durable retry identity, destination admission, direct/steering replay, revocation/replacement rechecks, cancellation survival, and database/runtime reconstruction are covered by focused tests. |
| REQ-FED-007 | Implemented | Optional-instance Goal reads preserve stable resolution, version waiting, timeout, result semantics, and malformed-response rejection. |
| REQ-FED-008 | Implemented | Remote message, Goal-read, and watch results preserve stable ProductConversation identity and exact admitted transcript provenance. |
| REQ-FED-009–016 | Implemented | Two-instance and persistence regressions cover destination-owned future-only enrollment, idle and busy admission, Continue-chain following, accepted-delivery deduplication, restart recovery, bounded-gap evidence and replay, ordered online/offline unsubscribe, late-create fencing, source closure, and revocation/replacement races. |
| REQ-FED-017–018 | Defined | Complexity boundaries and non-goals are normative in `requirements.md`. |
| REQ-FED-019 | Implemented | Enrollment and peer-connection writes require a validated `PeerDisplayName`; constructor/JSON and HTTP tests pass for blank names and case/whitespace variants of local, including rejection without replacing credentials or connections. |
| REQ-FED-020 | Implemented; deployment pending | Separate closed remote read/set requests, source Coordinator dispatch gate, authenticated destination transaction, strict preference-only set and response verification passed focused regressions, exact-range review, full repository qualification, and merge-head CI. Production deployment and live cross-host acceptance are not established. No generic settings, trust/enrollment, or combined enable-and-create operation is included. |
| REQ-FED-021–024 | Implemented; deployment pending | Closed authenticated create/options/status and rename/options requests use destination-owned application actions, durable request/operation identities, strict witness-bound responses, status-only reconciliation after ambiguous create outcomes, replay-safe qualified rename receipts, and local/remote tool-output parity. Historical TEXT locator bytes are preserved losslessly; only live-valid tuples receive source-instance authority, while unqualifiable creation and rename provenance remains explicitly historical and untrusted. Exact-head hosted validation covers the protocol, persistence, migration, replay, authority, UI/spec, and end-to-end lanes. Production deployment and live cross-host acceptance are not established. |
| REQ-FED-025 | Implemented; qualification pending | Remote Coordinator Goal prepare/apply includes source-boundary presence-aware selection, typed enrollment and source-tool-call provenance, destination ordinary `ProductConversation` targeting and destination-derived expected version, reference-only federation apply with internal preparation lookup, and one retained enrollment-scoped terminal receipt replayed under current authority gates. Repository qualification, production deployment, and live cross-host acceptance are not established. |
| REQ-FED-026–027 | Implementation in progress; verification pending | Continue specifies local parity for omitted instance, explicit JSON `null`, and exact `"local"`; explicit remote selection resolves one enrolled peer without fallback. A successful `Accepted` dispatch receipt may retain a `Pending` opening with the exact caller/source-derived request key; eventual `Accepted` opening identity is that key or `successor:key`. Source and destination authority, exact boundary/replay, and response-provenance validation require focused and two-instance tests before status can advance; no shipped behavior is asserted. |
| REQ-FED-028 | Implemented; deployment pending | Peer conversation reads redact the peer bearer shape (`remote_read_redacts_peer_bearer_shapes`); peer error and rejection text in tool output is bounded and labelled by `PeerSuppliedText`; remote message attribution marks peer-asserted conversation and transcript identifiers as asserted. |

## Threat model

[`threat-model.md`](threat-model.md) states trust boundaries and residual risks. Federation requires an owner password (REQ-AUTH-010); a peer credential grants the broad operational surface and a compromised peer can obtain its receiver's outbound tokens through agent turns (accepted, ADR-352). Peer sends to the receiver's Coordinator chain or sub-agents are rejected (`peer_sends_to_coordinator_chain_or_sub_agent_are_rejected_for_every_sender_kind`).

## Existing foundations

The list-watch hotfix uses one required closed request with local and remote branches (REQ-FED-009, ADR-257). Local has no cursor or peer field; remote requires an exact saved-peer selector and accepts an omitted/null first-page cursor or a returned subscription UUID. Both schema and typed decoding reject remote-only fields on local requests. Invalid and historical flat calls return valid next-call examples; no legacy-shape fallback is added. Decoder, registered pagination/isolation, production-registry and two-instance regressions cover the native contract; qualification results are recorded in [the hotfix PR](https://github.com/scottopell/phoenix-ide/pull/1088). Live provider acceptance and production activation are not established.

- Saved peer identity, strict TLS trust, bearer authentication, and destination identity verification.
- Shared `InstanceSelector` reserves exact `"local"` before peer lookup without changing saved peers or local-only ordinary tools. Its property test preserves every non-local string as a remote selector; authority-specific query schemas and tool tests preserve null/type validation.
- New enrollment and saved-connection names use `PeerDisplayName`, which reserves local independent of ASCII case and surrounding whitespace. Saved labels are not rewritten by selection.
- Unified local or remote Coordinator database query, stable-reference resolution, and conversation read/pagination.
- Local payload-bound message replay through `message_id`.
- Optional-instance remote message routing with authenticated source attribution, stable and exact destination receipts, durable peer-scoped replay, and no local fallback.
- Native optional-instance ordinary-conversation create and rename with destination-owned options, admission, status reconciliation, durable replay, closed effort-capability metadata, and no local fallback.
- Local and optional-instance Goal reads with stable resolution, version waiting, timeout, typed wait outcomes, exact transcript provenance, and malformed-response rejection.
- Durable Coordinator watches with destination-owned admission, source continuation following, accepted-delivery deduplication, restart and bounded-gap recovery, ordered unsubscribe, and revocation-aware closure.
- Federation event, source-subscription, consumer-state, gap-evidence, and tombstone persistence.

## Verification still required

- Federated Continue requires focused three-way local parity (omitted/null/exact `"local"`), source/destination authority, caller/source-derived payload-bound retry and changed-boundary rejection, lost-ack replay, independent dispatch-receipt/opening-state response validation (`Accepted` receipt with `Pending` opening included), restart and two-instance qualification; no shipped behavior is asserted.
- Production rollout and live cross-host acceptance of the automatic-continuation controls remain unverified. Repository qualification and merge-head CI do not establish deployed behavior.
- Repository qualification, production rollout, and live cross-host acceptance of remote Coordinator Goal prepare/apply remain unverified.
- Production rollout and live cross-host acceptance of native federated conversation create and rename remain unverified. Repository qualification does not establish deployed behavior.
- Operational interoperability still requires compatible deployment on participating hosts; this does not reopen the implemented watch lifecycle.

## Delivery inventory

Local and remote Coordinator Goal tooling and native ordinary-conversation create/rename exist. Goal routing selector presence belongs to Federation, while Goal mutation semantics remain destination-owned. Generic settings beyond the typed automatic-continuation preference, unrelated Goal mutations, remote Bash/process control, and universal idempotency are out of scope rather than unfinished Federation work. Federated Continue remains in progress and unverified, not delivered. Reverse enrollment, live peer changes, and combined enable-and-create are excluded. This inventory reports current delivery state only; it does not add compatibility guarantees.
