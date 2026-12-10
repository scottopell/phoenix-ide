# Restore Slack reaction admission and submission scan progress

Production on v0.13.2-rc.40 observed a valid owner reaction and repeatedly failed before accepting the source. The production Slack MCP connector renders both an isolated reply and its parent-scoped copy as blockquoted text, including a final line such as `> Reactions: trigger (1), other (1)`. The separate reaction lookup confirms the owner and both counts. `ReactionEvidence::message_body` recognizes only the unquoted footer and returns `Source reaction metadata changed; retry verification`. Review the other consumers of the same body representation, including prefix recognition and forwarded-note extraction.

A separate personal submission scan retained a cursor that returns the connector's human-readable provider limit in `pagination_info`: `Page limit reached - more results exist, but no more pages can be fetched. Narrow the query (more specific terms, or in:, from: or date filters) to see them.` The parser produces the generic unrecognized-pagination error. Recovery currently recognizes the separate `page_limit_exceeded` error and keeps retrying the retained cursor in this case. The first page remains readable.

## Acceptance criteria

- Exercise the live-shaped blockquoted exact reply and parent-scoped reply with synthetic IDs and message content. An independently verified owner reaction on an eligible reply creates one request. Keep author, reactor, reaction-count, and exact parent-membership checks. Preserve genuine owner-authored quotes and footer-like body text.
- Exercise owner emoji-prefix recognition and the forwarding-note boundary with the same connector rendering.
- Treat the connector's explicit provider limit as incomplete and surface the real cause. Preserve the baseline, last completed scan, and accepted identities. Verify that a retained ceiling cursor does not indefinitely prevent discovery of newer submissions under the existing poll budget.
- Recheck the relevant reaction and personal-channel flows against the live connector with read-only probes and generalized fixtures. Tests should cover the observed prose envelope in addition to the tool-error envelope.
