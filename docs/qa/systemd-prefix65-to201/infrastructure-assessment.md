# PR1423 disposable x86_64 systemd infrastructure assessment

**Observed 2026-12-07, 13:05:24–13:06:31 UTC**, on local macOS `MacBookPro18,4`, arm64. Repository HEAD at inspection: `495d0dda7241b7a0864d07a17f64ea1c961453c2`. Read-only assessment except this report. No guest/emulator was started, no image acquired, no credentials used, no production endpoint/data accessed, and no deployment, CI dispatch, privilege/network change, or spending performed. The skill invocation tool was unavailable; repository harnesses were inspected as text, not executed.

## Findings

| Surface | Exact inspection commands | Observation |
|---|---|---|
| Installed binaries | `command -v limactl qemu-system-x86_64 qemu-img diskledger`; `limactl --version`; `qemu-system-x86_64 --version`; `qemu-img --version` | `/opt/local/bin/limactl` **2.0.2**; `/opt/local/bin/qemu-system-x86_64` and `qemu-img` **10.0.2**; `/Users/scottopell/.cargo/bin/diskledger`. Installation paths alone do not attest package authenticity. |
| Host/accelerator | `uname -m`; `sysctl -n hw.model hw.memsize hw.logicalcpu hw.physicalcpu`; `file /opt/local/bin/qemu-system-x86_64 /opt/local/bin/qemu-img`; `qemu-system-x86_64 -accel help` | arm64; 32 GiB RAM; 10 logical / 10 physical CPUs. QEMU executables are native arm64 Mach-O; the **guest target** is x86_64. Accelerator help lists **only `tcg`**. The help command exited without starting a guest. x86_64 here requires software CPU emulation, not native VZ/HVF acceleration. |
| Existing Lima instances | `limactl list --json`; `limactl info` (retained only nonsecret architecture/driver/agent metadata); `ls -ld ~/.lima ~/.lima/* /opt/local/share/lima/lima-guestagent*` | List warned **“No instance found”**, with no instance JSON rows: neither running nor stopped registered guests. Lima home is `~/.lima`, containing only `_config`; its contents were not read. Drivers advertised: qemu, vz, krunkit. Installed guest-agent metadata/file lists **aarch64 only**, not x86_64. Driver advertisement is not proof of a usable x86 guest. |
| Active emulators | `ps -A -o pid,comm \| grep -Ei 'qemu\|lima\|krunkit' \| grep -v grep` | No matches. This plus Lima's empty list establishes no observed local Lima/QEMU runner, not absence of every possible virtualization product or custom Lima home. |
| Local disk | `df -k .` at 13:06:10 UTC; `diskledger size --json ~/.lima .`; `diskledger size --json ~/Library/Caches/lima ~/.lima` | Data volume **97% used**, **32,281,080 KiB available (~30.79 GiB)**; available declined ~13.5 MiB during inspection. Worktree allocated ~5.56 GiB; Lima home 12,288 bytes, cache 40,960 bytes. Shared APFS capacity is not a reservation or a reliable guest-growth guarantee. No `du` used. |
| Memory and CPU | `vm_stat`; `sysctl vm.swapusage`; `memory_pressure -Q`; `uptime`; `ps -A -o pid,pcpu,pmem,comm \| sort -k2 -rn \| head -12` | 16,384-byte pages: 367,500 free (~5.61 GiB), 691,346 occupied by compressor (~10.55 GiB). Swap **6,476.50 MiB used / 8,192 MiB total**. `memory_pressure -Q` reported **55% system-wide memory free** (not equivalent to raw free pages). Load averages **3.93 / 3.58 / 3.28**, with syspolicyd at ~108% CPU in that sample. Capacity is contended; no sustained headroom benchmark was run. |

### Available image provenance: metadata, not runnable image bytes

Inspected only the bounded Lima cache tree with `find ~/Library/Caches/lima -maxdepth 6 -print`, and read its `url`, `time`, `type`, and `sha256.digest` files with:

```sh
for p in "$HOME"/Library/Caches/lima/download/by-url-sha256/*; do
  printf '\n%s\n' "${p##*/}"
  for f in url time type sha256.digest; do
    if test -f "$p/$f"; then printf '%s: ' "$f"; cat "$p/$f"; printf '\n'; fi
  done
done
find ~/Library/Caches/lima -maxdepth 6 -type f -name data -print
```

Three entries existed; **no `data` files or other image payloads** appeared:

- Ubuntu 24.04 `https://cloud-images.ubuntu.com/releases/24.04/release/ubuntu-24.04-server-cloudimg-arm64.img`; recorded time `Sat, 26 Sep 2026 18:31:21 GMT`; no digest file.
- Ubuntu 25.10 `https://cloud-images.ubuntu.com/releases/questing/release-20251031/ubuntu-25.10-server-cloudimg-arm64.img`; recorded time `Fri, 13 Feb 2026 08:57:26 GMT`; no digest file.
- nerdctl 2.2.0 `https://github.com/containerd/nerdctl/releases/download/v2.2.0/nerdctl-full-2.2.0-linux-arm64.tar.gz`; recorded time `Thu, 06 Nov 2025 07:07:50 GMT`; digest `sha256:5398f037ae095d43cf3cb8c30765a24e511e38cafe02977b928a41b26e842ed1`. This is a container-tools archive reference, not a guest OS.

These are historical cache strings, not verified download times, successful downloads, retained bytes, or approval records. No amd64 image was found in this bounded cache inspection; no broad home/image search was made.

