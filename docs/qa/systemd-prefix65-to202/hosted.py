#!/usr/bin/env python3
"""Hosted rc39 orchestration. Never dispatches CI; runtime qualification stays pending."""
from __future__ import annotations

import argparse
import base64
import gzip
import hashlib
import io
import tarfile
from contextlib import closing
import sqlite3
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath
import platform
import re
import shutil
import subprocess
import sys
import stat
import zipfile
import zlib

import binding
import transport

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
SOURCE = '259791e33667eccdebf741d3d3f7ffdf54b77a09'
TAG = 'v0.13.2-rc.39'
RELEASE_RUN = 47967451269
RELEASE_ATTEMPT = 2
ASSETS = (binding.ASSET, binding.ASSET + '-debug', 'SHA256SUMS')
FROZEN_SOURCE = '2da55e5c055614903922e43ead6c277839c1de60'
FROZEN_ARTIFACT = 16071325040
FROZEN_RUN = 47840947541
FROZEN_BINARY_SIZE = 51284920
FROZEN_ARCHIVE_SHA256 = '5ed78a289f883e5eadbb8f9e9298f3d3d36aa1043c5811f731be11c539a061a9'
FROZEN_BINARY_SHA256 = '8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704'
FROZEN_BUILD_ID = 'efc8aeb21834b051444704d9854560d9ca21ce67'
FROZEN_RECEIPTS = HERE.parent / 'systemd-prefix65-to201/receipts/baseline-2da55e5c'
FROZEN_MANIFEST = FROZEN_RECEIPTS / 'candidate-build-manifest.json'
FROZEN_IDENTITY = FROZEN_RECEIPTS / 'candidate-identity.txt'
FROZEN_API = 'repos/scottopell/phoenix-ide/actions/artifacts/' + str(FROZEN_ARTIFACT)
SOURCE65_CONTROLLER = 'f8aa3c73504c44c100f2f82b08ad8ccd1905afc4'
SOURCE65_ARTIFACT = 16131654519
SOURCE65_RUN = 47980601645
SOURCE65_API = 'repos/scottopell/phoenix-ide/actions/artifacts/' + str(SOURCE65_ARTIFACT)
SOURCE65_ARCHIVE_SIZE = 23862355
SOURCE65_ARCHIVE_SHA256 = '0526626dfa0fa3d968b3ccc56346b068291f661a3d4379b1f2eb6f7d3bbb63e2'
SOURCE65_MEMBERS = {
    'manifest.json': (6965, 'cf5615cd2c540dcd54da2fdefc04712e30332a8dd80479f393530fc3a52451fa'),
    'schema65.sqlite': (1003520, 'b17ea67a296530ecb51818b04d98f79499a121abca2cc569a3bcd2bbb8494818'),
    'phoenix_ide_old': (37852800, '91f8fbc78024cae50142b3e9b3a9c7be30e7f700ccc8421e67556c108781293a'),
}
CASES = ('cutover', 'premarker', 'postmarker', 'postmarker-cli-recovery',
         'migration68-repair-replay', 'postmarker-helper-tamper',
         'postmarker-config-tamper', 'postmarker-lsof-unavailable')
RUNTIME_BLOCKER = ('The guarded synthetic runtime component exists in source but is unexecuted; '
                   'component receipts cannot establish full qualification. Missing: an exact-origin '
                   'replay callable seam in the unmodified published executable, plus runtime '
                   'foreign/scope/archive refusal and in-flight restart receipts.')


def run(*args, **kwargs):
    return subprocess.check_output(args, timeout=300, **kwargs)


def checked_binding():
    data = binding.load()
    binding.require(data['git_sha'] == SOURCE and data['release_tag'] == TAG,
                    'only the approved official rc39 source is admitted')
    pins = data['verification'].get('asset_sha256', {})
    binding.require(set(pins) == set(ASSETS),
                    'verification.asset_sha256 must pin executable, debug and SHA256SUMS')
    binding.require(all(re.fullmatch('[0-9a-f]{64}', value or '') for value in pins.values()),
                    'invalid official release asset pins')
    binding.require(pins[binding.ASSET] == data['asset_sha256'], 'conflicting executable pins')
    return data


