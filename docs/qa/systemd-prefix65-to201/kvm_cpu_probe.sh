#!/usr/bin/env bash
# Refuse sourcing before changing shell options or installing functions/traps.
if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then
  echo 'Run this script; do not source it.' >&2
  return 2
fi
set -Eeuo pipefail
umask 077

usage() {
  cat >&2 <<'EOF'
Usage: kvm_cpu_probe.sh INPUT_DIR EVIDENCE_DIR [--image-url URL] [--image-sha256 SHA256]

INPUT_DIR must contain phoenix_ide_old, phoenix_ide_rc38, and schema65.sqlite.
EVIDENCE_DIR must be empty (or absent). Run as the runner user, not root.
The pinned qcow2 cloud image must boot with qemu64 and include cloud-init,
Python 3, systemd, and virtio block drivers; a v3-only guest will not boot.
IMAGE_URL and IMAGE_SHA256 may instead be supplied in the environment.
Optional PHOENIX_BASELINE_CANDIDATE_DIR admits a build_baseline_candidate.sh
artifact directory for migrate-only validation after the expected rc38 SIGILL.
That mode also requires INPUT_DIR/manifest.json from rehearse.py guest export.
PHOENIX_BASELINE_EXPECTED_TIP selects the fixed 201 (default) or 202 source contract.
Only reduced metadata and allowlisted files enter the networkless guest.
This is a destructive-capability guest probe, admitted only on GitHub-hosted
Ubuntu 24 or 26 x86_64 runners with KVM; it never falls back to software emulation.
EOF
  exit 2
}

expected_tip=${PHOENIX_BASELINE_EXPECTED_TIP-201}
case "$expected_tip" in
  201|202) ;;
  *) echo 'PHOENIX_BASELINE_EXPECTED_TIP must be 201 or 202' >&2; exit 2 ;;
esac

