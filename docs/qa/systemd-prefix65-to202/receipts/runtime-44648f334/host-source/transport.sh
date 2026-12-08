#!/usr/bin/env bash
# Hosted-only TEST transport. Never source or run on a workstation/production host.
if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then
  echo 'Run this script; do not source it.' >&2
  return 2
fi
set -Eeuo pipefail
umask 077
[[ $EUID -ne 0 ]] || { echo 'Run as runner user, not root' >&2; exit 2; }
[[ $# == 3 ]] || { echo 'Usage: kvm_lifecycle_probe.sh INPUT_DIR CANDIDATE_DIR EVIDENCE_DIR' >&2; exit 2; }
input_dir=$(cd -- "$1" && pwd -P)
candidate_dir=$(cd -- "$2" && pwd -P)
evidence_arg=$3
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

script_dir=/home/runner/work/phoenix-ide/phoenix-ide/docs/qa/systemd-prefix65-to202
repo=$(git -C "$script_dir" rev-parse --show-toplevel)
controller=$(git -C "$repo" rev-parse HEAD)
[[ -z "$(git -C "$repo" status --porcelain --untracked-files=no)" ]] || { echo 'clean controller checkout required' >&2; exit 1; }
image_url=${IMAGE_URL:?IMAGE_URL required}
image_sha256=${IMAGE_SHA256:?IMAGE_SHA256 required}
[[ "$image_url" == https://* && "$image_sha256" =~ ^[[:xdigit:]]{64}$ ]] || exit 2
mkdir -p -- "$evidence_arg"
[[ -z "$(find "$evidence_arg" -mindepth 1 -maxdepth 1 -print -quit)" ]] || { echo 'empty evidence directory required' >&2; exit 2; }
evidence_dir=$(cd -- "$evidence_arg" && pwd -P)
chmod 700 "$evidence_dir"
tmp=$(mktemp -d "${RUNNER_TEMP:-/tmp}/phoenix-kvm-lifecycle.XXXXXXXX")
qemu_pid=
supervisor="$tmp/supervisor.pid"
cleanup() {
  if [[ -n "$qemu_pid" ]]; then
    # The root timeout supervisor owns this process group, never a system-wide match.
    for ((i=0; i<50; i++)); do
      [[ -s "$supervisor" ]] && break
      kill -0 "$qemu_pid" 2>/dev/null || break
      sleep .1
    done
    if [[ -s "$supervisor" ]]; then
      read -r owned_pid < "$supervisor"
      if [[ "$owned_pid" =~ ^[0-9]+$ ]] && ((owned_pid > 1)); then
        sudo -n kill -TERM -- "-$owned_pid" 2>/dev/null || true
        sleep 2
        sudo -n kill -KILL -- "-$owned_pid" 2>/dev/null || true
      fi
    fi
    wait "$qemu_pid" 2>/dev/null || true
  fi
  (cd "$evidence_dir" && find . -type f ! -name receipts.sha256 -print0 |
    sort -z | xargs -0 -r sha256sum) > "$evidence_dir/receipts.sha256" || true
  rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir "$tmp/payload"
payload="$tmp/payload"
install -m 700 "$candidate_dir/phoenix_ide-x86_64-unknown-linux-musl" "$payload/candidate-binary"
install -m 700 "$input_dir/phoenix_ide_old" "$payload/predecessor-binary"
install -m 600 "$input_dir/schema65.sqlite" "$input_dir/manifest.json" "$payload/"
install -m 600 "$repo/scripts/systemd_deploy_helper.py" "$payload/helper.py"
for name in guest_lifecycle.py binding.py release-binding.json; do
  install -m 600 "$script_dir/$name" "$payload/$name"
done
for name in guest_lifecycle.py guest_candidate_validate.py guest_socket_probe.py fixture65_failure.py; do
  install -m 600 "$script_dir/../systemd-prefix65-to201/$name" "$payload/historical_$name"
done
for name in fixture65.py fixture65_close.py; do
  install -m 600 "$script_dir/../systemd-prefix65-to201/$name" "$payload/$name"
done
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to202/runtime_guest.py" "$payload/runtime-source/docs/qa/systemd-prefix65-to202/runtime_guest.py"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to202/runtime_journey.py" "$payload/runtime-source/docs/qa/systemd-prefix65-to202/runtime_journey.py"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to202/runtime_probe.py" "$payload/runtime-source/docs/qa/systemd-prefix65-to202/runtime_probe.py"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to202/runtime_fixture.sql" "$payload/runtime-source/docs/qa/systemd-prefix65-to202/runtime_fixture.sql"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to202/runtime-plan.json" "$payload/runtime-source/docs/qa/systemd-prefix65-to202/runtime-plan.json"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to202/binding.py" "$payload/runtime-source/docs/qa/systemd-prefix65-to202/binding.py"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to202/release-binding.json" "$payload/runtime-source/docs/qa/systemd-prefix65-to202/release-binding.json"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to202/receipts/runtime-source-f8aa3c735/fixture-manifest.json" "$payload/runtime-source/docs/qa/systemd-prefix65-to202/receipts/runtime-source-f8aa3c735/fixture-manifest.json"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to201/guest_lifecycle.py" "$payload/runtime-source/docs/qa/systemd-prefix65-to201/guest_lifecycle.py"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-build-manifest.json" "$payload/runtime-source/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-build-manifest.json"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-metadata.json" "$payload/runtime-source/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-metadata.json"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-sha256.txt" "$payload/runtime-source/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-sha256.txt"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-identity.txt" "$payload/runtime-source/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-identity.txt"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-semantic-report.txt" "$payload/runtime-source/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-semantic-report.txt"
install -D -m 600 "$repo/docs/qa/systemd-prefix65-to201/receipts/lifecycle-550f4a833/test-only-binding.json" "$payload/runtime-source/docs/qa/systemd-prefix65-to201/receipts/lifecycle-550f4a833/test-only-binding.json"
install -m 700 "$candidate_dir/frozen201-binary" "$payload/frozen201-binary"
install -m 600 "$candidate_dir/frozen201-provenance.json" "$payload/frozen201-provenance.json"
helper_sha256=$(sha256sum "$payload/helper.py" | awk '{print $1}')
python3 "$script_dir/prepare.py" "$candidate_dir" "$input_dir" "$payload" "$evidence_dir"
sudo -n apt-get update
sudo -n env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends qemu-system-x86 qemu-utils cloud-image-utils genisoimage ubuntu-keyring
# Offline guest dependency, fetched by APT on the HOST against Ubuntu-signed jammy
# metadata. Never install noble binaries into jammy and never grant a guest NIC.
mkdir -p "$tmp/apt/lists/partial" "$tmp/debs"
printf 'deb [signed-by=/usr/share/keyrings/ubuntu-archive-keyring.gpg] https://archive.ubuntu.com/ubuntu jammy main\n' > "$tmp/apt/sources.list"
apt_options=(-o "Dir::Etc::sourcelist=$tmp/apt/sources.list" -o Dir::Etc::sourceparts=- -o Dir::State::status=/dev/null -o "Dir::State::lists=$tmp/apt/lists" -o APT::Get::List-Cleanup=0)
# User-owned isolated lists; signature verification remains enabled.
apt-get "${apt_options[@]}" update > "$evidence_dir/jammy-apt-update.log" 2>&1
(cd "$tmp/debs" && apt-get "${apt_options[@]}" download lsof libtirpc3 libtirpc-common) > "$evidence_dir/jammy-apt-download.log" 2>&1
cp "$tmp/debs/"*.deb "$payload/"
(cd "$tmp/debs" && sha256sum ./*.deb) > "$evidence_dir/jammy-debs.sha256"
curl --fail --location --silent --show-error --max-time 300 --proto '=https' --proto-redir '=https' --tlsv1.2 "$image_url" -o "$tmp/ubuntu.img"
printf '%s  %s\n' "$image_sha256" "$tmp/ubuntu.img" | sha256sum --check > "$evidence_dir/image-check.txt"
# Recheck capacity and KVM after provisioning; no software-emulation fallback.
mem_kib=$(awk '/MemAvailable:/ {print $2}' /proc/meminfo)
free_kib=$(df -Pk "$tmp" | awk 'NR==2 {print $4}')
((mem_kib >= 4 * 1024 * 1024 && free_kib >= 10 * 1024 * 1024)) || exit 1
sudo -n python3 - <<'PY'
import fcntl, os
fd = os.open('/dev/kvm', os.O_RDWR | os.O_CLOEXEC)
try:
    assert fcntl.ioctl(fd, 0xAE00, 0) == 12
finally:
    os.close(fd)
PY
qemu-system-x86_64 -accel help | grep -Eq '(^|[[:space:]])kvm([[:space:]]|$)'
cat > "$payload/guest-export.sh" <<'GUEST'
#!/bin/bash
set -euo pipefail
# Dedicated non-TTY channel cannot be hung up by the console's serial-getty.
exec > /dev/virtio-ports/phoenix.qa 2>&1
trap 'logger -t phoenix-prefix65-export "evidence export failed; host timeout owns cleanup"' ERR
printf '\nPHOENIX_EXPORT_BOOT=%s\n' "$(cat /proc/sys/kernel/random/boot_id)"
root=/var/lib/phoenix-prefix65-qa
terminal=false
for ((tick=0; tick<600; tick++)); do
  phase=$(python3 - "$root/state.json" <<'PY'
import json, pathlib, sys, uuid
try:
    print(json.loads(pathlib.Path(sys.argv[1]).read_text()).get('phase', 'missing'))
except (OSError, ValueError):
    print('missing')
PY
)
  if [[ "$phase" == failed || "$phase" == passed ]]; then terminal=true; break; fi
  sleep 1
done
# No EXIT trap: a reboot request must kill this watcher without powering off.
# A watcher timeout exports failure diagnostics but leaves poweroff to the host's
# owned QEMU timeout; an interrupted reboot state must never cause guest poweroff.
python3 - "$root" "$terminal" <<'PY'
import json, pathlib, sys, uuid
root = pathlib.Path(sys.argv[1])
import base64, hashlib, io, tarfile
runtime = root / 'runtime'
if runtime.is_dir():
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode='w:gz') as archive:
        for item in sorted(runtime.rglob('*')):
            if item.is_symlink() or not (item.is_file() or item.is_dir()):
                raise RuntimeError('unexpected runtime evidence file type')
            archive.add(item, arcname=str(item.relative_to(runtime)), recursive=False)
    payload = buffer.getvalue()
    if len(payload) > 16 * 1024 * 1024:
        raise RuntimeError('runtime evidence exceeds 16MiB bound')
    print('PHOENIX_RUNTIME_ARCHIVE=' + hashlib.sha256(payload).hexdigest() + ':' + base64.b64encode(payload).decode(), flush=True)
for name in ('state.json', 'report.json'):
    path = root / name
    if path.exists() and path.stat().st_size <= 2 * 1024 * 1024:
        try:
            data = json.loads(path.read_text())
            print('PHOENIX_LIFECYCLE_' + ('REPORT' if name == 'report.json' else 'STATE') + '=' + json.dumps(data, sort_keys=True), flush=True)
        except ValueError as exc:
            print('PHOENIX_EXPORT_FAILURE=' + repr(exc), flush=True)
if sys.argv[2] != 'true':
    print('PHOENIX_EXPORT_FAILURE=terminal_state_timeout', flush=True)
PY
if python3 - <<'CPU202'
import hashlib, json, pathlib, subprocess
root = pathlib.Path('/root/qa-inputs')
binding = json.loads((root / 'release-binding.json').read_text())
flags = [set(line.split(':', 1)[1].split()) for line in pathlib.Path('/proc/cpuinfo').read_text().splitlines() if line.startswith('flags')]
assert flags and all(not (row & {'avx', 'avx2', 'bmi1', 'bmi2'}) for row in flags), 'CPU mask not effective'
binary = root / 'candidate-binary'
assert hashlib.sha256(binary.read_bytes()).hexdigest() == binding['asset_sha256']
identity = json.loads(subprocess.check_output([str(binary), '--build-identity'], timeout=30, env={'PATH':'/usr/bin:/bin', 'HOME':'/root', 'LANG':'C'}))
assert identity.get('git_sha') == binding['git_sha'] and identity.get('version') == binding['version']
print('PHOENIX_CPU202=' + json.dumps({'cpu_flags': [sorted(row) for row in flags], 'identity': identity, 'binary_sha256': binding['asset_sha256']}, sort_keys=True), flush=True)
CPU202
then
  :
else
  cpu_status=$?
  printf 'PHOENIX_CPU202_FAILURE={"status":"failed","returncode":%s}\n' "$cpu_status"
fi
printf '\n===== LIFECYCLE JOURNAL BEGIN =====\n'
journalctl -b -u phoenix-prefix65-qa -u phoenix-ide -u phoenix-ide.socket --no-pager -n 250 -o short-precise || true
journalctl -b -1 -u phoenix-prefix65-qa -u phoenix-ide --no-pager -n 150 -o short-precise || true
systemctl status phoenix-prefix65-qa phoenix-ide phoenix-ide.socket --no-pager -l || true
printf '\n===== LIFECYCLE JOURNAL END =====\n'
sync
if [[ "$terminal" == true ]]; then systemctl poweroff; fi
GUEST
cat > "$payload/guest-bootstrap.sh" <<'GUEST'
#!/bin/bash
set -Eeuo pipefail
# Bootstrap inherits cloud-init's console; the virtio port permits one open owner.
trap 'echo PHOENIX_EXPORT_FAILURE=bootstrap; journalctl -b --no-pager -n 100; sync; systemctl poweroff' ERR
mkdir -p /mnt /root/qa-inputs /var/log/journal
mount -o ro,exec /dev/disk/by-label/PHOENIX_PAYLOAD /mnt
(cd /mnt && sha256sum --check payload.sha256)
# Every payload file is allowlisted by the host-generated ISO, never a host mount.
cp /mnt/{candidate-binary,predecessor-binary,migrations.rs,schema65.sqlite,manifest.json,candidate-metadata.json,guest_lifecycle.py,binding.py,release-binding.json,historical_guest_lifecycle.py,historical_guest_candidate_validate.py,fixture65.py,fixture65_close.py,historical_guest_socket_probe.py,historical_fixture65_failure.py,helper.py} /root/qa-inputs/
cp -R /mnt/runtime-source /root/qa-inputs/
install -m 700 /mnt/frozen201-binary /root/qa-inputs/frozen201-binary
install -m 600 /mnt/frozen201-provenance.json /root/qa-inputs/frozen201-provenance.json
chmod 700 /root/qa-inputs
find /root/qa-inputs -type d -exec chmod 700 {} +
find /root/qa-inputs -type f -exec chmod 600 {} +
chmod 700 /root/qa-inputs/frozen201-binary
chmod 700 /root/qa-inputs/{candidate-binary,predecessor-binary}
dpkg -i /mnt/*.deb
command -v lsof
lsof -v 2>&1 | head -30 || true
systemctl restart systemd-journald
printf 'phoenix-prefix65-disposable-qemu\n' > /etc/phoenix-prefix65-disposable-guest
chmod 600 /etc/phoenix-prefix65-disposable-guest
install -m 700 /mnt/guest-export.sh /root/guest-export.sh
cat > /etc/systemd/system/phoenix-prefix65-export.service <<'UNIT'
[Unit]
Description=TEST ONLY bounded per-boot serial lifecycle receipt export
After=local-fs.target
[Service]
Type=simple
ExecStart=/bin/bash /root/guest-export.sh
TimeoutStopSec=5
[Install]
WantedBy=multi-user.target
UNIT
systemctl daemon-reload
systemctl enable --now phoenix-prefix65-export.service
read -r case_name < /mnt/case-name
read -r controller < /mnt/controller-commit
python3 /root/qa-inputs/guest_lifecycle.py start --case "$case_name" \
  --inputs /root/qa-inputs --helper /root/qa-inputs/helper.py \
  --controller-commit "$controller" --ack-disposable-guest
GUEST
printf '%s\n' "$controller" > "$payload/controller-commit"
{
  printf 'controller_commit=%s\nimage_url=%s\nimage_sha256=%s\n' "$controller" "$image_url" "$image_sha256"
  printf '%s\n' candidate_commit=259791e33667eccdebf741d3d3f7ffdf54b77a09 published_release=v0.13.2-rc.39 candidate_sha256=f1b6f4ad2b19513918c6fcdc5a79bd1746fea7fdce09bf824b4637c36f6107c8
  printf 'network=none\nshared_filesystem=none\nguest_cpu=qemu64\nconcurrency=1\nproduction_admission=false\n'
  printf 'kvm_api=%s\nrunner_os=%s\ncpus=%s\n' "$kvm_api" "$PRETTY_NAME" "$cpus"
} > "$evidence_dir/transport-metadata.txt"
all_passed=true
for case_name in cutover premarker postmarker postmarker-cli-recovery migration68-repair-replay postmarker-helper-tamper postmarker-config-tamper postmarker-lsof-unavailable; do
  case_dir="$evidence_dir/$case_name"
  mkdir "$case_dir"
  printf '%s\n' "$case_name" > "$payload/case-name"
  (cd "$payload" && find . -type f ! -name payload.sha256 -print0 | sort -z | xargs -0 sha256sum) > "$payload/payload.sha256"
  cp "$payload/payload.sha256" "$case_dir/payload.sha256"
  cat > "$tmp/user-data" <<'CLOUD'
#cloud-config
ssh_pwauth: false
disable_root: true
runcmd:
  - [bash, -lc, 'mkdir -p /mnt; mount -o ro,exec /dev/disk/by-label/PHOENIX_PAYLOAD /mnt && cp /mnt/guest-bootstrap.sh /root/guest-bootstrap.sh && umount /mnt && bash /root/guest-bootstrap.sh']
CLOUD
  printf 'instance-id: phoenix-lifecycle-%s\nlocal-hostname: phoenix-lifecycle\n' "$case_name" > "$tmp/meta-data"
  cloud-localds "$tmp/nocloud.iso" "$tmp/user-data" "$tmp/meta-data"
  genisoimage -quiet -volid PHOENIX_PAYLOAD -joliet -rock -o "$tmp/payload.iso" "$payload/"
  qemu-img create -f qcow2 -F qcow2 -b "$tmp/ubuntu.img" "$tmp/overlay.qcow2" 8G > "$case_dir/overlay-create.log"
  (cd "$tmp" && sha256sum ubuntu.img payload.iso nocloud.iso) > "$case_dir/inputs.sha256"
  rm -f "$supervisor"
  serial="$case_dir/serial.log"
  : > "$serial"
  set +e
  sudo -n env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME="$tmp" LANG=C \
    sh -c 'umask 022; echo "$$" > "$1"; shift; exec "$@"' sh "$supervisor" \
    timeout --signal=TERM --kill-after=15s 1200s \
    qemu-system-x86_64 -machine q35,accel=kvm -cpu qemu64 -smp 2 -m 2G \
      -nodefaults -display none -monitor none -serial "file:$serial" \
      -device virtio-serial-pci -chardev "file,id=qa,path=$case_dir/evidence.log" \
      -device virtserialport,chardev=qa,name=phoenix.qa \
      -drive "if=virtio,format=qcow2,file=$tmp/overlay.qcow2" \
      -drive "if=virtio,format=raw,readonly=on,file=$tmp/nocloud.iso" \
      -drive "if=virtio,format=raw,readonly=on,file=$tmp/payload.iso" \
      -nic none -boot order=c,menu=off -no-user-config > "$case_dir/qemu.log" 2>&1 &
  qemu_pid=$!
  wait "$qemu_pid"
  result=$?
  qemu_pid=
  set -e
  printf '%s\n' "$result" > "$case_dir/qemu-exit.txt"
  # Keep the console separate; normalize only the dedicated evidence channel.
  sed 's/\r$//' "$case_dir/evidence.log" > "$case_dir/serial-normalized.log"
  if ! python3 - "$case_dir" "$case_name" "$controller" "$result" "$helper_sha256" <<'PY'
import json, pathlib, sys, uuid
path, case, controller, result, source_helper_sha256 = sys.argv[1:]
path = pathlib.Path(path)
lines = (path / 'serial-normalized.log').read_text(errors='replace').splitlines()
assert result == '0', 'QEMU timeout or failure: ' + result
assert not any('PHOENIX_EXPORT_FAILURE=' in line for line in lines), 'guest exporter failed'
reports = [json.loads(line.split('=', 1)[1]) for line in lines if line.startswith('PHOENIX_LIFECYCLE_REPORT=')]
assert len(reports) == 1, 'missing or duplicate terminal report'
report = reports[0]
# BEGIN runtime archive verification
import base64, gzip, hashlib, io, tarfile
frames = [line.split('=', 1)[1] for line in lines if line.startswith('PHOENIX_RUNTIME_ARCHIVE=')]
assert len(frames) == (1 if case == 'cutover' else 0), 'missing, duplicate or unexpected runtime evidence frame'
if case == 'cutover':
    expected, encoded = frames[0].split(':', 1)
    limit = 16 * 1024 * 1024
    assert len(encoded) <= 4 * ((limit + 2) // 3), 'runtime evidence encoded size exceeds bound'
    payload = base64.b64decode(encoded, validate=True)
    assert len(payload) <= limit and hashlib.sha256(payload).hexdigest() == expected, 'runtime evidence digest mismatch'
    with gzip.GzipFile(fileobj=io.BytesIO(payload)) as compressed:
        unpacked = compressed.read(64 * 1024 * 1024 + 1)
    assert len(unpacked) <= 64 * 1024 * 1024, 'runtime evidence expanded size exceeds bound'
    with tarfile.open(fileobj=io.BytesIO(unpacked), mode='r:') as archive:
        names = set()
        component = None
        for number, member in enumerate(archive):
            assert number < 4096, 'too many runtime evidence members'
            name = pathlib.PurePosixPath(member.name)
            assert not name.is_absolute() and '..' not in name.parts, 'unsafe runtime evidence path'
            assert member.name not in names, 'duplicate runtime evidence member'
            names.add(member.name)
            assert member.isfile() or member.isdir(), 'unsafe runtime evidence member type'
            if member.name == 'runtime-journey-evidence.json':
                assert member.isfile() and member.size <= 1024 * 1024, 'invalid runtime component member'
                component = json.load(archive.extractfile(member))
    assert isinstance(component, dict) and component.get('component_passed') is True, 'missing or failed runtime component'
    assert component == report.get('runtime_component'), 'runtime archive component differs from report'
    (path / 'runtime-evidence.tar.gz').write_bytes(payload)
    report['runtime_archive_sha256'] = expected
else:
    assert 'runtime_component' not in report, 'unexpected runtime component report'
# END runtime archive verification
assert report['phase'] == 'passed' and report['case'] == case
cpu = [json.loads(line.split('=', 1)[1]) for line in lines if line.startswith('PHOENIX_CPU202=')]
cpu_failures = [json.loads(line.split('=', 1)[1]) for line in lines if line.startswith('PHOENIX_CPU202_FAILURE=')]
if cpu_failures:
    (path / 'cpu202.json').write_text(json.dumps({'status': 'failed', 'failures': cpu_failures}, sort_keys=True, indent=2) + '\n')
assert not cpu_failures, 'guest noAVX CPU export failed; see cpu202.json and evidence.log'
assert len(cpu) == 1, 'missing or duplicate noAVX CPU receipt'
(path / 'cpu202.json').write_text(json.dumps(cpu[0], sort_keys=True, indent=2) + '\n')
assert report['controller_commit'] == controller
binding = json.loads((path.parent / 'published-release-binding.json').read_text())
assert report.get('published_release') == binding, 'guest release identity mismatch'
# BEGIN published source closure verification
payload_rows = [line.split(maxsplit=1) for line in (path / 'payload.sha256').read_text().splitlines()]
assert all(len(row) == 2 for row in payload_rows), 'malformed staged payload checksum receipt'
payload_hashes = {name: digest for digest, name in payload_rows}
assert len(payload_hashes) == len(payload_rows), 'duplicate staged payload checksum entry'
expected_recipe = {name: payload_hashes['./' + name] for name in ('guest_lifecycle.py', 'binding.py', 'release-binding.json', 'historical_guest_lifecycle.py', 'historical_guest_candidate_validate.py', 'historical_fixture65_failure.py', 'historical_guest_socket_probe.py', 'fixture65.py', 'fixture65_close.py', 'runtime-source/docs/qa/systemd-prefix65-to202/runtime_guest.py', 'runtime-source/docs/qa/systemd-prefix65-to202/runtime_journey.py', 'runtime-source/docs/qa/systemd-prefix65-to202/runtime_probe.py', 'runtime-source/docs/qa/systemd-prefix65-to202/runtime_fixture.sql', 'runtime-source/docs/qa/systemd-prefix65-to202/runtime-plan.json', 'runtime-source/docs/qa/systemd-prefix65-to202/binding.py', 'runtime-source/docs/qa/systemd-prefix65-to202/release-binding.json', 'runtime-source/docs/qa/systemd-prefix65-to202/receipts/runtime-source-f8aa3c735/fixture-manifest.json', 'runtime-source/docs/qa/systemd-prefix65-to201/guest_lifecycle.py', 'runtime-source/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-build-manifest.json', 'runtime-source/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-metadata.json', 'runtime-source/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-sha256.txt', 'runtime-source/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-identity.txt', 'runtime-source/docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-semantic-report.txt', 'runtime-source/docs/qa/systemd-prefix65-to201/receipts/lifecycle-550f4a833/test-only-binding.json', 'frozen201-provenance.json')}
assert report.get('release_binding_sha256') == expected_recipe['release-binding.json'], 'checked-in binding digest differs from staged payload'
assert report.get('published_recipe_sha256') == expected_recipe, 'recipe closure differs from staged payload'
# END published source closure verification

boot_ids = (report['initial_boot_id'], report['final_boot_id'])
assert all(isinstance(value, str) and str(uuid.UUID(value)) == value for value in boot_ids), 'invalid boot ID evidence'
assert (boot_ids[0] == boot_ids[1]) == (case == 'cutover'), 'wrong reboot evidence'
fault_kinds = {
    'postmarker-helper-tamper': 'helper',
    'postmarker-config-tamper': 'config',
    'postmarker-lsof-unavailable': 'lsof',
}
if case in fault_kinds:
    assert report['result'] == 'current_forward_failed', 'unexpected fault-case result'
    refusal = report.get('recovery_refusal')
    assert isinstance(refusal, dict), 'missing expected-refusal evidence'
    assert refusal.get('result') == 'current_forward_failed'
    fault = refusal.get('fault')
    assert isinstance(fault, dict) and fault.get('kind') == fault_kinds[case], 'fault kind does not match case'
    fault_fields = {
        'helper': {'path', 'before_sha256', 'after_sha256', 'expected_sha256'},
        'config': {'path', 'before_sha256', 'after_sha256'},
        'lsof': {'path', 'before_mode', 'after_mode', 'before_sha256', 'after_sha256'},
    }[fault_kinds[case]]
    assert all(fault.get(key) not in (None, '') for key in fault_fields), 'incomplete injected-fault evidence'
    assert fault['path'].startswith('/'), 'fault path is not an absolute guest path'
    if fault['kind'] == 'lsof':
        assert fault['before_mode'] & 0o111 and not fault['after_mode'] & 0o111, 'lsof executable fault was not applied'
        assert fault['before_sha256'] == fault['after_sha256'], 'lsof fault changed executable bytes'
    else:
        assert fault['before_sha256'] != fault['after_sha256'], 'retained-file fault did not change bytes'
    if fault['kind'] == 'helper':
        assert fault['expected_sha256'] == fault['before_sha256'], 'helper baseline did not match pinned checksum'
    assert isinstance(refusal.get('diagnostic'), str) and {
        'helper': 'controller helper checksum mismatch',
        'config': 'protected installed configuration drift',
        'lsof': 'required lsof executable is unavailable',
    }[fault['kind']] in refusal['diagnostic'].lower(), 'recovery refusal diagnostic mismatch'
    baseline = refusal.get('baseline')
    assert isinstance(baseline, dict), 'missing refusal baseline'
    assert refusal.get('claim') == baseline.get('claim') and refusal['claim'].strip(), 'active claim was not retained'
    assert refusal.get('database_sha256') == baseline.get('database_sha256') and refusal['database_sha256'], 'database digest changed'
    assert refusal.get('ledger') == baseline.get('ledger') and refusal['ledger'], 'migration ledger changed'
    assert refusal.get('marker_sha256') == baseline.get('marker_sha256') and refusal['marker_sha256'], 'marker evidence changed'
    assert refusal.get('proof_sha256') == baseline.get('proof_sha256') and refusal['proof_sha256'], 'retained proof evidence changed'
    assert set(refusal['proof_sha256']) == {'migration_started', 'source.sqlite', 'source-proof.json', 'rehearsal.sqlite', 'rehearsal-proof.json'}, 'missing mandatory retained evidence'
    assert refusal.get('candidate_sha256') == baseline.get('candidate_sha256') and refusal['candidate_sha256'], 'candidate evidence changed'
    assert refusal.get('deployed_sha') == baseline.get('deployed_sha') and refusal['deployed_sha'], 'deployed SHA evidence changed'
    assert refusal.get('inhibits') == baseline.get('inhibits') and len(refusal['inhibits']) == 2, 'transaction inhibits changed'
    units = refusal.get('units')
    assert isinstance(units, dict) and units.get('service_active') is False and units.get('socket_active') is False and units.get('main_pid') == 0, 'units were not stopped after refusal'
    assert refusal.get('migration_reruns') == 0, 'refusal reran migration'
else:
    assert report['result'] == ('activation_failed_rolled_back' if case == 'premarker' else 'committed')
    assert 'recovery_refusal' not in report, 'unexpected refusal report on normal lifecycle case'
    if case in {'postmarker-cli-recovery', 'migration68-repair-replay'}:
        assert 'test_helper_provenance' not in report, 'test identity rebound is forbidden'
        cli = report.get('recovery_cli')
        assert isinstance(cli, dict) and cli.get('helper_sha256') == source_helper_sha256
        assert cli.get('returncode') == 0 and cli.get('stdout', '').strip() == 'committed'
        argv = cli.get('argv')
        assert isinstance(argv, list) and len(argv) == 5 and argv[1] == str(pathlib.Path(report['manifest']).parent / 'helper.py') and argv[2:] == ['recover-current', '--manifest', report['manifest']]
    if case == 'postmarker-cli-recovery':
        assert [row[0] for row in report.get('checkpoint_ledger', [])] == [v for v in range(1, 203) if v not in {99, 154, 157}], 'postmarker CLI case did not checkpoint exact target ledger'
    if case == 'migration68-repair-replay':
        failure = report['partial_failure']
        assert failure['returncode'] != 0 and 'migration 68 cannot decode pending commission review state for conversation fixture-review-pending-zz-malformed-65' in failure['stderr'], 'actual candidate migration68 failure missing'
        assert '--migrate-only' in failure['argv'], 'failure was not the actual migration command'
        repair = report.get('fixture_repair')
        assert isinstance(repair, dict), 'missing explicit malformed-fixture repair receipt'
        assert repair.get('deleted_conversation') == 'fixture-review-pending-zz-malformed-65'
        assert repair.get('deleted_scope') == 'fixture-review-pending-scope-zz-65'
        assert repair.get('scope') == 'TEST ONLY; explicit labeled fixture-data repair'
        assert repair.get('ledger_before_replay') == report.get('checkpoint_ledger'), 'fixture repair changed partial prefix67 ledger'
        assert [row[0] for row in report.get('checkpoint_ledger', [])] == list(range(1, 68)), 'repair case did not checkpoint exact schema prefix67'
for boundary in ('checkpoint_traffic', 'reboot_traffic'):
    if case != 'cutover':
        traffic = report.get(boundary)
        assert isinstance(traffic, dict), f'missing {boundary} receipt'
        assert isinstance(traffic.get('production_listener'), dict), f'{boundary}: missing production listener evidence'
        listener = traffic['production_listener']
        attempts = listener.get('attempts')
        assert isinstance(attempts, list) and attempts and all(row.get('connected') is False for row in attempts), f'{boundary}: production listener accepted traffic or lacks attempts'
        dependency = traffic.get('controlled_dependency_activation')
        assert isinstance(dependency, dict) and dependency.get('attempts'), f'{boundary}: missing controlled dependency result'
        assert any(row.get('connected') is True for row in dependency['attempts']), f'{boundary}: test-only dependency trigger saw no traffic'
        assert 'test-only' in dependency.get('claim', '').lower(), f'{boundary}: dependency-trigger scope missing'
        before, after = dependency['condition_before'], dependency['condition_after']
        assert after['condition_timestamp_monotonic'] > before['condition_timestamp_monotonic'] and after['condition_result'] == 'no', f'{boundary}: missing fresh failed condition evaluation'
        assert after['inhibit_condition'] == 'ConditionPathExists=!/', f'{boundary}: wrong failed condition'
        units = traffic.get('unit_state')
        assert isinstance(units, dict) and units.get('service_active') is False and units.get('socket_active') is False and units.get('main_pid') == 0, f'{boundary}: traffic activated production service/socket'
(path / 'report.json').write_text(json.dumps(report, sort_keys=True, indent=2) + '\n')
PY
  then
    all_passed=false
  fi
  # Previous QEMU exited before the next overlay is admitted.
  rm -f "$tmp/overlay.qcow2" "$tmp/nocloud.iso" "$tmp/payload.iso"
done
[[ "$all_passed" == true ]] || { echo "Lifecycle failed; serial/journal receipts: $evidence_dir" >&2; exit 1; }
echo "TEST ONLY lifecycle cases passed; no production admission: $evidence_dir"
