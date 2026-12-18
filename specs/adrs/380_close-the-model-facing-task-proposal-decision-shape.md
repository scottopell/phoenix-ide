# ADR-380: Close the model-facing task proposal decision shape

- **Status:** Accepted
- **Date:** 2026-12-15
- **Affects:** REQ-TAT-003; extends [ADR-373](373_coordinators-review-task-proposals-through-guarded-inspect-and-decide-actions.md)

## Context

A Coordinator on `0.13.2-rc.42` reported that the model was asked for a nonempty `feedback` string even when approving. The tool rejected these calls. The tagged source declares `feedback` as optional and Phoenix's connectors pass the schema through. The reported model-facing shape may differ from the declaration Phoenix sent; the evidence does not locate a change beyond that boundary. Independently, the flat schema admits combinations the runtime rejects.

[OpenAI documents](https://developers.openai.com/api/docs/guides/function-calling#strict-mode) that Responses can normalize a function schema toward strict mode if `strict` is omitted, while Chat Completions defaults to non-strict. That could explain promotion of optional fields on a Responses route, but does not establish what the reported route did. Anthropic strict tool use is opt-in, and Phoenix does not opt this tool in on any of those routes.

## Options considered

1. Clarify the flat schema in prose or make feedback nullable. Either leaves the field visible for actions that cannot use it.
2. Offer separate tools for each action. That avoids a union but adds more tools for the same guarded operation.
3. Put a closed union under the required `decision` property of a regular object root. Each branch lists exactly its own fields.

## Decision

Choose option 3, following the nested-union approach in [ADR-257](257_watch-list-requests-separate-local-and-remote-shapes.md). Use a nested `anyOf` with disjoint `action` values and closed branches. Only `request_changes` declares `feedback`. The schema uses a simple pattern to rule out empty and ASCII-whitespace-only feedback. It describes the cap rather than adding a string-length keyword that some providers' strict modes do not support or that counts characters instead of bytes. The decoder is authoritative for Unicode blankness and the UTF-8 byte count. It preserves valid feedback verbatim.

Keep valid flat inputs at the decoder only, including explicit null feedback meaning no feedback on legacy approve/reject. Mixed inputs fail, including a nested decision with top-level null feedback. Both forms produce the same `DelegatedChoice` before dispatch and share the same receipt. `instance`, guard, authority, human endpoints and peer requests keep their existing semantics.

## Consequences

- Approve and reject expose no feedback slot to fill. Adapters that do not enforce closed objects still get a corrective tool error, not a silent discard or a different action.
- Provider-body fixtures cover Anthropic Messages, Responses, Codex and Chat Completions. They verify Phoenix's declarations and do not establish downstream provider acceptance or model behavior. No generic strict-mode setting changes.
- Transcript summaries read both forms. No peer or stored-data migration is needed.
