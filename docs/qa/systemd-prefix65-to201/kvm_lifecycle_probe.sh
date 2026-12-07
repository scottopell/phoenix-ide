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

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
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
for name in guest_lifecycle.py guest_candidate_validate.py fixture65.py fixture65_close.py guest_socket_probe.py fixture65_failure.py; do
  install -m 600 "$script_dir/$name" "$payload/$name"
done
helper_sha256=$(sha256sum "$payload/helper.py" | awk '{print $1}')
test_copy_expected_sha256=$(python3 - "$payload/helper.py" <<'PY'
import hashlib, pathlib, sys
raw = pathlib.Path(sys.argv[1]).read_text()
pairs = (
    ('PUBLISHED_SCHEMA65_TO201_COMMIT = "0518de34141f3e7184c96f896b36eca8670a3eab"',
     'PUBLISHED_SCHEMA65_TO201_COMMIT = "2da55e5c055614903922e43ead6c277839c1de60"'),
    ('PUBLISHED_SCHEMA65_TO201_ASSET_SHA256 = "fe72904d95bbf61514070355b450a7b352708a4acd7897a8dea9ab989f8f39fc"',
     'PUBLISHED_SCHEMA65_TO201_ASSET_SHA256 = "8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704"'),
)
for before, after in pairs:
    assert raw.count(before) == 1, 'retained helper identity anchor mismatch'
    raw = raw.replace(before, after, 1)
print(hashlib.sha256(raw.encode()).hexdigest())
PY
)
# TEST-ONLY binding of the exact immutable 2da binary to a newly exported synthetic
# database. Not prepare(), whose source-HEAD assertion correctly rejects controllers
# built from another commit. No production identity or admission code is changed.
python3 - "$script_dir" "$candidate_dir" "$payload" "$evidence_dir" <<'PY'
import hashlib, json, pathlib, sqlite3, subprocess, sys
scripts, candidate, payload, evidence = map(pathlib.Path, sys.argv[1:])
sys.path.insert(0, str(scripts))
import rehearse
sha = '2da55e5c055614903922e43ead6c277839c1de60'
expected = '8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704'
digest = lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
manifest = json.loads((candidate / 'manifest.json').read_text())
identity = {'version': '0.13.2-rc.38', 'git_sha': sha}
assert manifest['source_sha'] == sha and manifest['source_clean'] is True
assert manifest['target'] == 'x86_64-unknown-linux-musl'
assert all(manifest['build_identity'].get(k) == v for k, v in identity.items())
assert manifest['sha256']['phoenix_ide-x86_64-unknown-linux-musl'] == expected == digest(payload / 'candidate-binary')
assert digest(payload / 'predecessor-binary') == rehearse.OLD_LINUX_SHA256
ledger, registry_hash = rehearse.registry(sha)
assert registry_hash == '2ba4569ccc530a2f610e28f2299c182779287fbfaee1c2f77193db2bc2ba3cf0'
registry = subprocess.check_output(['git', 'show', sha + ':crates/phoenix-db/src/migrations.rs'], cwd=scripts)
(payload / 'migrations.rs').write_bytes(registry)
export = json.loads((payload / 'manifest.json').read_text())
assert export['format'] == 'phoenix-prefix65-guest-input-v1' and export['synthetic_fixture'] is True
assert export['database']['file'] == 'schema65.sqlite'
assert export['database']['sha256'] == digest(payload / 'schema65.sqlite')
assert export['database']['ledger'] == [dict(version=v, name=n) for v, n in ledger[:65]]
with sqlite3.connect('file:' + str(payload / 'schema65.sqlite') + '?mode=ro', uri=True) as db:
    assert db.execute('SELECT version, name FROM _migrations ORDER BY version').fetchall() == ledger[:65]
metadata = dict(identity=identity, target=manifest['target'], binary_sha256=expected,
                registry_source_sha256=registry_hash, ledger=ledger,
                database_sha256=export['database']['sha256'], fixture=rehearse.EXPECTED_FIXTURE)
(payload / 'candidate-metadata.json').write_text(json.dumps(metadata, sort_keys=True) + '\n')
(evidence / 'candidate-build-manifest.json').write_text(json.dumps(manifest, sort_keys=True) + '\n')
(evidence / 'test-only-binding.json').write_text(json.dumps(dict(
    scope='TEST ONLY; no production admission', artifact_run=47840947541,
    artifact_id=16071325040, metadata=metadata, guest_input_manifest=export), sort_keys=True) + '\n')
PY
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
cp /mnt/{candidate-binary,predecessor-binary,migrations.rs,schema65.sqlite,manifest.json,candidate-metadata.json,guest_lifecycle.py,guest_candidate_validate.py,fixture65.py,fixture65_close.py,guest_socket_probe.py,fixture65_failure.py,helper.py} /root/qa-inputs/
chmod 700 /root/qa-inputs
chmod 600 /root/qa-inputs/*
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
  printf 'candidate_commit=2da55e5c055614903922e43ead6c277839c1de60\nartifact_run=47840947541\n'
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
  if ! python3 - "$case_dir" "$case_name" "$controller" "$result" "$helper_sha256" "$test_copy_expected_sha256" <<'PY'
import json, pathlib, sys, uuid
path, case, controller, result, source_helper_sha256, expected_test_copy_sha256 = sys.argv[1:]
path = pathlib.Path(path)
lines = (path / 'serial-normalized.log').read_text(errors='replace').splitlines()
assert result == '0', 'QEMU timeout or failure: ' + result
assert not any('PHOENIX_EXPORT_FAILURE=' in line for line in lines), 'guest exporter failed'
reports = [json.loads(line.split('=', 1)[1]) for line in lines if line.startswith('PHOENIX_LIFECYCLE_REPORT=')]
assert len(reports) == 1, 'missing or duplicate terminal report'
report = reports[0]
assert report['phase'] == 'passed' and report['case'] == case
assert report['controller_commit'] == controller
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
        provenance = report.get('test_helper_provenance')
        cli = report.get('recovery_cli')
        assert isinstance(provenance, dict), 'missing TEST ONLY retained-helper provenance'
        assert provenance.get('source_sha256') == source_helper_sha256, 'original helper SHA does not match staged payload helper'
        assert provenance.get('rebound_constants') == ['PUBLISHED_SCHEMA65_TO201_COMMIT', 'PUBLISHED_SCHEMA65_TO201_ASSET_SHA256'], 'unexpected test-copy identity rebound'
        assert provenance.get('scope') == 'TEST ONLY; materialized helper copy; no production admission'
        test_copy_sha256 = provenance.get('test_copy_sha256')
        assert test_copy_sha256 == expected_test_copy_sha256, 'test-copy hash does not match exact expected identity rebound'
        assert isinstance(cli, dict) and cli.get('helper_sha256') == test_copy_sha256, 'staged test-copy hash mismatch'
        assert cli.get('returncode') == 0 and cli.get('stdout', '').strip() == 'committed', 'retained helper CLI did not commit'
        argv = cli.get('argv')
        assert isinstance(argv, list) and len(argv) == 5 and argv[1] == str(pathlib.Path(report['manifest']).parent / 'helper.py') and argv[2:] == ['recover-current', '--manifest', report.get('manifest')], 'unexpected recovery CLI provenance'
    if case == 'postmarker-cli-recovery':
        assert [row[0] for row in report.get('checkpoint_ledger', [])] == [v for v in range(1, 202) if v not in {99, 154, 157}], 'postmarker CLI case did not checkpoint exact target ledger'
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
