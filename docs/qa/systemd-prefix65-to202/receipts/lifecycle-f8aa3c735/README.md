# Official rc39 disposable lifecycle receipts — partial qualification

**NO-GO for full qualification or production.** Eight lifecycle components passed; the final workflow gate failed because the full successor-runtime journey is not integrated. This is a harness-coverage gap, not runner admission failure.

- Controller: `f8aa3c73504c44c100f2f82b08ad8ccd1905afc4`.
- [Qualification run 47980601645](https://github.com/scottopell/phoenix-ide/actions/runs/47980601645), job `147188714461`, attempt 1; workflow conclusion **failure**.
- Original artifact `16131654519`; downloaded ZIP SHA256 `0526626dfa0fa3d968b3ccc56346b068291f661a3d4379b1f2eb6f7d3bbb63e2`.
- Candidate: official `v0.13.2-rc.39`, source `259791e33667eccdebf741d3d3f7ffdf54b77a09`; executable SHA256 `f1b6f4ad2b19513918c6fcdc5a79bd1746fea7fdce09bf824b4637c36f6107c8`, shared executable/debug BuildID `ecb0ae9149a1c38f94fd7a0a80bbab5dff4bbe7e`. Official provenance and debug checksum are retained separately in `../official-rc39/`.
- [Normal CI 47980609670](https://github.com/scottopell/phoenix-ide/actions/runs/47980609670) completed **success** for this controller; original readback is `ci-run.json`. It does not qualify later changes.

## Retained evidence and closure

The original 86-file `receipts.sha256` inventory verifies unchanged in this directory. Additional files (`hosted.log`, run/artifact metadata, this README and host source closure) are outside that original inventory. `retention.sha256` inventories retained files except itself.

`host-source/source.tar.gz` is a deterministic gzip wrapper around the **original** host source archive, not a regenerated archive. Decompress it before comparing the original `host-source/published202-source.sha256` receipt (which intentionally retains absolute runner paths):

- uncompressed `source.tar`: `f26f280fa4cb1ddeafa003bcec37f2034f460c253dc4ba37b9ae082426da94f4`;
- `transport.sh`: `66bc96adebe7ec2d8f5f1e91b4203a2a5b2a6e36d6ae9d540f1acd35ccbea244`.

An independent read-only audit compared the original ZIP's 96 entries with the extraction, verified 86/86 original receipt checksums and both host-source checksums, and compared all 538 regular archive members byte-for-byte with the exact controller Git tree. The parent separately verified the archive digest and copied inventory. No candidate, guest, or historical receipt was substituted.

## Observations

Each case retains `report.json`, `cpu202.json`, serial/evidence logs and QEMU process status:

1. `cutover`
2. `premarker`
3. `postmarker`
4. `postmarker-helper-tamper`
5. `postmarker-config-tamper`
6. `postmarker-lsof-unavailable`
7. `postmarker-cli-recovery`
8. `migration68-repair-replay`

All eight reports say `phase=passed`, bind the exact official candidate and full 199-entry registry through 202, and include no-AVX CPU/identity evidence. They exercise the unmodified production helper, service/socket fences, cutover/refusals, orderly reboot and retained-claim recovery, plus actual migration68 failure at prefix67 and explicit synthetic-fixture-only repair/replay. The fixed65→128 sibling and frozen201 receipts remain separate and unchanged.

## Limits — do not promote component pass to GO

- `qualification-summary.json` has `full_qualification=false` and `successor_runtime_delivery=false`; the final workflow failure is deliberate.
- Genuine201 runtime fixture construction, official202 reopen/provider continuation to the successor's exact originating call, final assistant consumption, exact-origin retry deduplication and foreign/wrong-scope/archive runtime refusals remain unproved.
- Original postmigration databases and helper proof objects were not exported, so retained reports cannot be independently re-queried with SQL.
- Reboot evidence is orderly reboot, not abrupt power loss. Socket traffic is an isolated temporary activation probe, not installed production socket traffic.
- No restored production copy, on-host admission, Homelab operation, live-service mutation, merge or deployment is represented here.
