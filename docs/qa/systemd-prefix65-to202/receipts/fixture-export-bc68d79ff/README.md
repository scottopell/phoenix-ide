# Failed synthetic fixture export — before any guest execution

- Controller: `bc68d79ffd15adff549ce1fe29bb8eb6f88a4721`.
- Registered disposable route: [run 47979818546](https://github.com/scottopell/phoenix-ide/actions/runs/47979818546), attempt 1, failed.
- Artifact: `16132451168`, ZIP SHA256 `da4128c1718b2b595574414538714a251902d70978146d236fe88c4899b72508`.

The registered route admitted the same-revision published202 reusable workflow.
Official RC39 download/identity checks and historical schema65 population
succeeded. Host preparation then refused `source fixture hash disagreement`
**before launching QEMU**. This is not an RC39 CPU, migration or systemd result.

The manifest hashed the main database as
`f1c1d714b195aa1795c50ed2db1795613d868a07340cbf0b1a563384fdfebdcf`;
the downloaded artifact's finalized database hashes as
`dc79d4f2f35fc4e00c033b1b5870d10bac1b7de4373bd8070aec9518e1096e82`.
The exporter retained WAL-backed SQLite connections past the early hash.
Final source close could checkpoint committed pages into the main database.
Commit `f8aa3c73504c44c100f2f82b08ad8ccd1905afc4` exports through SQLite backup,
validates exact ledger/integrity/FKs, switches the exported database to DELETE
journal mode and closes it before hashing. A real local SQLite WAL regression
verifies that committed WAL rows survive export and its hash survives source
close. The full devpy lane passed after this change.

`hosted.log`, `fixture-manifest.json`, `run.json` and `artifacts.json` are retained
original observations. Large binary/database/archive objects are not checked in.
The subsequent qualification is a new source-bound run, not a retry or a relabelled
success for this failed controller. Production remains **NO-GO**.