def admission():
    binding.require(os.environ.get('GITHUB_ACTIONS') == 'true'
                    and os.environ.get('RUNNER_ENVIRONMENT') == 'github-hosted'
                    and platform.system() == 'Linux' and platform.machine() == 'x86_64',
                    'hosted Linux x86_64 only; no local execution')
    binding.require(not run('git', 'status', '--porcelain', cwd=ROOT).strip(), 'clean checkout required')
    tracked = run('git', 'ls-files', '--error-unmatch', str(binding.BINDING), cwd=ROOT)
    binding.require(bool(tracked.strip()), 'binding must be checked in')
    data = checked_binding()
    spec = importlib.util.spec_from_file_location('published202_helper', ROOT / 'scripts/systemd_deploy_helper.py')
    helper = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = helper
    spec.loader.exec_module(helper)
    binding.verify_helper(helper, data)
    return data


def download(destination):
    data = admission()
    destination.mkdir(mode=0o700, parents=True, exist_ok=False)
    run('gh', 'release', 'download', TAG, '-R', 'scottopell/phoenix-ide',
        '--dir', str(destination), *sum((['--pattern', name] for name in ASSETS), []))
    pins = data['verification']['asset_sha256']
    for name in ASSETS:
        binding.require(binding.digest(destination / name) == pins[name], 'official asset hash mismatch: ' + name)
    sums = {}
    for line in (destination / 'SHA256SUMS').read_text().splitlines():
        parts = line.split()
        binding.require(len(parts) == 2 and re.fullmatch('[0-9a-f]{64}', parts[0]), 'malformed SHA256SUMS')
        name = parts[1].lstrip('*')
        binding.require(name not in sums, 'duplicate SHA256SUMS entry')
        sums[name] = parts[0]
    for name in ASSETS[:2]:
        binding.require(sums.get(name) == pins[name], 'published SHA256SUMS disagreement: ' + name)
    registry = run('git', 'show', SOURCE + ':crates/phoenix-db/src/migrations.rs', cwd=ROOT)
    (destination / 'migrations.rs').write_bytes(registry)
    binding.registry(destination / 'migrations.rs', data)
    (destination / binding.ASSET).chmod(0o700)


def private_write(path, content):
    with path.open('xb') as output:
        path.chmod(0o600)
        output.write(content)


def frozen_history():
    for path in (FROZEN_MANIFEST, FROZEN_IDENTITY):
        binding.require(bool(run('git', 'ls-files', '--error-unmatch', str(path), cwd=ROOT).strip()),
                        'frozen201 historical identity must be checked in')
    manifest = json.loads(FROZEN_MANIFEST.read_text())
    identity = json.loads(FROZEN_IDENTITY.read_text().removeprefix('CANDIDATE_IDENTITY='))
    binding.require(manifest['source_sha'] == FROZEN_SOURCE and manifest['source_clean'] is True
                    and manifest['build_identity'] == identity
                    and identity == {'git_sha': FROZEN_SOURCE, 'version': '0.13.2-rc.38'},
                    'frozen201 historical source identity mismatch')
    binding.require(manifest['ci'] == {'GITHUB_REPOSITORY': 'scottopell/phoenix-ide',
                                     'GITHUB_RUN_ID': str(FROZEN_RUN), 'GITHUB_RUN_ATTEMPT': '1'}
                    and manifest['target'] == 'x86_64-unknown-linux-musl'
                    and manifest['sha256'][binding.ASSET] == FROZEN_BINARY_SHA256
                    and manifest['build_id'] == FROZEN_BUILD_ID,
                    'frozen201 historical artifact identity mismatch')
    return manifest, identity