[[ $EUID -ne 0 ]] || { echo 'Run as the runner user, not sudo/root.' >&2; exit 2; }
[[ $# -ge 2 ]] || usage
input_dir=$(cd -- "$1" && pwd -P)
evidence_arg=$2
shift 2
image_url=${IMAGE_URL:-}
image_sha256=${IMAGE_SHA256:-}
while (($#)); do
  case "$1" in
    --image-url) (($# >= 2)) || usage; image_url=$2; shift 2 ;;
    --image-sha256) (($# >= 2)) || usage; image_sha256=$2; shift 2 ;;
    *) usage ;;
  esac
done
[[ -n "$image_url" && "$image_url" == https://* ]] || { echo 'IMAGE_URL must be an HTTPS URL' >&2; exit 2; }
[[ "$image_sha256" =~ ^[[:xdigit:]]{64}$ ]] || { echo 'IMAGE_SHA256 must be a 64-character SHA-256 pin' >&2; exit 2; }
image_sha256=${image_sha256,,}

# Admission happens before package installation, download, or guest creation.
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]] || {
  echo 'refusing: requires GITHUB_ACTIONS=true and RUNNER_ENVIRONMENT=github-hosted' >&2; exit 1;
}
[[ -r /etc/os-release ]] || { echo 'refusing: missing runner OS identity' >&2; exit 1; }
# shellcheck disable=SC1091
. /etc/os-release
[[ "${ID:-}" == ubuntu && ( "${VERSION_ID:-}" == 24.* || "${VERSION_ID:-}" == 26.* ) ]] || { echo "refusing: expected Ubuntu 24 or 26, found ${PRETTY_NAME:-unknown}" >&2; exit 1; }
[[ "$(uname -m)" == x86_64 ]] || { echo 'refusing: runner must be x86_64' >&2; exit 1; }
cpus=$(getconf _NPROCESSORS_ONLN)
mem_kib=$(awk '/MemAvailable:/ {print $2}' /proc/meminfo)
free_kib=$(df -Pk "${RUNNER_TEMP:-/tmp}" | awk 'NR==2 {print $4}')
((cpus >= 2 && mem_kib >= 4 * 1024 * 1024 && free_kib >= 10 * 1024 * 1024)) || {
  echo "refusing: insufficient runner capacity (CPUs=$cpus MemAvailableKiB=$mem_kib FreeKiB=$free_kib; need >=2, >=4GiB available, >=10GiB free)" >&2; exit 1;
}
command -v sudo >/dev/null && sudo -n true || { echo 'refusing: noninteractive sudo unavailable' >&2; exit 1; }
[[ -c /dev/kvm ]] || { echo 'refusing: usable /dev/kvm unavailable; no TCG fallback' >&2; exit 1; }
command -v python3 >/dev/null || { echo 'refusing: python3 required to verify KVM API' >&2; exit 1; }
kvm_api=$(sudo -n python3 - <<'PY'
import fcntl, os
fd = os.open('/dev/kvm', os.O_RDWR | os.O_CLOEXEC)
try:
    print(fcntl.ioctl(fd, 0xAE00, 0))  # KVM_GET_API_VERSION
finally:
    os.close(fd)
PY
) || { echo 'refusing: KVM API query failed' >&2; exit 1; }
[[ "$kvm_api" == 12 ]] || { echo "refusing: expected KVM API 12, got $kvm_api" >&2; exit 1; }
for f in phoenix_ide_old phoenix_ide_rc38 schema65.sqlite; do
  [[ -f "$input_dir/$f" && -r "$input_dir/$f" ]] || { echo "missing readable fixture: $input_dir/$f" >&2; exit 2; }
done

# Recheck just before provisioning; only this hosted runner gets these tools.
cpus=$(getconf _NPROCESSORS_ONLN)
mem_kib=$(awk '/MemAvailable:/ {print $2}' /proc/meminfo)
free_kib=$(df -Pk "${RUNNER_TEMP:-/tmp}" | awk 'NR==2 {print $4}')
((cpus >= 2 && mem_kib >= 4 * 1024 * 1024 && free_kib >= 10 * 1024 * 1024)) || { echo 'refusing: hosted runner capacity changed before provisioning' >&2; exit 1; }
sudo -n apt-get update
sudo -n env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends qemu-system-x86 qemu-utils cloud-image-utils genisoimage
for tool in qemu-system-x86_64 qemu-img cloud-localds genisoimage timeout sha256sum curl; do
  command -v "$tool" >/dev/null || { echo "required tool unavailable after apt install: $tool" >&2; exit 1; }
done
# Revalidate the destructive-capability gates after provisioning as well.
cpus=$(getconf _NPROCESSORS_ONLN)
mem_kib=$(awk '/MemAvailable:/ {print $2}' /proc/meminfo)
free_kib=$(df -Pk "${RUNNER_TEMP:-/tmp}" | awk 'NR==2 {print $4}')
((cpus >= 2 && mem_kib >= 4 * 1024 * 1024 && free_kib >= 10 * 1024 * 1024)) || { echo 'refusing: capacity below threshold after package installation' >&2; exit 1; }
sudo -n true || { echo 'refusing: sudo admission lost after package installation' >&2; exit 1; }
kvm_api=$(sudo -n python3 - <<'PY'
import fcntl, os
fd = os.open('/dev/kvm', os.O_RDWR | os.O_CLOEXEC)
try:
    print(fcntl.ioctl(fd, 0xAE00, 0))
finally:
    os.close(fd)
PY
) || { echo 'refusing: KVM API query failed after package installation' >&2; exit 1; }
[[ "$kvm_api" == 12 && -c /dev/kvm ]] || { echo "refusing: KVM API/device unavailable after package installation (API=$kvm_api)" >&2; exit 1; }
accels=$(qemu-system-x86_64 -accel help 2>&1 || true)
grep -Eq '(^|[[:space:]])kvm([[:space:]]|$)' <<<"$accels" || { echo 'refusing: QEMU does not advertise KVM; no TCG fallback' >&2; exit 1; }

# An empty private directory avoids replacing receipts or following log symlinks.
mkdir -p -- "$evidence_arg"
[[ -z "$(find "$evidence_arg" -mindepth 1 -maxdepth 1 -print -quit)" ]] || {
  echo 'Use an empty evidence directory.' >&2; exit 2;
}
evidence_dir=$(cd -- "$evidence_arg" && pwd -P)
chmod 700 "$evidence_dir"
tmp_root=${RUNNER_TEMP:-/tmp}
tmp=$(mktemp -d "$tmp_root/phoenix-kvm-cpu.XXXXXXXX")
chmod 700 "$tmp"
qemu_pid=
root_pid_file="$tmp/qemu-supervisor.pid"
cleanup() {
  # sudo is the unprivileged child; timeout is the root process-group owner.
  if [[ -n "$qemu_pid" ]]; then
    for _ in {1..50}; do
      [[ -s "$root_pid_file" ]] && break
      kill -0 "$qemu_pid" 2>/dev/null || break
      sleep .1
    done
    if [[ -s "$root_pid_file" ]]; then
      read -r root_pid <"$root_pid_file"
      if [[ "$root_pid" =~ ^[0-9]+$ ]] && ((root_pid > 1)); then
        sudo -n kill -TERM -- "-$root_pid" 2>/dev/null ||
          sudo -n kill -TERM -- "$root_pid" 2>/dev/null || true
        for _ in {1..50}; do
          sudo -n kill -0 -- "-$root_pid" 2>/dev/null || break
          sleep .1
        done
        sudo -n kill -KILL -- "-$root_pid" 2>/dev/null || true
      fi
    fi
    wait "$qemu_pid" 2>/dev/null || true
  fi
  if [[ -f "$evidence_dir/kvm-cpu-probe-metadata.txt" ]]; then
    (cd "$evidence_dir" && find . -maxdepth 1 -type f ! -name receipts.sha256 -print0 |
      sort -z | xargs -0 -r sha256sum) >"$evidence_dir/receipts.sha256" || true
  fi
  rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Private scratch only; verify before the bytes can be attached to the guest.
install -m 700 "$input_dir/phoenix_ide_old" "$tmp/phoenix_ide_old"
install -m 700 "$input_dir/phoenix_ide_rc38" "$tmp/phoenix_ide_rc38"
install -m 600 "$input_dir/schema65.sqlite" "$tmp/schema65.sqlite"
# Pins match rehearse.py's x86_64 Linux release assets, not macOS assets.
cat >"$tmp/binaries.sha256" <<'PINS'
91f8fbc78024cae50142b3e9b3a9c7be30e7f700ccc8421e67556c108781293a  phoenix_ide_old
fe72904d95bbf61514070355b450a7b352708a4acd7897a8dea9ab989f8f39fc  phoenix_ide_rc38
PINS
(cd "$tmp" && sha256sum --check binaries.sha256) >"$evidence_dir/binary-pin-check.txt"
(cd "$tmp" && sha256sum phoenix_ide_old phoenix_ide_rc38 schema65.sqlite) >"$tmp/payload.sha256"
candidate_dir=${PHOENIX_BASELINE_CANDIDATE_DIR:-}
candidate_payload=()
if [[ -n "$candidate_dir" ]]; then
  candidate_dir=$(cd -- "$candidate_dir" && pwd -P)
  script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
  python3 "$script_dir/guest_candidate_validate.py" prepare "$candidate_dir" "$input_dir" "$tmp/candidate-metadata.json" --expected-tip "$expected_tip"
  install -m 700 "$candidate_dir/phoenix_ide-x86_64-unknown-linux-musl" "$tmp/phoenix_ide-x86_64-unknown-linux-musl"
  for name in guest_candidate_validate.py fixture65.py fixture65_close.py; do
    install -m 600 "$script_dir/$name" "$tmp/$name"
  done
  candidate_payload=("$tmp/phoenix_ide-x86_64-unknown-linux-musl" "$tmp/candidate-metadata.json"
    "$tmp/guest_candidate_validate.py" "$tmp/fixture65.py" "$tmp/fixture65_close.py")
  (cd "$tmp" && sha256sum phoenix_ide-x86_64-unknown-linux-musl candidate-metadata.json guest_candidate_validate.py fixture65.py fixture65_close.py) >>"$tmp/payload.sha256"
  cp "$candidate_dir/manifest.json" "$evidence_dir/candidate-build-manifest.json"
  cp "$input_dir/manifest.json" "$evidence_dir/guest-input-manifest.json"
  cp "$tmp/candidate-metadata.json" "$evidence_dir/candidate-metadata.json"
fi
cp "$tmp/payload.sha256" "$evidence_dir/payload.sha256"
image="$tmp/ubuntu.img"
curl --fail --location --silent --show-error --max-time 300 --proto-redir '=https' --proto '=https' --tlsv1.2 "$image_url" -o "$image"
printf '%s  %s\n' "$image_sha256" "$image" | sha256sum --check --status || { echo 'Ubuntu image SHA-256 mismatch' >&2; exit 1; }
qemu-img create -f qcow2 -F qcow2 -b "$image" "$tmp/overlay.qcow2" 6G >/dev/null

cat >"$tmp/guest-probe.sh" <<'GUEST'
#!/usr/bin/env bash
set -uo pipefail
exec > >(tee -a /var/log/phoenix-cpu-probe.log /dev/ttyS0) 2>&1
printf '\n===== BEGIN PHOENIX CPU PROBE =====\n'
date -u '+guest_utc=%Y-%m-%dT%H:%M:%SZ'
printf 'pid1='; cat /proc/1/comm
printf 'uname='; uname -a
printf 'cpu_flags='; awk -F: '/^flags/{print $2; exit}' /proc/cpuinfo
if ! grep -q '^systemd$' /proc/1/comm; then echo 'guest_failure=pid1_not_systemd'; exit 90; fi
flags=$(awk -F: '/^flags/{print " " $2 " "; exit}' /proc/cpuinfo)
[[ "$flags" == *" sse2 "* ]] || { echo 'guest_failure=missing_sse2_or_cpu_flags'; exit 91; }
for flag in avx avx2 bmi1 bmi2; do
  if [[ "$flags" == *" $flag "* ]]; then echo "guest_failure=unexpected_cpu_flag:$flag"; exit 91; fi
done
mountpoint -q /mnt || mount -o ro,exec /dev/disk/by-label/PHOENIX_PAYLOAD /mnt || { echo 'guest_failure=payload_mount'; exit 92; }
(cd /mnt && sha256sum --check payload.sha256) || { echo 'guest_failure=payload_hash'; exit 93; }
echo 'PAYLOAD_HASHES=VERIFIED'
mkdir -p /run/phoenix-probe/{home/.config,home/.local/share,data,state,tmp}
cp /mnt/schema65.sqlite /run/phoenix-probe/schema65.sqlite || { echo 'guest_failure=db_copy'; exit 94; }
probe_env=(env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin LANG=C HOME=/run/phoenix-probe/home XDG_CONFIG_HOME=/run/phoenix-probe/home/.config XDG_DATA_HOME=/run/phoenix-probe/home/.local/share PHOENIX_STATE_DIR=/run/phoenix-probe/state PHOENIX_DATA_DIR=/run/phoenix-probe/data PHOENIX_DB_PATH=/run/phoenix-probe/schema65.sqlite PHOENIX_TMP_DIR=/run/phoenix-probe/tmp)
cd /run/phoenix-probe/home || exit 94
ulimit -c 0
for bin in phoenix_ide_old phoenix_ide_rc38; do
  echo "===== $bin --build-identity ====="
  "${probe_env[@]}" "/mnt/$bin" --build-identity >"/run/phoenix-probe/$bin.identity.json"
  result=$?
  cat "/run/phoenix-probe/$bin.identity.json"
  echo "identity_exit=$result"
  ((result == 0)) || { echo "guest_failure=identity_exit:$bin"; exit 95; }
  python3 - "$bin" "/run/phoenix-probe/$bin.identity.json" <<'IDENTITY'
import json, sys
name, path = sys.argv[1:]
expected = {
    "phoenix_ide_old": ("0.12.0", ("1055d42c5c28e146676c789e6ddc8fb6486ecba9", "1055d42c5c28")),
    "phoenix_ide_rc38": ("0.13.2-rc.38", ("0518de34141f3e7184c96f896b36eca8670a3eab",)),
}
version, shas = expected[name]
with open(path) as f:
    identity = json.load(f)
if identity.get("version") != version or identity.get("git_sha") not in shas:
    raise SystemExit("unexpected build identity: " + repr(identity))
print("IDENTITY_VERIFIED=" + name)
IDENTITY
  (( $? == 0 )) || { echo "guest_failure=identity_mismatch:$bin"; exit 96; }
done
echo 'CPU_FLAGS_VERIFIED=no_avx_avx2_bmi1_bmi2'
echo '===== rc38 --migrate-only ====='
"${probe_env[@]}" python3 - <<'MIGRATE'
import signal, subprocess
result = subprocess.run(["/mnt/phoenix_ide_rc38", "--migrate-only"], check=False)
code = result.returncode
print("migration_exit=" + str(128 - code if code < 0 else code), flush=True)
if code == -signal.SIGILL:
    open("/run/phoenix-probe/expected-sigill", "w").close()
    print("migration_signal=SIGILL", flush=True)
    print("EXPECTED_CPU_REPRO=SIGILL_132", flush=True)
elif code == 0:
    print("CPU_REPRO=NOT_OBSERVED", flush=True)
else:
    print("CPU_REPRO=OTHER_EXIT_" + str(code), flush=True)
MIGRATE
if [[ -f /mnt/candidate-metadata.json ]]; then
  [[ -f /run/phoenix-probe/expected-sigill ]] || { echo 'guest_failure=candidate_requires_rc38_sigill'; exit 97; }
  mkdir -p /run/phoenix-candidate/{home/.config,home/.local/share,data,state,tmp}
  cp /mnt/schema65.sqlite /run/phoenix-candidate/schema65.sqlite || { echo 'guest_failure=candidate_db_copy'; exit 97; }
  cd /run/phoenix-candidate/home || exit 97
  echo '===== baseline candidate --migrate-only (fresh schema65 copy) ====='
  env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin LANG=C HOME=/run/phoenix-candidate/home \
    XDG_CONFIG_HOME=/run/phoenix-candidate/home/.config XDG_DATA_HOME=/run/phoenix-candidate/home/.local/share \
    PHOENIX_STATE_DIR=/run/phoenix-candidate/state PHOENIX_DATA_DIR=/run/phoenix-candidate/data \
    PHOENIX_DB_PATH=/run/phoenix-candidate/schema65.sqlite PHOENIX_TMP_DIR=/run/phoenix-candidate/tmp \
    python3 /mnt/guest_candidate_validate.py guest /mnt/candidate-metadata.json /run/phoenix-candidate/schema65.sqlite \
      --report-output /dev/virtio-ports/phoenix.qa || {
      echo 'guest_failure=candidate_validation'; exit 98;
    }
fi
printf '===== END PHOENIX CPU PROBE =====\n'
sync
systemctl poweroff
GUEST
chmod 700 "$tmp/guest-probe.sh"
cat >"$tmp/user-data" <<'CLOUD'
#cloud-config
ssh_pwauth: false
disable_root: true
runcmd:
  - [bash, -lc, "mkdir -p /mnt && mount -o ro,exec /dev/disk/by-label/PHOENIX_PAYLOAD /mnt && bash /mnt/guest-probe.sh"]
  - [bash, -lc, "sync; systemctl poweroff"]
CLOUD
cat >"$tmp/meta-data" <<'META'
instance-id: phoenix-kvm-cpu-probe
local-hostname: phoenix-kvm-cpu-probe
META
cloud-localds "$tmp/nocloud.iso" "$tmp/user-data" "$tmp/meta-data"
genisoimage -quiet -volid PHOENIX_PAYLOAD -joliet -rock -o "$tmp/payload.iso" \
  "$tmp/guest-probe.sh" "$tmp/phoenix_ide_old" "$tmp/phoenix_ide_rc38" "$tmp/schema65.sqlite" "$tmp/payload.sha256" "${candidate_payload[@]}"

serial_log="$evidence_dir/kvm-cpu-probe-serial.log"
metadata="$evidence_dir/kvm-cpu-probe-metadata.txt"
probe_kind=expected_rc38_cpu_repro_only
[[ -z "$candidate_dir" ]] || probe_kind=expected_rc38_cpu_repro_and_baseline_migrate_only
{
  printf 'image_url=%s\nimage_sha256=%s\n' "$image_url" "$image_sha256"
  printf 'probe_script_sha256=%s\n' "$(sha256sum -- "${BASH_SOURCE[0]}" | cut -d ' ' -f1)"
  printf 'old_version=0.12.0\nold_git_sha=1055d42c5c28e146676c789e6ddc8fb6486ecba9\nrc38_version=0.13.2-rc.38\nrc38_git_sha=0518de34141f3e7184c96f896b36eca8670a3eab\n'
  printf 'runner_os=%s\nrunner_arch=%s\ncpus=%s\nmem_available_kib=%s\nfree_kib=%s\nkvm_api=%s\n' "${PRETTY_NAME:-unknown}" "$(uname -m)" "$cpus" "$mem_kib" "$free_kib" "$kvm_api"
  printf 'probe_kind=%s\nqualification_pass=false\nasset=phoenix_ide-x86_64-unknown-linux-musl\npayload_manifest=payload.sha256\ninput_manifest=inputs.sha256\nserial_normalization=strip_trailing_CR\n' "$probe_kind"
  printf 'guest_cpu=qemu64\nguest_vcpus=2\nguest_memory=2G\nnetwork=none\nshared_filesystem=none\n'
} >"$metadata"
if [[ -n "$candidate_dir" ]]; then
  printf 'candidate_probe=masked_qemu64_migrate_only\ncandidate_metadata=candidate-metadata.json\nserver_startup_tested=false\n' >>"$metadata"
fi
: >"$serial_log"
# Same isolated non-TTY transport as kvm_lifecycle_probe.sh; never mix the
# canonical semantic receipt with systemd's ttyS0 shutdown output.
candidate_channel=()
if [[ -n "$candidate_dir" ]]; then
  : >"$evidence_dir/candidate-semantic-report.frame"
  candidate_channel=(-device virtio-serial-pci
    -chardev "file,id=qa,path=$evidence_dir/candidate-semantic-report.frame"
    -device virtserialport,chardev=qa,name=phoenix.qa)
fi
(cd "$tmp" && sha256sum ubuntu.img nocloud.iso payload.iso guest-probe.sh) >"$evidence_dir/inputs.sha256"
cp "$tmp/binaries.sha256" "$evidence_dir/binaries.sha256"
# sudo applies only to the KVM supervisor/QEMU, not downloads or image creation.
# timeout creates its own process group; record its PID for owned root cleanup.
set +e
sudo -n env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME="$tmp" LANG=C \
  sh -c 'umask 022; echo "$$" >"$1"; shift; exec "$@"' sh "$root_pid_file" \
  timeout --signal=TERM --kill-after=15s 300s \
  qemu-system-x86_64 -machine q35,accel=kvm -cpu qemu64 -smp 2 -m 2G \
    -nodefaults -no-reboot -display none -monitor none -serial "file:$serial_log" \
    "${candidate_channel[@]}" \
    -drive "if=virtio,format=qcow2,file=$tmp/overlay.qcow2" \
    -drive "if=virtio,format=raw,readonly=on,file=$tmp/nocloud.iso" \
    -drive "if=virtio,format=raw,readonly=on,file=$tmp/payload.iso" \
    -nic none -boot order=c,menu=off -no-user-config >"$evidence_dir/qemu.log" 2>&1 &
qemu_pid=$!
wait "$qemu_pid"
qemu_status=$?
qemu_pid=
set -e
# ttyS0 commonly emits CRLF; normalize only trailing CR before exact matching.
sed -i 's/\r$//' "$serial_log"
printf 'qemu_exit=%s\n' "$qemu_status" >>"$metadata"
if ((qemu_status != 0)); then echo 'refusing: QEMU failed or exceeded its 300 second timeout' >&2; exit 1; fi
if ! grep -Fq '===== BEGIN PHOENIX CPU PROBE =====' "$serial_log" || ! grep -Fq '===== END PHOENIX CPU PROBE =====' "$serial_log"; then
  echo 'refusing: guest did not emit complete bounded probe evidence' >&2
  exit 1
fi
for marker in 'PAYLOAD_HASHES=VERIFIED' 'IDENTITY_VERIFIED=phoenix_ide_old' 'IDENTITY_VERIFIED=phoenix_ide_rc38' 'CPU_FLAGS_VERIFIED=no_avx_avx2_bmi1_bmi2' 'migration_exit=132' 'migration_signal=SIGILL' 'EXPECTED_CPU_REPRO=SIGILL_132'; do
  grep -Fxq "$marker" "$serial_log" || { echo "refusing: missing expected repro evidence: $marker" >&2; exit 1; }
done
if grep -Eq 'guest_failure=|CPU_REPRO=NOT_OBSERVED|CPU_REPRO=OTHER_EXIT_' "$serial_log"; then
  echo 'refusing: guest reported failure or unexpected migration result' >&2; exit 1
fi
if [[ -n "$candidate_dir" ]]; then
  for marker in 'candidate_migration_exit=0' 'BASELINE_CANDIDATE_MIGRATION=VERIFIED'; do
    grep -Fxq "$marker" "$serial_log" || { echo "refusing: missing candidate evidence: $marker" >&2; exit 1; }
  done
  grep '^CANDIDATE_IDENTITY=' "$serial_log" >"$evidence_dir/candidate-identity.txt"
  grep '^CANDIDATE_SHA256=' "$serial_log" >"$evidence_dir/candidate-sha256.txt"
  python3 "$script_dir/guest_candidate_validate.py" export-report \
    "$evidence_dir/candidate-semantic-report.frame" "$tmp/candidate-metadata.json" \
    "$evidence_dir/candidate-semantic-report.txt"
  echo 'Candidate migrate-only validation complete; no server startup or protected lifecycle/reboot was tested.'
fi
printf 'Evidence: %s\n' "$serial_log"
cat "$metadata"
echo 'Probe complete. SIGILL is expected evidence, not a qualification pass; no systemd protected lifecycle/reboot was tested.'
