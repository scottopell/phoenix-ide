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

`fixture65_close.py` now adds both the admitted pending schema65 obligation and a separate constraint-valid `needs_repair` obligation. The latter has exact root/member/scope captures, an allocated-worktree identity and locator, a real inspection row and its generation/fingerprint aggregate, a sealed inventory, and exact expected/proven resource joins: one residual worktree (`removal_failed`) and one retired browser-session negative control. Assertions verify those seeded relationships before migration, then absence of **all Close relations** after migration196 and preservation of both root conversations and scopes, open/active state, cwd and worktree path. No filesystem resource is created or removed.

The exact target's `open_database_with_migrations` calls `reconcile_worktree_identities` after migrations. The synthetic worktree path deliberately does not exist, so its historical `worktree_id` and `worktree_fingerprint` are asserted NULL, not preserved: filesystem continuity must not be fabricated (REQ-PROJ-028a). The initial identity-preservation assertion failed because it mismatched that contract; correcting the assertion resolved it, with no product bug found. This reconciliation is separate from Close retirement and is not cleanup evidence.

The authentic native macOS arm64 full-chain pass is recorded in `/tmp/prefix65-resources-worker.json` (local harness pointer, not a portable GitHub artifact), SHA-256 `072aa1b323e036b5db0e18825782f78ed1571fc3a6ea05ee6bc6ce96fc867aff`, created `2026-12-07T14:18:40.283033+00:00`. It reports qualification commit `c383bf5b411a3f3f1c766ce993d3c63361bbcf61`; the receipt's exact fixture-source hashes, rather than that commit alone, bind this expanded coverage:

| Source | SHA-256 |
|---|---|
| `rehearse.py` | `29b740f8e3f95d41b8280a7ffb6bcc62baed88aa0985703df1fb43dd9042a524` |
| `fixture65.py` | `c80820043907977950c36b568109871febbbb53d3550d7e771f2a30b72cd728b` |
| `fixture65_close.py` | `547f6837a0f86e2e188474b37e333448d9f1b85c5a52dc5368bd8cf91dbc9045` |
| `fixture65_failure.py` | `52c04b70aa56e2eb2feac377e909cd34617a6c834fc23ec85859faa1047d7019` |

The receipt also verifies the complete198-entry target ledger, integrity/FK checks and both migration68 failure attempts. Tracked `evidence.json` remains the older minimal receipt. Leftover logging is **not observable** through migrate-only, which installs no tracing subscriber; SQL retirement is proved separately. Quarantine/admin fixtures remain intermediate-schema-only because those tables postdate65, not missing historical65 seeds.

`fixture65_failure.py` adds a separately isolated, intentionally malformed pending review that sorts after the valid review. Two actual candidate attempts must fail decoding it at68;66/67 remain committed, while both review states/messages remain unchanged and68's settlement schema remains absent. This tests custom68 transaction rollback after earlier review work, not whole-startup rollback or operational recovery.

The message fixtures use historical `StoredUserContent` objects, the `agent` message discriminator with content-block vectors, and typed tool-result objects with matching call IDs. SQL-admissible but application-unreadable block arrays for user/tool messages are not accepted as authenticity evidence.

Post65-only features such as execution routes and sub-agent runs require separately labelled intermediate fixtures; these are not claimed as seeded historical65 data. Exact Linux assets run through the existing hosted PR job with an uploaded source-hashed receipt. That ordinary runner success does not prove no-AVX compatibility: rc38 is a hard no-go on the reported J4125 due to confirmed SQLite AVX. Neither macOS nor Linux fixture results qualify real systemd, reboot fences or operational recovery. See `cpu-compatibility-audit.md` for the separate compatible-candidate gate.