def fixture_exporter(destination):
    """Stage a CI-only historical fixture exporter; never run it on the host."""
    admission()
    _, identity = frozen_history()
    binding.require(destination.is_dir() and not destination.is_symlink(), 'candidate directory required')
    binding.require(not (destination / 'frozen201-binary').exists()
                    and not (destination / 'frozen201-provenance.json').exists(),
                    'frozen201 staging already exists')
    receipts = destination / 'frozen201-receipts'
    receipts.mkdir(mode=0o700, exist_ok=False)
    for source, name in ((FROZEN_MANIFEST, 'historical-manifest.json'),
                         (FROZEN_IDENTITY, 'historical-identity.txt')):
        private_write(receipts / name, source.read_bytes())
    raw_metadata = run('gh', 'api', FROZEN_API)
    private_write(receipts / 'artifact-metadata.json', raw_metadata)
    metadata = json.loads(raw_metadata)
    workflow = metadata['workflow_run']
    binding.require(metadata['id'] == FROZEN_ARTIFACT
                    and metadata['name'] == 'baseline-linux-candidate-' + FROZEN_SOURCE
                    and metadata['expired'] is False and metadata['size_in_bytes'] == 56316896
                    and metadata['digest'] == 'sha256:' + FROZEN_ARCHIVE_SHA256
                    and metadata['url'] == 'https://api.github.com/' + FROZEN_API
                    and metadata['archive_download_url'] == 'https://api.github.com/' + FROZEN_API + '/zip'
                    and workflow['id'] == FROZEN_RUN and workflow['head_sha'] == FROZEN_SOURCE
                    and workflow['repository_id'] == 1152151096
                    and workflow['head_repository_id'] == 1152151096
                    and workflow['head_branch'] == 'qualify/systemd-prefix65-to201',
                    'frozen201 fresh artifact provenance mismatch')
    archive = receipts / 'artifact.zip'
    with archive.open('xb') as output:
        archive.chmod(0o600)
        subprocess.run(['gh', 'api', FROZEN_API + '/zip'], stdout=output, check=True, timeout=300)
    archive_sha = binding.digest(archive)
    private_write(receipts / 'archive-sha256.txt', (archive_sha + '  artifact.zip\n').encode())
    binding.require(archive_sha == FROZEN_ARCHIVE_SHA256, 'frozen201 archive hash mismatch')
    # Exact root member established by the pinned artifact's archive listing.
    with zipfile.ZipFile(archive) as package:
        members = [item for item in package.infolist() if item.filename == binding.ASSET]
        binding.require(len(members) == 1 and not members[0].is_dir()
                        and members[0].file_size == FROZEN_BINARY_SIZE,
                        'frozen201 exact binary member missing, duplicated or wrong size')
        with package.open(members[0]) as reader:
            binary_bytes = reader.read()
    staged = receipts / 'verified-binary'
    private_write(staged, binary_bytes)
    binary_sha = binding.digest(staged)
    private_write(receipts / 'binary-sha256.txt', (binary_sha + '  frozen201-binary\n').encode())
    binding.require(binary_sha == FROZEN_BINARY_SHA256, 'frozen201 binary hash mismatch')
    notes = run('readelf', '-n', str(staged), text=True)
    private_write(receipts / 'readelf-notes.txt', notes.encode())
    binding.require(re.findall(r'Build ID:\s*([0-9a-f]+)', notes) == [FROZEN_BUILD_ID],
                    'frozen201 ELF BuildID mismatch')
    provenance = {'format': 'phoenix-frozen201-fixture-exporter-v1',
                  'purpose': 'historical fixture exporter only; not target202 or production admission',
                  'source_sha': FROZEN_SOURCE, 'artifact_id': FROZEN_ARTIFACT,
                  'artifact_run': FROZEN_RUN, 'archive_sha256': archive_sha,
                  'binary_sha256': binary_sha, 'binary_member': binding.ASSET,
                  'build_id': FROZEN_BUILD_ID, 'build_identity': identity,
                  'historical_manifest_sha256': binding.digest(FROZEN_MANIFEST),
                  'historical_identity_sha256': binding.digest(FROZEN_IDENTITY),
                  'fresh_metadata_sha256': binding.digest(receipts / 'artifact-metadata.json')}
    encoded = (json.dumps(provenance, indent=2) + '\n').encode()
    private_write(receipts / 'hash-receipt.json', encoded)
    private_write(destination / 'frozen201-provenance.json', encoded)
    staged.rename(destination / 'frozen201-binary')
    (destination / 'frozen201-binary').chmod(0o700)


