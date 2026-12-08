#!/usr/bin/env python3
"""Hosted rc39 orchestration. Never dispatches CI; runtime qualification stays pending."""
from __future__ import annotations

import argparse
import base64
from contextlib import closing
import sqlite3
import importlib.util
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile

import binding
import transport

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
SOURCE = '259791e33667eccdebf741d3d3f7ffdf54b77a09'
TAG = 'v0.13.2-rc.39'
RELEASE_RUN = 47967451269
RELEASE_ATTEMPT = 2
ASSETS = (binding.ASSET, binding.ASSET + '-debug', 'SHA256SUMS')
CASES = ('cutover', 'premarker', 'postmarker', 'postmarker-cli-recovery',
         'migration68-repair-replay', 'postmarker-helper-tamper',
         'postmarker-config-tamper', 'postmarker-lsof-unavailable')
RUNTIME_BLOCKER = ('No integrated genuine201 benign parent/child/successor fixture with authentic '
                   'migration provenance, candidate reopen/provider continuation, exact-origin retry '
                   'deduplication and foreign/scope/archive refusal receipts. runtime_probe.py is '
                   'component-only and cannot establish full qualification.')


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
    """Create source65 using only the frozen predecessor; never execute rc38/PR input."""
    data = admission()
    sys.path.insert(0, str(HERE.parent / 'systemd-prefix65-to201'))
    import rehearse
    destination.mkdir(mode=0o700, parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='published202-fixture-') as temporary:
        root = Path(temporary)
        record = rehearse.fetch_asset(rehearse.OLD_TAG, rehearse.LINUX_ASSET, root / 'old',
                                      rehearse.OLD_LINUX_SHA256, rehearse.OLD_LINUX_SIZE)
        binary = root / 'old' / rehearse.LINUX_ASSET
        source = root / 'source65.sqlite'
        db = destination / 'schema65.sqlite'
        env = rehearse.isolated_env(root / 'environment', source)
        identity = fixture_subprocess(destination, 'historical_identity', rehearse.assert_identity,
                                      binary, env, rehearse.OLD_IDENTITY)
        ledger, registry_sha = rehearse.registry(rehearse.OLD_COMMIT)
        binding.require([list(row) for row in ledger] == data['ledger'][:65], 'prefix65 registry disagreement')
        fixture_subprocess(destination, 'historical_migration', rehearse.run,
                           [str(binary), '--migrate-only'], env=env, cwd=root)
        rehearse.populate_fixture(source, ledger)
        database_sha256 = export_fixture(source, db, ledger)
        shutil.copyfile(binary, destination / 'phoenix_ide_old')
        (destination / 'phoenix_ide_old').chmod(0o700)
        manifest = {'format': 'phoenix-prefix65-guest-input-v1', 'synthetic_fixture': True,
                    'source_commit': run('git', 'rev-parse', 'HEAD', cwd=ROOT, text=True).strip(),
                    'releases': {'phoenix_ide_old': dict(record, build_identity=json.loads(identity))},
                    'database': {'file': db.name, 'sha256': database_sha256,
                                 'ledger': [dict(version=v, name=n) for v, n in ledger]},
                    'historical_registry_sha256': registry_sha,
                    'fixture_source_sha256': {name: binding.digest(Path(rehearse.__file__).with_name(name))
                                             for name in ('rehearse.py', 'fixture65.py', 'fixture65_close.py',
                                                          'fixture65_failure.py')}}
        (destination / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
        (destination / 'manifest.json').chmod(0o600)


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


def summarize(evidence):
    """Validate partial receipts, but deliberately return pending even if all pass."""
    failures = []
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
        except (OSError, ValueError, KeyError, TypeError, RuntimeError) as exc:
            failures.append({'case': case, 'error': str(exc)})
    result = {'format': 'phoenix-published202-hosted-summary-v1', 'status': 'pending',
              'full_qualification': False, 'published_lifecycle': not failures,
              'noavx_exact_binary': not failures, 'successor_runtime_delivery': False,
              'release_run': RELEASE_RUN, 'release_attempt': RELEASE_ATTEMPT,
              'release_binding_sha256': binding.digest(binding.BINDING) if data else None,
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
    parser.add_argument('command', choices=('preflight', 'download', 'fixtures', 'render', 'summarize'))
    parser.add_argument('path', nargs='?', type=Path)
    args = parser.parse_args()
    if args.command == 'preflight':
        admission()
    elif args.command == 'download':
        download(args.path.resolve())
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
