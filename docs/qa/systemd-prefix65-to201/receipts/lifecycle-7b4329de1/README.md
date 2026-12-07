# Independent hosted lifecycle receipt — 7b4329de1

Offline review of hosted run [47900857512](https://github.com/scottopell/phoenix-ide/actions/runs/47900857512), exact controller **7b4329de18bc24f3c6e7ae85be500b5681adb7b9**. Reviewed Git objects and supplied download independently; prior review supplied structure only. No production access, VM rerun, build, commit, or release admission.

## Preservation

All **82 downloaded files** copied byte-identically from `/tmp/lifecycle-7b4329`, retaining relative layout. Original `lifecycle-evidence/receipts.sha256` remains unchanged: **79 inventoried files + inventory**, plus two supplemental downloaded JSON files. `downloaded-files.sha256` inventories all copied files, including the original inventory and supplements. Source and destination hashes agreed before and after review.

Original inventory SHA-256: `a566658b70c59d776e7ea4b68a8da7b2cf12df1c6cc93a9b9330c4d1c7f7f293`.

## Findings

- **8/8** passed reports exactly match their single terminal report in `evidence.log` and `serial-normalized.log`; all QEMU exits **0**. Evidence normalization matches bytes. `serial.log` is a separate console, not the terminal-report transport.
- Checked helper, guest harness, new socket probe, fixture/validator, registry, and generated bootstrap/export shell hashes against exact controller Git objects. Each payload inventory contains **22 entries** (21 common across cases); each input inventory contains **3 image hashes**. Candidate metadata hash was reconstructed. Candidate manifest's **26 source files** match Git at frozen candidate **2da55e5c055614903922e43ead6c277839c1de60**.
- Cutover, ordinary postmarker recovery, retained-CLI postmarker recovery and migration68 replay committed; premarker rolled back; helper/config/lsof fault cases refused recovery, preserved claim/proof/database/marker/candidate evidence, and stayed stopped without rerunning migrations.
- Migration68 actually failed on the labeled malformed pending-review fixture, leaving exact **67-row prefix** across reboot. Explicit repair deleted only its labeled synthetic conversation/scope and preserved the ledger. Retained helper CLI committed to exact **198-row version/name registry** through 201 (99, 154, 157 absent), with integrity, foreign-key and fixture semantic assertions passing. Source-bound terminal assertions require the CLI itself to remove its claim; harness does not release claims in CLI cases.
- **14/14 traffic boundaries**: **42/42 production-listener connections refused**, **42/42 temporary dependency-trigger connections accepted and sends succeeded**, each followed by a fresh monotonically later failed `ConditionPathExists=!/` evaluation; production service/socket stayed inactive, MainPID 0. Source records successful connection before attempting send and retains independent send outcomes. No send-failure outcome occurred in this run.

## Limits / concrete evidence gaps

Synthetic disposable-QEMU evidence is not production compatibility admission or power-loss testing. The exact two-constant TEST ONLY helper identity rebound was reconstructed, not treated as a published release. Original VM/ISO/binary/database/sidecar/dependency-package objects are absent: inventories and source-bound guest assertions checked, not actual bytes or database queries rerun. Original payload `manifest.json` bytes are absent; parsed fixture-input manifest is preserved in binding JSON, but its exact serialized payload digest is not independently reconstructed. No standalone post-CLI claim filesystem snapshot supplied. Hosted run success/identity is supplied context and recorded metadata; GitHub run API status and original artifact ZIP digest were not independently fetched. See `independent-review.json` for hashes and per-case/boundary facts.

## Parent online verification

After the offline review, the parent fetched GitHub run metadata: run47900857512 completed SUCCESS at exact head7b4329de18bc24f3c6e7ae85be500b5681adb7b9, job146919873859 SUCCESS. The raw API result is retained as `hosted-run-metadata.json`. The artifact API result is retained separately as `hosted-artifact-metadata.json`: artifact16096304609, size507445 bytes, digest `sha256:739c0938d8ea2ce722d03d05149e9dae3848528b6d0f8203869f22604e7589ad`. A fresh original ZIP download independently matched that digest. This supplements, rather than rewrites, the offline review's declared boundary. Both retained checksum inventories were verified again after copying. The original artifact ZIP is a local harness pointer `/tmp/lifecycle-7b4329-original.zip`; its portable content is the retained byte-identical extracted tree.
