# Expanded authentic schema-65 fixture coverage

`rehearse.py` still builds the starting database with the published v0.12.0
binary (commit `1055d42c5c28e146676c789e6ddc8fb6486ecba9`) and checks the
complete ordered migration ledger against the v0.13.2-rc.38 target
(`0518de34141f3e7184c96f896b36eca8670a3eab`). `fixture65.py` adds valid rows
only after that historical binary has created schema 65; it does not synthesize
a schema by truncating the current database or seed tables introduced after 65.

The authentic full-chain run now asserts:

- Three chronologically ordered user, assistant, and tool messages retain their
  IDs, types, content, and sequence numbers.
- Four rows in the historical `fork_proposals` table cover pending, spawned,
  promoted, and dismissed states. Migration 197 must dismiss only pending and
  assign its resolution timestamp. Existing non-pending statuses, fork or
  refinement references, and exact pre-existing resolution timestamps must
  remain unchanged.
- A schema-valid pending commission-review approval carries the historical
  approval state, typed request/scope payload, and matching assistant tool call.
  Migration 68 must reset that conversation to idle, append the correctly
  identified assistant/tool settlement messages at the right sequence numbers,
  emit an error result linked to the original tool call, and persist the
  `retired_tool_call` recovery-settlement row.
- Migration 69 runs against that authentic migration-68-produced tail and must
  leave the single settlement intact (no duplicate or loss). A pre-existing
  post-retirement tail was deliberately not fabricated into schema 65: it
  cannot arise before migration 68 creates the retired capability result.
- The existing conversation/title/work-scope assertions remain; complete
  target ledger, SQLite integrity, and foreign-key checks remain required.

Run on macOS arm64 with authenticated `gh`:

```sh
PHOENIX_PREFIX65_EVIDENCE=/tmp/prefix65-expanded-evidence.json \
  uv run --script docs/qa/systemd-prefix65-to201/rehearse.py
```

The output option prevents this run from replacing tracked `evidence.json`.
A successful execution was recorded on macOS arm64, with the expanded
assertions, complete target ledger, `integrity_check=ok`, and
`foreign_key_check=ok`.

## Boundaries and residuals

These fixtures do not manufacture commission-review or close-attempt records:
the retired commission-review behavior and schema-64 close records need
separate construction based on their precise legal row contracts. Nor do they
exercise post-65 tables such as sub-agent execution routes or later close
resource structures. Those require separately labelled authentic intermediate
fixtures and must not be represented as schema-65 seed data. The Linux x86_64
asset remains outside this execution; this work does not qualify Linux/systemd
runtime behavior or operational recovery.