def fixture_subprocess(destination, stage, operation, *args, **kwargs):
    try:
        return operation(*args, **kwargs)
    except subprocess.CalledProcessError as error:
        receipt = {'format': 'phoenix-fixture-preparation-failure-v1', 'status': 'failed',
                   'stage': stage, 'command': error.cmd, 'returncode': error.returncode}
        for name, value in (('stdout', error.stdout), ('stderr', error.stderr)):
            receipt[name] = value.decode('utf-8', errors='replace') if isinstance(value, bytes) else value
            if isinstance(value, bytes):
                receipt[name + '_base64'] = base64.b64encode(value).decode('ascii')
        path = destination / 'fixture-preparation.json'
        path.write_text(json.dumps(receipt, indent=2) + '\n')
        path.chmod(0o600)
        raise


def export_fixture(source, target, ledger):
    with closing(sqlite3.connect(source.resolve().as_uri() + '?mode=ro', uri=True)) as reader:
        with closing(sqlite3.connect(target)) as writer:
            reader.backup(writer)
            binding.require(writer.execute('PRAGMA journal_mode=DELETE').fetchone() == ('delete',),
                            'fixture export must be a standalone database')
            actual = writer.execute('SELECT version, name FROM _migrations ORDER BY version').fetchall()
            binding.require([list(row) for row in actual] == [list(row) for row in ledger],
                            'exported fixture ledger disagreement')
            binding.require(writer.execute('PRAGMA integrity_check').fetchall() == [('ok',)],
                            'exported fixture integrity_check failed')
            binding.require(writer.execute('PRAGMA foreign_key_check').fetchall() == [],
                            'exported fixture foreign_key_check failed')
    target.chmod(0o600)
    return binding.digest(target)


def fixtures(destination):
    """Stage the authenticated archived standalone synthetic source65 input."""
    data = admission()
    destination.mkdir(mode=0o700, parents=True, exist_ok=False)
    receipts = destination / 'synthetic-source-receipts'
    receipts.mkdir(mode=0o700)
    raw_metadata = fixture_subprocess(destination, 'source65_metadata', run, 'gh', 'api', SOURCE65_API)
    private_write(receipts / 'artifact-metadata.json', raw_metadata)
    metadata = json.loads(raw_metadata)
    workflow = metadata['workflow_run']
    binding.require(metadata['id'] == SOURCE65_ARTIFACT
                    and metadata['name'] == 'published-systemd202-' + SOURCE65_CONTROLLER + '-' + str(SOURCE65_RUN) + '-1'
                    and metadata['expired'] is False and metadata['size_in_bytes'] == SOURCE65_ARCHIVE_SIZE
                    and metadata['digest'] == 'sha256:' + SOURCE65_ARCHIVE_SHA256
                    and metadata['url'] == 'https://api.github.com/' + SOURCE65_API
                    and metadata['archive_download_url'] == 'https://api.github.com/' + SOURCE65_API + '/zip'
                    and workflow['id'] == SOURCE65_RUN and workflow['head_sha'] == SOURCE65_CONTROLLER
                    and workflow['repository_id'] == 1152151096
                    and workflow['head_repository_id'] == 1152151096
                    and workflow['head_branch'] == 'qualify/systemd-prefix65-to201',
                    'source65 fresh artifact provenance mismatch')
    archive = receipts / 'artifact.zip'
    with archive.open('xb') as output:
        archive.chmod(0o600)
        fixture_subprocess(destination, 'source65_archive', subprocess.run,
                           ['gh', 'api', SOURCE65_API + '/zip'], stdout=output, check=True, timeout=300)
    archive_sha = binding.digest(archive)
    private_write(receipts / 'archive-sha256.txt', (archive_sha + '  artifact.zip\n').encode())
    binding.require(archive.stat().st_size == SOURCE65_ARCHIVE_SIZE
                    and archive_sha == SOURCE65_ARCHIVE_SHA256, 'source65 archive hash/size mismatch')
    verified = {}
    with zipfile.ZipFile(archive) as package:
        for name, (size, expected_sha) in SOURCE65_MEMBERS.items():
            member = '_temp/published202-input/' + name
            matches = [item for item in package.infolist() if item.filename == member]
            binding.require(len(matches) == 1, 'source65 exact member missing or duplicated: ' + name)
            item = matches[0]
            binding.require(not item.is_dir() and item.create_system == 3
                            and stat.S_ISREG(item.external_attr >> 16) and item.file_size == size,
                            'source65 member must be bounded regular file: ' + name)
            with package.open(item) as reader:
                content = reader.read(size + 1)
            binding.require(len(content) == size and hashlib.sha256(content).hexdigest() == expected_sha,
                            'source65 member hash/size mismatch: ' + name)
            verified[name] = content
    for name, content in verified.items():
        private_write(destination / name, content)
    (destination / 'phoenix_ide_old').chmod(0o700)
    private_write(receipts / 'member-sha256.json',
                  (json.dumps({name: pin[1] for name, pin in SOURCE65_MEMBERS.items()}, indent=2) + '\n').encode())
    import runtime_guest
    runtime_guest.approved_source65(destination / 'schema65.sqlite', data['ledger'][:65])


