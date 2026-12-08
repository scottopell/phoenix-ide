# Root-owned staging correction — seven lifecycle passes, cutover blocked

**NO-GO. The runtime component did not execute.**

- Controller: `0f7c5f497b7da65fd2b16d9320c5c967e2a1ca93`.
- Run [47996824507](https://github.com/scottopell/phoenix-ide/actions/runs/47996824507), job `147242146565`, attempt 1: **failure**.
- Original artifact `16139399060`, 107247319 bytes; ZIP SHA256 `5ff77aa230a06aa5b1fc28f5a7829c701d25014b58a0889e009f93a082de9125`.

All eight guests passed the earlier input-ownership boundary. The seven non-cutover cases emitted passing terminal reports: `premarker` (`activation_failed_rolled_back`); `postmarker` and `postmarker-cli-recovery` (`committed`); `postmarker-config-tamper`, `postmarker-helper-tamper` and `postmarker-lsof-unavailable` (`current_forward_failed`, the expected refusal); and `migration68-repair-replay` (`committed`). Cutover failed during runtime setup, before component evidence existed. Host summary remains pending/false, not a lifecycle or runtime pass.

The original cutover serial log records `NameError: name 'ExceptionGroup' is not defined`. Ubuntu guest Python 3.10 cannot raise Python 3.11's exception groups, so this masked the original error. A real unmocked local call of `runtime_guest.approved_pins(release-binding.json)` then reproduced `KeyError: 'metadata'`: the harness read a ledger from a build manifest whose shape has no metadata aggregate. The genuine frozen201 ledger is in the retained `candidate-metadata.json`, independently checksum-bound to source `2da55e5c055614903922e43ead6c277839c1de60` and its frozen executable. This is a harness defect, not evidence of a candidate product failure or a runner/admission gate.

The correction binds that actual metadata, stages it in the checked source closure, and preserves original/cleanup errors using a Python-3.10-compatible chained exception. Real-input admission tests and both Python 3.13 and 3.10 focused tests cover the defects. These are not hosted runtime receipts; a corrected controller must still execute.

## Evidence retention

All 84 original `receipts.sha256` entries verify unchanged. `archive-members.json` inventories all 107 ZIP members. Original run/artifact metadata, logs and seven reports are retained. `host-source/source.tar.gz` decompresses byte-for-byte to the original source archive and was checked equal to `git archive 0f7c5f497b7da65fd2b16d9320c5c967e2a1ca93 docs/qa/systemd-prefix65-to201 docs/qa/systemd-prefix65-to202 scripts/systemd_deploy_helper.py`. The original full ZIP remains at `/tmp/rc39-runtime-owner.zip` on the diagnostic host; large pinned executable/nested ZIP members are not duplicated in Git. Hosted artifact retention is finite. `retention.sha256` covers retained files except itself.

The normal CI triggered by this controller is a separate run, not qualification evidence. Historical `f8aa3c735` lifecycle results and frozen201 receipts are not relabelled. Exact-origin replay, runtime authority refusals and in-flight restart settlement remain unqualified. No merge, production/restored-copy admission, live service or Homelab change follows from these results.
