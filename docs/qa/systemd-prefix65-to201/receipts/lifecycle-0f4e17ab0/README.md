# Six-case test-only systemd lifecycle receipts

[Hosted run 47864590390](https://github.com/scottopell/phoenix-ide/actions/runs/47864590390), job 146787370751, completed successfully at controller `0f4e17ab04fd783fc092334ab8c29dc06c8dff7b`. Artifact: `systemd-prefix65-lifecycle-0f4e17ab04fd783fc092334ab8c29dc06c8dff7b`. Downloaded and independently inspected on 2026-12-07. All 61 original inventory entries passed SHA256 verification before and after retention. This README is an added explanation, outside the unchanged original inventory. Raw console/log bytes are intentionally unedited.

```sh
shasum -a256 -c receipts.sha256
```

Exact Git object hashes match each report:

- Helper: `72d97880309b985fcf425d654077d8e92889780753e4ab4d214badfe9b36dcc7`.
- Guest harness: `00aa83e1bfea7217302f860ad58d7d85abb786761b6d28804fa76bf49bb4e280`.
- Frozen application source: `2da55e5c055614903922e43ead6c277839c1de60`, payload `8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704`, from run 47840947541. Its rc.38 version text does not make it the published rc.38 release. Private helper-module identity rebinding is TEST INPUT ONLY; production admission is unchanged.

## Observed outcomes

| Case | Helper result | Initial → recovery boot ID |
|---|---|---|
| cutover | committed | `220fa36a-393d-4fae-ad6b-e95cddf1a5e6` (no reboot) |
| premarker | activation_failed_rolled_back | `bfa8ace5-3830-4370-907f-bead37b96cdb` → `386642f4-7601-4798-b074-e000b8770f36` |
| postmarker | committed | `b1002ca0-a8ff-4b41-825b-81720306b2ae` → `d24bae11-7615-43c9-93b5-ae37b8c63edf` |
| postmarker-helper-tamper | current_forward_failed | `d027d3d7-3bf0-47e7-909b-7a30c6758c50` → `4a69fa3a-3ef2-4102-982e-e202d2aeca74` |
| postmarker-config-tamper | current_forward_failed | `0db1aec6-e610-4bea-9baa-a451009cf1e7` → `004623e9-c374-4706-b861-2900096ca6bc` |
| postmarker-lsof-unavailable | current_forward_failed | `6bfe1fdb-6bd2-4c0b-9afb-885d2b261ac6` → `e6f9187d-1da8-46fb-868f-96e5d6dbaa7c` |

All six outer reports have `phase=passed`. Serial output corroborates actual orderly reboots, not abrupt power loss. Cutover/postmarker report the exact 198-entry ledger through201, integrity `ok`, no FK violations and selected synthetic semantic checks. Premarker preserves the stopped schema65 digest/ledger across reboot, then restores healthy predecessor operation; resumed-server writes are not a final byte-equality assertion.

Each fault is injected **after** completed-target reboot and intact-fence verification, immediately before direct in-process recovery with the trusted imported helper. Diagnostics are respectively `controller helper checksum mismatch`, `protected installed configuration drift`, and `required lsof executable is unavailable`. The lsof fault removes executable permission (0755→0644), not its bytes. Every baseline field equals its post-refusal value: active claim, DB digest/full ledger, marker, all five backup/rehearsal proof hashes, candidate/deployed identity and both inhibit hashes/modes. Units stay stopped, MainPID0, effective configuration remains fenced, and the fault remains unrepaired. No additional call through `run_current_migration` is observed during recovery.

## Limits

The inventory authenticates retained receipt bytes, not absent guest databases/proof files or original payloads. Their reported hashes are run observations, not independently rehashable originals here. Normal successful cases may have terminal claim cleanup assisted by the harness. Fault cases retain their exact claims without that assistance. This is not fresh-process retained-helper CLI execution, automatic boot-time recovery, partial-prefix failure/replay, traffic-triggered socket activation, power-loss qualification, production admission, or arbitrary customer-data coverage. Published rc.38 remains incompatible with J4125. A trusted replacement and the remaining acceptance matrix are still required.
