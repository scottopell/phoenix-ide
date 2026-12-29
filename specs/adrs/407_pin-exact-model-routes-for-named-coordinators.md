# ADR-407: Pin Exact Model Routes for Named Coordinators

- **Status:** Accepted
- **Date:** 2026-12-28
- **Affects:** REQ-NCO-001, REQ-NCO-005

## Context

Named provisioning normally starts with the registry default. The owner can change a transcript's stored model and access plan, but a retired model can be replaced when a runtime starts. Some separately configured names must not send work through a substituted model or plan.

## Options considered

- Treat the persisted owner selection alone as exact for all conversations. This changes established replacement behavior for existing identities.
- Choose a new route automatically on drift. This defeats the purpose of selecting a known route.
- Let a named entry opt into an exact pair and require it to match the persisted head before running. Other identities keep their routing and the operator can restore the original route without rewriting history.

## Decision

Use the named entry as the explicit opt-in and the existing saved model/plan as durable evidence. Require an exact registered route at creation, without making startup wait for a remote catalog. Before execution, require the exact registered service and a current matching listing when the plan has one. Preserve the existing model/plan inheritance on continuation. Do not rewrite an existing head or replace an unavailable pin. While pinned, the combined owner model upgrade is disabled; removing the config pin is a deliberate return to ordinary routing.

## Consequences

An unavailable exact route can stop execution while keeping history and accepted-message receipts readable. For an existing name with a different saved selection, opt in only after an intentional owner change under ordinary routing, or configure a separate name. No provider-specific routing, access-program changes, or new migration are required.