# Runs inside the existing exporter, on its private virtio evidence channel.
CPU_EXPORT = '''if python3 - <<'CPU202'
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
  printf 'PHOENIX_CPU202_FAILURE={"status":"failed","returncode":%s}\\n' "$cpu_status"
fi
'''


def render(data):
    text = transport.render(data)
    text = transport.replace_once(text, "printf '\\n===== LIFECYCLE JOURNAL BEGIN =====\\n'", CPU_EXPORT + "printf '\\n===== LIFECYCLE JOURNAL BEGIN =====\\n'")
    text = transport.replace_once(text, "assert report['controller_commit'] == controller", """cpu = [json.loads(line.split('=', 1)[1]) for line in lines if line.startswith('PHOENIX_CPU202=')]
cpu_failures = [json.loads(line.split('=', 1)[1]) for line in lines if line.startswith('PHOENIX_CPU202_FAILURE=')]
if cpu_failures:
    (path / 'cpu202.json').write_text(json.dumps({'status': 'failed', 'failures': cpu_failures}, sort_keys=True, indent=2) + '\\n')
assert not cpu_failures, 'guest noAVX CPU export failed; see cpu202.json and evidence.log'
assert len(cpu) == 1, 'missing or duplicate noAVX CPU receipt'
(path / 'cpu202.json').write_text(json.dumps(cpu[0], sort_keys=True, indent=2) + '\\n')
assert report['controller_commit'] == controller""")
    return text


def runtime_component_receipt(directory, report):
    """Bind the cutover report to a bounded archived component, without extraction."""
    path = directory / 'runtime-evidence.tar.gz'
    with path.open('rb') as source:
        payload = source.read(16 * 1024 * 1024 + 1)
    binding.require(len(payload) <= 16 * 1024 * 1024, 'runtime archive exceeds size bound')
    digest = hashlib.sha256(payload).hexdigest()
    binding.require(digest == report['runtime_archive_sha256'], 'runtime archive digest mismatch')
    with gzip.GzipFile(fileobj=io.BytesIO(payload)) as compressed:
        unpacked = compressed.read(64 * 1024 * 1024 + 1)
    binding.require(len(unpacked) <= 64 * 1024 * 1024, 'runtime archive expanded size exceeds bound')
    component_bytes = None
    with tarfile.open(fileobj=io.BytesIO(unpacked), mode='r:') as archive:
        names = set()
        for number, member in enumerate(archive):
            binding.require(number < 4096, 'too many runtime archive members')
            name = PurePosixPath(member.name)
            binding.require(not name.is_absolute() and '..' not in name.parts,
                            'unsafe runtime archive path')
            binding.require(member.name not in names, 'duplicate runtime archive member')
            names.add(member.name)
            binding.require(member.isfile() or member.isdir(), 'unsafe runtime archive member type')
            if member.name == 'runtime-journey-evidence.json':
                binding.require(member.isfile() and member.size <= 1024 * 1024,
                                'invalid runtime component member')
                component_bytes = archive.extractfile(member).read()
    binding.require(component_bytes is not None, 'missing runtime component member')
    component = json.loads(component_bytes)
    binding.require(isinstance(component, dict) and component == report['runtime_component'],
                    'runtime archive component differs from report')
    binding.require(component.get('component_passed') is True, 'runtime component not passed')
    qualification = component.get('qualification')
    binding.require(isinstance(qualification, dict)
                    and {'successor_runtime_delivery', 'exact_origin_retry',
                         'foreign_scope_archive_runtime_refusals'} <= qualification.keys()
                    and all(value is False for value in qualification.values()),
                    'runtime component must not claim full qualification')
    return {'component_passed': True, 'archive_path': str(path), 'archive_sha256': digest,
            'path': str(path) + '!runtime-journey-evidence.json',
            'sha256': hashlib.sha256(component_bytes).hexdigest()}


