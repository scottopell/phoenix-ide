# Test-only lifecycle run b4f013e4a — failed overall

Source: [Actions run47851838449](https://github.com/scottopell/phoenix-ide/actions/runs/47851838449), controller `b4f013e4a0b051e6d41fed4f364affe76cbb018d`, frozen PR application `2da55e5c055614903922e43ead6c277839c1de60`. These are synthetic, disposable hosted KVM guests, not production admission or production data. `receipts.sha256` is the original workflow inventory; this explanatory README is not part of that inventory. Every inventoried file was independently checked after download and again after copying here.

- **Cutover not qualified:** the lifecycle guest reached its successful service output on the console but no terminal exported report arrived. QEMU timed out at1200s; normal guest service output is not acceptance. Empty `cutover/evidence.log` is intentionally retained.
- **Pre-marker passed:** actual boot change `ea4be8b0-0f45-47fd-b1f2-85c3655f521e` → `6b1f11fd-6be1-450c-87d3-610354db3a1f`; persistent service/socket start refusals before and after reboot; exact unchanged prefix65 source recovery and predecessor health.
- **Post-marker passed:** actual boot change `b2fac648-234d-4b7f-92ee-93cbf83ce3dd` → `f40823b6-5ad7-4643-b083-1f30fc532aee`; completed target migration followed by persistent-fence reboot and exact-target forward finalization without rerunning the migration function; candidate health and full semantic report.

Independent source-byte comparison matched helper SHA256 `72d97880309b985fcf425d654077d8e92889780753e4ab4d214badfe9b36dcc7` and harness SHA256 `d628b11aabd8ef0fa363f0bb97a88281bef2513e054e9528281f71e212e6de8b` to the named controller commit. Candidate SHA256 remains `8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704`; published rc38 bytes are not this artifact.

The transport source opened the exclusive virtio receipt port in both bootstrap and exporter. The reboot cases avoid overlap after bootstrap dies during reboot; cutover does not. Commit `f76b69b8b1f337acf7d619cf720c4b890ff96cc2` removes bootstrap's second open and adds a sole-owner regression test. This evidence directory does not claim that correction passed a new guest run.

The post-marker case is after **complete migration**, not partial-prefix failure. No traffic-triggered socket activation, retained helper/config/dependency fault injection, power-loss, production admission, or CLI end-to-end run is covered. See the parent QA README for remaining acceptance gates.
