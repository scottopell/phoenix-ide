# ADR-381: Named Coordinators use owner chat and product-bound tools

- **Status:** Accepted
- **Date:** 2026-12-16
- **Affects:** REQ-NCO-001–004, REQ-API-001/004/030/036/037, REQ-AUTH-001/004/005, REQ-BED-020/021, REQ-CEXT-003/006/008/009, REQ-GR-006/012/016–018, REQ-FED-005, REQ-MCP-014

## Context

A trusted external client needs to give a configured Coordinator a small job and reopen the same conversation after continuation. Ember's current-head marker, home, Authority and background delivery represent instance-wide powers, not capabilities every transcript with the Coordinator role should inherit. Extension activation already uses a stable product ID, while chat admission targets an exact transcript row.

## Options considered

1. **Another Global Coordinator, or an ordinary Work conversation.** Both reuse a registry, but grant tools and file or conversation access the job does not need. Cloning the Global runtime would also duplicate singleton home and delivery responsibilities.
2. **A named, tool-only runtime with existing owner chat and product-ID activation.** Reuses chat receipts and extension policy, at the cost of trusting the client as owner and restarting twice for initial activation.
3. **A delegated client credential, name-based extension selector or a send that follows the head.** These make onboarding easier or allow narrower HTTP access, but add an authorization/selection protocol or change the target of an uncertain send. None is needed for a trusted owner client.

## Decision

Use one immutable product binding per name. Keep `coordinator_head` and its uniqueness for Ember alone; named heads come from their own continuation leaves, without a WorkScope. Resolve the distinction from persisted identity before recovery. Preserve Ember's existing product, home, Authority and pending deliveries in place. This limits the chain attachment described in ADR-101 to Ember; it does not replace the home contract.

Keep ADR-377's same-file per-product activation and matching-connection checks. A named runtime gets only explicitly allowlisted MCP tools, never native tools, either skills catalog or ordinary MCP fallback. Restart once to provision and resolve the product ID; add its activation and restart again. Do not add a name selector or reload endpoint.

Use the existing owner Bearer credential over verified TLS and the existing `/chat` admission and receipt meanings. Pin new sends to the supplied writable row at commit, including steering. Reconcile an exact accepted retry on its original row before rejecting a stale head; never follow the head on an uncertain response. Use the product-ID history URL for reopening. ADR-124's exact-receiver preflight still applies.

Keep the instance's single-owner trust model. Named Coordinators have independent prompts, transcripts and MCP grants; the typed history endpoints and model tools retain their caller checks. We considered withholding raw database queries after the first named Coordinator is provisioned, but that would remove ordinary local and cross-instance operational queries. Keep existing read-only SQL authority for trusted local callers and enrolled peer callers, including access to named application rows. Disabling a name stops its execution, not those existing readers. Named Coordinators are not private storage or a tenant boundary.

## Consequences

- **Positive:** The product, tool activation and original transcript evidence stay addressable across continuation without widening Ember's privileges or changing its delivery target.
- **Negative:** The owner credential also reaches Ember and ordinary work. Do not give it to a client that must be barred from those HTTP surfaces; that needs a separate credential design. A valid name is not proof of tool readiness.
- **Neutral:** Chat retry deduplicates admission, not external MCP effects. A later startup snapshot can block further execution without deleting history. This adds no host isolation, live replacement, downgrade, or mixed-version guarantee.

## References

- [Named Coordinators](../named-coordinators/requirements.md), [HTTP API](../api/requirements.md), [Coordinator Extensions](../coordinator-extensions/requirements.md)
- [ADR-101](101_coordinator-instance-owned-nonproject-home.md) (home), [ADR-124](124_public-literal-chat-uses-known-receiver-verification.md) (literal chat), [ADR-331](331_opening-history-does-not-read-all-of-it.md) (bounded history), [ADR-377](377_coordinator-extensions-are-operator-activated-and-source-bound.md) (extensions)