def summarize(evidence):
    """Validate partial receipts, but deliberately return pending even if all pass."""
    failures = []
    runtime_receipt = None
    try:
        data = checked_binding()
    except (OSError, ValueError, KeyError, RuntimeError) as exc:
        data = None
        failures.append({'gate': 'release_binding', 'error': str(exc)})
    for case in CASES if data else ():
        try:
            report = json.loads((evidence / case / 'report.json').read_text())
            cpu = json.loads((evidence / case / 'cpu202.json').read_text())
            binding.require(report['case'] == case and report['phase'] == 'passed', 'case not passed')
            binding.require(report['published_release'] == data, 'guest binding mismatch')
            binding.require(cpu['identity']['git_sha'] == SOURCE and cpu['identity']['version'] == data['version']
                            and cpu['binary_sha256'] == data['asset_sha256'], 'CPU identity mismatch')
            binding.require(cpu['cpu_flags'] and all(not (set(row) & {'avx', 'avx2', 'bmi1', 'bmi2'})
                                                    for row in cpu['cpu_flags']), 'CPU mask mismatch')
            if case in {'cutover', 'postmarker', 'postmarker-cli-recovery', 'migration68-repair-replay'}:
                binding.require(report['semantic']['complete_ledger'] == data['ledger'], 'full202 ledger mismatch')
            if case == 'cutover':
                runtime_receipt = runtime_component_receipt(evidence / case, report)
        except (OSError, EOFError, tarfile.TarError, zlib.error, ValueError, KeyError, TypeError, RuntimeError) as exc:
            failures.append({'case': case, 'error': str(exc)})
    result = {'format': 'phoenix-published202-hosted-summary-v1', 'status': 'pending',
              'full_qualification': False, 'published_lifecycle': not failures,
              'noavx_exact_binary': not failures, 'successor_runtime_delivery': False,
              'release_run': RELEASE_RUN, 'release_attempt': RELEASE_ATTEMPT,
              'release_binding_sha256': binding.digest(binding.BINDING) if data else None,
              'runtime_component_receipt': runtime_receipt,
              'runtime_blocker': RUNTIME_BLOCKER, 'failures': failures}
    evidence.mkdir(parents=True, exist_ok=True)
    (evidence / 'qualification-summary.json').write_text(json.dumps(result, indent=2) + '\n')
    summary = os.environ.get('GITHUB_STEP_SUMMARY')
    if summary:
        with open(summary, 'a') as output:
            output.write('## Published202 qualification: PENDING — not a full pass\n\n'
                         + RUNTIME_BLOCKER + '\n\n' + json.dumps(result, indent=2) + '\n')
    print(json.dumps(result, indent=2))
    return 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=('preflight', 'download', 'fixture-exporter', 'fixtures', 'render', 'summarize'))
    parser.add_argument('path', nargs='?', type=Path)
    args = parser.parse_args()
    if args.command == 'preflight':
        admission()
    elif args.command == 'download':
        download(args.path.resolve())
    elif args.command == 'fixture-exporter':
        fixture_exporter(args.path.resolve())
    elif args.command == 'fixtures':
        fixtures(args.path.resolve())
    elif args.command == 'render':
        with args.path.open('x') as output:
            output.write(render(admission()))
    else:
        return summarize(args.path)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
