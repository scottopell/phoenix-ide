#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.13"
# dependencies = []
# ///
"""Read-only hosted-runner KVM/capacity probe; never creates a VM or downloads an image."""
import datetime
import fcntl
import json
import os
import platform
import shutil
from pathlib import Path


def main():
    memory = {}
    if Path('/proc/meminfo').exists():
        memory = {line.split(':')[0]: int(line.split()[1]) * 1024
                  for line in Path('/proc/meminfo').read_text().splitlines()
                  if line.split(':')[0] in ('MemTotal', 'MemAvailable', 'SwapTotal', 'SwapFree')}
    disk = shutil.disk_usage('.')
    report = {
        'created_at_utc': datetime.datetime.now(datetime.timezone.utc).isoformat(),
        'system': platform.system(), 'machine': platform.machine(),
        'cpu_count': os.cpu_count(), 'memory_bytes': memory,
        'effective_uid': os.geteuid(),
        'disk_free_bytes': disk.free,
        'runner_environment': os.environ.get('RUNNER_ENVIRONMENT'),
        'runner_image': os.environ.get('ImageOS'),
        'runner_image_version': os.environ.get('ImageVersion'),
        'qemu_system_x86_64': shutil.which('qemu-system-x86_64'),
        'kvm_device_exists': Path('/dev/kvm').exists(),
        'creates_vm': False, 'downloads_image': False, 'guest_boot_admitted': False,
    }
    try:
        fd = os.open('/dev/kvm', os.O_RDWR | os.O_CLOEXEC)
        try:
            report['kvm_api_version'] = fcntl.ioctl(fd, 0xAE00, 0)  # KVM_GET_API_VERSION, not CREATE_VM
        finally:
            os.close(fd)
    except OSError as exc:
        report['kvm_error'] = f'{type(exc).__name__}: {exc}'
    requirements = {
        'native_linux_x86_64': (platform.system(), platform.machine()) == ('Linux', 'x86_64'),
        'hosted_runner': os.environ.get('RUNNER_ENVIRONMENT') == 'github-hosted',
        'kvm_api_12_accessible': report.get('kvm_api_version') == 12,
        'at_least_2_cpus': (os.cpu_count() or 0) >= 2,
        'at_least_4_gib_available_ram': memory.get('MemAvailable', 0) >= 4 * 1024**3,
        'at_least_10_gib_free_disk': disk.free >= 10 * 1024**3,
    }
    report['capacity_requirements'] = requirements
    report['capacity_and_kvm_passed'] = all(requirements.values())
    report['remaining_admission'] = ('Image digest/provenance, credential-free staging, isolated guest networking/files, '
                                     'owned timeout/cleanup and real systemd scenario driver remain required before boot.')
    path = Path(os.environ.get('PHOENIX_KVM_EVIDENCE', 'prefix65-kvm-preflight.json'))
    path.write_text(json.dumps(report, indent=2) + '\n')
    print(json.dumps(report, indent=2))


if __name__ == '__main__':
    main()
