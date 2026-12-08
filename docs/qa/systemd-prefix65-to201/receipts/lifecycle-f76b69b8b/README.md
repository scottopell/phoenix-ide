# Test-only lifecycle run f76b69b8b — three cases passed

[Actions run47857171390](https://github.com/scottopell/phoenix-ide/actions/runs/47857171390) completed successfully at controller `f76b69b8b1f337acf7d619cf720c4b890ff96cc2`. These are synthetic disposable hosted KVM guests, not production admission or production data. Candidate source is frozen PR source `2da55e5c055614903922e43ead6c277839c1de60`, not controller source or a published replacement. `receipts.sha256` is the original workflow inventory; this explanatory README is not part of it. All inventoried files were independently checksum-verified after download and after copying here.

| Case | Actual boot IDs | Result |
|---|---|---|
| cutover | `e272342c-4d31-4ef1-bccb-68f65e39fbe5` (unchanged) | committed; candidate health; complete198-entry ledger through201; integrityok; FK[]; selected semantics |
| premarker | `e99821fb-a1cd-490e-b8f8-4dc3f8367046` → `bd0f7f75-05e5-4e4f-9b6b-427077bcd681` | unchanged stopped schema65 digest/ledger; persistent service/socket start refusals; recovered predecessor health; `activation_failed_rolled_back` terminal status |
| postmarker | `31f91ae5-f7e8-4782-b444-cb99f14b33ed` → `4b0d2eb9-93ae-4dae-97a6-6712d6db94b3` | completed-migration reboot; persistent fences; forward finalization without calling migration again; candidate health and target semantics |

Each case has exactly one passing exported report, QEMUexit0 and no exporter-failure marker. Candidate SHA256 is `8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704`; published rc38 bytes are not this artifact. Independent comparison to the named controller's Git objects matched helper SHA256 `72d97880309b985fcf425d654077d8e92889780753e4ab4d214badfe9b36dcc7` and harness SHA256 `d628b11aabd8ef0fa363f0bb97a88281bef2513e054e9528281f71e212e6de8b`.

The private imported helper's published-release identity constants are rebound only for TEST INPUT. Consequently nested transaction status retains its existing `source_kind=published_release` encoding; it is not evidence of trusted release provenance. Top-level scope and test-only binding record the actual provenance. Production helper admission is unchanged.

Limits: postmarker is **after complete migration**, not partial-prefix failure. This run does not inject traffic-triggered socket activation, retained-helper/config/dependency faults, power loss, production admission or CLI end-to-end orchestration. Harness caller releases terminal claims just as the CLI caller does; this is not a CLI cleanup test. See the parent QA README for open gates.
