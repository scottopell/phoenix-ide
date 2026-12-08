# RC39 runtime integration attempt — bootstrap refusal

**NO-GO. No lifecycle or runtime pass from this controller.**

- Controller: `fcdc6d5b1357a4374a36a28f18d277866b4db165`.
- Run [47994792185](https://github.com/scottopell/phoenix-ide/actions/runs/47994792185), job `147235439190`, attempt 1: **failure**.
- Original artifact: `16138559680`, 106913110 bytes, ZIP SHA256 `09cb972b9373dc68030041dbf22da2bc5da9f883e2b2e40ddfa368a88d2b13bd`.
- Official candidate/source identity and frozen201/source65 acquisition passed host admission. All eight no-NIC QEMU guests booted and powered off, but none emitted a terminal report or reached runtime qualification.

## Actual failure

Each original `serial.log` records `RuntimeError: unsafe root-owned path: /root/qa-inputs/runtime-source/docs/qa/systemd-prefix65-to202/runtime-plan.json` during recipe hashing, followed by `PHOENIX_EXPORT_FAILURE=bootstrap`. Root's `cp -a` preserved ISO source ownership instead of creating root-owned guest inputs. The existing ownership guard correctly refused the input. Host parsing then reported `missing or duplicate terminal report`; that is downstream, not the root cause. The candidate runtime component did not execute. This is an in-scope harness staging defect, not a runner admission failure or evidence of candidate incompatibility.

The correction uses `cp -R` without ownership preservation, retaining explicit directory/file permissions, hashes and root-ownership guards. Its local staging regression is unprivileged; it checks the exact non-preserving command, actual copy bytes and permissions, not a foreign-UID/root-ISO reproduction. Only a corrected guest execution can establish that boundary.

## Retention and source closure

All 70 original `receipts.sha256` entries verify unchanged relative to this directory. Logs are original bytes, not cleaned or rewritten. `archive-members.json` inventories all 93 original ZIP members (path, size and SHA256). The complete downloaded ZIP remains at `/tmp/rc39-runtime-fcdc.zip` on the diagnostic host; it is not checked into Git. Large fixture executables and nested historical ZIPs are not duplicated here; their exact hashes and original paths remain in the member inventory and fresh artifact metadata. The original artifact has limited hosted retention.

`host-source/source.tar.gz` is a deterministic gzip wrapper of the original source archive. Its decompressed bytes were compared equal to `git archive fcdc6d5b1357a4374a36a28f18d277866b4db165 docs/qa/systemd-prefix65-to201 docs/qa/systemd-prefix65-to202 scripts/systemd_deploy_helper.py`. The original source checksum file and rendered transport are retained alongside it. `retention.sha256` inventories retained files except itself.

Historical controller `f8aa3c735`'s eight lifecycle passes remain separate. Exact-origin replay, runtime foreign/scope/archive refusal and in-flight restart settlement are still absent even if a corrected component passes. No restored production data, live service changes, merge, deployment or Homelab operation is represented here.
