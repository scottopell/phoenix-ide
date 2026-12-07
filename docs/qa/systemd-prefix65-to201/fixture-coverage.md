# Expanded authentic schema-65 fixture coverage

`rehearse.py` still builds the starting database with the published v0.12.0
binary (commit `1055d42c5c28e146676c789e6ddc8fb6486ecba9`) and checks the
complete ordered migration ledger against the v0.13.2-rc.38 target
(`0518de34141f3e7184c96f896b36eca8670a3eab`). `fixture65.py` adds valid rows
only after that historical binary has created schema 65; it does not synthesize
a schema by truncating the current database or seed tables introduced after 65.

The authentic full-chain run now asserts:

- Three chronologically ordered user, agent, and tool messages retain their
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

`fixture65_close.py` adds one admitted pending schema65 close obligation with captured root/member/scope relationships under enabled constraints. It asserts removal of the populated obligation/member/scope tables by196 while retaining the conversation and work scope. It does **not** populate retirement resources, sealed inventories or repair/inspection proofs, or establish leftover logging. Those remain a material lifecycle-coverage gap.

`fixture65_failure.py` adds a separately isolated, intentionally malformed pending review that sorts after the valid review. Two actual candidate attempts must fail decoding it at68;66/67 remain committed, while both review states/messages remain unchanged and68's settlement schema remains absent. This tests custom68 transaction rollback after earlier review work, not whole-startup rollback or operational recovery.

The message fixtures use historical `StoredUserContent` objects, the `agent` message discriminator with content-block vectors, and typed tool-result objects with matching call IDs. SQL-admissible but application-unreadable block arrays for user/tool messages are not accepted as authenticity evidence.

Post65-only features such as execution routes and sub-agent runs require separately labelled intermediate fixtures; these are not claimed as seeded historical65 data. Exact Linux assets run through the existing hosted PR job with an uploaded source-hashed receipt. That ordinary runner success does not prove no-AVX compatibility: rc38 is a hard no-go on the reported J4125 due to confirmed SQLite AVX. Neither macOS nor Linux fixture results qualify real systemd, reboot fences or operational recovery. See `cpu-compatibility-audit.md` for the separate compatible-candidate gate.
