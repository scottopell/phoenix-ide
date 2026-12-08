# ADR-366: Federated watch wait events use a per-subscription event profile

- **Status:** Accepted
- **Date:** 2026-12-08
- **Affects:** REQ-FED-009, REQ-FED-029, REQ-FED-030; Allium `RemoteSubscription`, `RemoteEvent`, `ConsumerEvent`, `AppendRemoteEvent`, `CreateRemoteSubscription`

## Context

Local Coordinator watches report entry into question and task-approval waits. Remote watches report only completed, failed, and cancelled terminal facts, so a Coordinator watching a remote worker does not wake when the worker proposes a task or asks a question.

The terminal-fact v1 protocol is closed: request and response types deny unknown fields, outcome and occurrence enums are closed, replay batches must be sequence-contiguous, and an acknowledgement must name the next authorized fact. Peers upgrade independently, so a newer instance must keep delivering terminal facts to, and receiving them from, an instance that predates waits.

## Options considered

1. **Add wait variants to the v1 shapes.** Smallest change. An older watcher cannot decode a replay that contains a wait and retries the same failing batch indefinitely, which stops its terminal-fact delivery as well.
2. **Produce waits for every subscription and filter them out for older watchers.** Keeps v1 decodable, but the filtered stream has sequence holes that v1 contiguity checks and acknowledgement rules reject.
3. **Negotiate per request.** The watcher names the shapes it understands on each replay. The producer then holds events that some requests may not see, which has the same sequence problem as option 2.
4. **Fix an event profile when the subscription is created.** A `terminal_v1` subscription never contains a wait, and v1 endpoints and shapes stay unchanged. A `terminal_and_waits_v2` subscription is served only through separate v2 endpoints with typed shapes. A newer watcher asks for v2 at create and records v1 when the peer's v2 route is absent (HTTP 404 or 405).

## Decision

Choose option 4. A profile fixed per subscription keeps the event stream for every subscription contiguous and decodable by the instance that created it, without per-request filtering. A missing v2 route is the only signal that a peer predates v2; every other failure keeps its existing meaning, so authentication failures still settle revocation and domain failures still fail the create. Falling back to v1 targets the same peer and subscription UUID, so it is a protocol downgrade, not destination fallback.

The v2 body is a typed sum (`Terminal`, `TaskApprovalWait`, `QuestionWait`), and the SQLite schema pairs wait occurrence kinds with wait outcomes, so a wait cannot carry a terminal outcome. A wait event carries only identifiers, never text authored by the destination's agent.

Existing subscriptions remain `terminal_v1`; there is no in-place upgrade. A v1 request for a v2 subscription is rejected rather than served with holes, which covers the unsupported case of a watcher downgraded while holding v2 subscriptions.

## Consequences

- **Positive:** Older and newer peers continue to deliver terminal facts in both directions. Remote Coordinators wake on remote waits with the same occurrence identity as local watches. Waits reuse the existing backlog bounds, gap, authorization, settlement, and unsubscribe machinery.
- **Negative:** Two endpoint families and two wire type families must be maintained. Watches created before both peers support v2 stay terminal-only until unwatched and watched again; this includes a retry identity rebound to v1 after a 404/405 whose v1 create had not yet succeeded when the peer upgraded. Every create to a pre-v2 peer costs one extra round trip.
- **Neutral:** Snapshots still report a waiting conversation as nonterminal. Any later event class needs a new profile. A watcher downgraded while holding v2 subscriptions stays unsupported and requires a database restore under the compatibility contract.

## References

- ADR-257, ADR-261, ADR-352
- `EventProfile`, `SubscriptionEventBody`, `SubscriptionEvent`, `SubscriptionEventReplay`, `SubscriptionEventDelivery`
- `create_saved_peer_subscription`, `v2_route_absent`, `record_wait_entry_tx`
- `specs/federation/requirements.md`, `specs/federation/federation.allium`, `specs/compatibility/requirements.md`