`cat /opt/local/share/lima/templates/_images/ubuntu-24.04.yaml` shows a **template reference** to Ubuntu noble `release-20251031/ubuntu-24.04-server-cloudimg-amd64.img`, arch x86_64, digest `sha256:f0a5da9499adaaca6249792df25032430f33f0130eddf39433782b5362057b99`, plus an unpinned moving-release fallback. This does **not** establish cached bytes, current availability, verification, or permission to download. `ls -ld /opt/local/share/qemu/*x86* /opt/local/share/qemu/*edk*` found x86_64 EDK2 firmware files (3,653,632 bytes each); firmware is not a Linux image or boot proof.

## Repository harness and existing runner evidence

Text inspected using `cat tests/integration/lima-systemd.yaml`, `sed -n '1,100p;135,177p;285,370p' tests/integration/systemd_vm_harness.py`, `sed -n '1,85p' docs/qa/systemd-prefix65-to201/rehearse.py`, `cat docs/qa/systemd-prefix65-to201/README.md`, and `sed -n '1,75p' tests/integration/qualify_release_helper.py`. Workflow inspection used `rg -n 'runs-on:|workflow_dispatch|self-hosted|systemd|rehears' .github/workflows/ci.yml .github/workflows/release.yml`, `sed -n '1,55p' .github/workflows/ci.yml`, `sed -n '345,375p' .github/workflows/release.yml`, and `rg -n 'systemd_vm_harness|systemd_transaction_scenario|self-hosted' .github dev.py` (last search: no matches).

- Existing `lima-systemd.yaml`: **VZ/aarch64**, 2 CPUs, 4 GiB RAM, 20 GiB disk; moving Ubuntu 24.04 ARM image URL without digest; `mounts: []`; both containerd modes disabled. This is a disposable harness definition, **not an existing approved x86_64 runner**.
- `systemd_vm_harness.py` requires macOS arm64/Lima, starts a new randomly named VM, performs guest `sudo`/systemd operations and a Lima restart, copies `fixture_runtime.py` and `scripts/systemd_deploy_helper.py`, and deletes the VM unless retained. It has QA names/path/live-port guards. It exercises fixture success/rollback and committed reboot, not the exact published x86_64 prefix65→201 protected route. **Do not run it as an inventory command.**
- `rehearse.py` is macOS arm64-only, downloads authentic releases with `gh`, and runs migration-only fixtures. Existing README/evidence explicitly do not qualify Linux/systemd execution. Previously documented Linux asset digest/ELF observations were **not reverified** in this assessment.
- CI defines disposable GitHub-hosted `ubuntu-latest` jobs; helper qualification matrix is `ubuntu-latest` and `macos-15`, imports/tests the launchd helper without activating a service. Release build matrix distinguishes x86_64 musl on `ubuntu-latest` and aarch64 musl on `ubuntu-24.04-arm`. Build/qualification jobs are not a dedicated rebootable systemd rehearsal. No self-hosted runner declaration or wired Lima systemd harness was found in the searched workflows/dev.py.
- Workflow declarations are evidence of an existing hosted CI arrangement, **not** verification of current runner availability, free budget, current execution architecture/PID1, permission to reboot, or approval for this new destructive rehearsal. No GitHub API, remote host, credentials/configuration, or production access was used. No independently approved disposable Linux x86_64 runner was established from the permitted local evidence.

## Isolation limits, expected cost, and smallest next step

A future local x86_64 QEMU guest would share this host's disk, RAM, CPU, and failure domain. Software TCG boot/migrations can be substantially slower than native execution; existing fixed harness timeouts are unqualified. Guest-root authority is needed for actual service-user setup, persistent service/socket fencing and reboot, and is **not authorized by this assessment**. Empty host mounts reduce filesystem exposure, but do not prove no SSH/agent/environment/port forwarding, guest network egress, or access to host services. Lima's advertised defaults include proxy propagation and a user containerd default; an explicit future configuration must reconcile these rather than inherit them. No port/network/forwarding behavior was tested.

**Planning estimate, not measurement:** one guest with 2 emulated vCPUs, 2–4 GiB guest RAM plus QEMU/Lima overhead, and 12–20 GiB virtual disk; allow several GiB for base/overlay, authentic assets, database copies/backups, logs and retained failure evidence. A 20 GiB virtual disk is not necessarily 20 GiB allocated initially, but can grow toward it; base images and evidence add space outside it. With only ~30.8 GiB currently available and substantial swap already used, do not treat this host as capacity-approved. No execution-time, peak-disk, guest-memory, or reboot-reliability bound has been measured. Do not rebuild the Rust project in the guest merely to qualify published bytes.

**Smallest feasible next step (proposal requiring reconciliation, not execution approval):** ask the coordinator to name/confirm an already-approved disposable **native x86_64 Linux VM with real systemd PID1**, guest-root/reboot authority, no production resources, and an evidence-retention location. Reconcile that runner's architecture, owner, resource budget, image provenance and network/isolation contract before any use. This avoids TCG and new local image acquisition. Existing GitHub CI must not be assumed to provide disruptive reboot authority.

If no such runner exists, reconcile a separately authorized bounded local TCG plan: select a digest-pinned amd64 systemd image and x86 guest-agent strategy (installed Lima agent is ARM-only; raw QEMU is a different harness), agree disk/memory reserves and cleanup/evidence retention, and explicitly approve acquisition/start/guest privileges/network behavior. **There is no currently verified runnable approved x86_64 systemd infrastructure here.** Either path must preserve separate exact application/asset/registry/controller identities and cover the README's pre-marker recovery, post-marker partial failure, persistent service+socket inhibition across reboot, exact-candidate-only recovery, no-rerun finalization, and tamper/dependency refusal. Infrastructure availability alone does not discharge those acceptance gates.

Only this assessment file was written. A concurrent modification to `docs/qa/systemd-prefix65-to201/rehearse.py` appeared during inspection and was left untouched.
