#!/usr/bin/env python3
"""Destructive OFFLINE DISPOSABLE QEMU GUEST ONLY; never run on a deployment host.

This tests lifecycle, NOT production admission or release qualification. The
pinned 2da55 PR artifact is TEST INPUT ONLY, not the published RC38 candidate.
Only this process's imported helper has its published201 commit/hash rebound;
no helper source, installed admission policy, registry or lifecycle is rewritten.

Use a fresh guest overlay for EACH normal or fault-injection case. Parent
owns transport/CPU masking and must remove external networking/default routes.
Install python3 (3.10+), systemd, systemd-analyze, iproute2, lsof, useradd, and
real binary runtime dependencies OFFLINE. No VM/server is started by unit tests.

Place root-owned immutable inputs in a persistent private directory:
  candidate-binary       exact baseline-2da55 PR payload (not published RC38)
  predecessor-binary     exact published Linux v0.12.0 payload
  migrations.rs          exact candidate registry source (not a generated ledger)
  schema65.sqlite        exported populated synthetic historical65 database
  manifest.json          rehearse.py export manifest, synthetic_fixture=true
  candidate-metadata.json  guest_candidate_validate.py metadata for that fixture
Run this file from its root-owned checkout, retaining its sibling validators and
scripts/systemd_deploy_helper.py across reboot. Supply the actual controller
source commit; caller must verify it against the transported helper source.

Explicitly mark this disposable VM (not the host):
  echo phoenix-prefix65-disposable-qemu > /etc/phoenix-prefix65-disposable-guest
  python3 guest_lifecycle.py start --case premarker --inputs /root/qa-inputs \
    --controller-commit FULL_SHA --ack-disposable-guest
The command queues a persistent root systemd harness unit and returns. Poll
/var/lib/phoenix-prefix65-qa/state.json and report.json; inspect journalctl -u
phoenix-prefix65-qa. Reboot cases resume automatically on the NEXT real boot.
No report means no pass. Artifacts are never discarded. Ordinary helper errors
retain the helper's specified recovery behavior; reboot-request failure exits
without unwinding activation, retaining the durable interrupted state/fences.

premarker interrupts AFTER real install_candidate (backup/rehearsal complete,
no live marker), then restores ONLY unchanged predecessor. postmarker interrupts
AFTER real run_current_migration exits zero, before startup authorization; it
proves exact-target finalization without another migrate-only invocation. The
postmarker-helper-tamper, postmarker-config-tamper, and
postmarker-lsof-unavailable cases use the same completed-target reboot boundary,
then fault one retained input and require fenced current_forward_failed refusal.
They do not claim partial-migration replay or power-loss atomicity.
Python 3.10 can import this helper (no managed 3.13 requirement); SQLite version
and any schema-read incompatibility are reported, not bypassed.
"""
from __future__ import annotations

import argparse
import dataclasses
import importlib.util
import json
import os
from pathlib import Path
import pwd
import re
import shutil
import subprocess
import sys
import time
import uuid

ROOT = Path('/var/lib/phoenix-prefix65-qa')
STATE = ROOT / 'state.json'
UNIT = 'phoenix-prefix65-qa.service'
ACK = Path('/etc/phoenix-prefix65-disposable-guest')
ACK_TEXT = 'phoenix-prefix65-disposable-qemu'
CANDIDATE_COMMIT = '2da55e5c055614903922e43ead6c277839c1de60'
CANDIDATE_VERSION = '0.13.2-rc.38'
CANDIDATE_HASH = '8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704'
REGISTRY_HASH = '2ba4569ccc530a2f610e28f2299c182779287fbfaee1c2f77193db2bc2ba3cf0'
PREDECESSOR_HASH = '91f8fbc78024cae50142b3e9b3a9c7be30e7f700ccc8421e67556c108781293a'
PREDECESSOR_COMMIT = '1055d42c5c28e146676c789e6ddc8fb6486ecba9'
DB = Path('/var/lib/phoenix-ide/prod.db')
USER = 'phoenix-ide'
HEALTH = 'http://127.0.0.1:18031/api/version'
POSTMARKER_FAULTS = {
    'postmarker-helper-tamper': 'helper',
    'postmarker-config-tamper': 'config',
    'postmarker-lsof-unavailable': 'lsof',
}
CASES = ('cutover', 'premarker', 'postmarker', *POSTMARKER_FAULTS)


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(*args):
    return subprocess.run(args, check=True, capture_output=True, text=True, timeout=90)


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def bind_test_input(helper):
    """Rebind identity only on a private import; retain every lifecycle check."""
    helper.PUBLISHED_SCHEMA65_TO201_COMMIT = CANDIDATE_COMMIT
    helper.PUBLISHED_SCHEMA65_TO201_ASSET_SHA256 = CANDIDATE_HASH


def secure(path):
    require(path.is_absolute() and path.resolve(strict=True) == path, 'noncanonical path: ' + str(path))
    for node in (path, *path.parents):
        info = node.lstat()
        require(info.st_uid == 0 and not info.st_mode & 0o022, 'unsafe root-owned path: ' + str(node))
    require(path.is_file(), 'not a regular file: ' + str(path))


def guest_guard():
    require(sys.platform == 'linux' and os.geteuid() == 0, 'Linux guest root required')
    require(Path('/proc/1/comm').read_text().strip() == 'systemd', 'real systemd PID 1 required')
    require(run('systemd-detect-virt', '--vm').stdout.strip() in {'qemu', 'kvm'}, 'disposable QEMU VM required')
    secure(ACK)
    require(ACK.read_text().strip() == ACK_TEXT, 'missing explicit disposable-guest marker')
    for family in ('-4', '-6'):
        require(json.loads(run('ip', '-j', family, 'route', 'show', 'default').stdout) == [],
                'external default route present; parent must isolate guest networking')


def boot_id():
    return Path('/proc/sys/kernel/random/boot_id').read_text().strip()


def save(helper, state):
    helper.atomic_write(STATE, (json.dumps(state, sort_keys=True, indent=2) + '\n').encode())


def wrap_after_real(helper, name, checkpoint):
    """Checkpoint runs only after the real function has returned successfully."""
    real = getattr(helper, name)

    def wrapped(*args, **kwargs):
        result = real(*args, **kwargs)
        checkpoint(args[0])
        return result

    setattr(helper, name, wrapped)
    return real


def validate_inputs(helper, inputs):
    for name, expected in (('candidate-binary', CANDIDATE_HASH),
                           ('predecessor-binary', PREDECESSOR_HASH), ('migrations.rs', REGISTRY_HASH)):
        secure(inputs / name)
        require(helper.sha256(inputs / name) == expected, 'wrong pinned TEST INPUT: ' + name)
    for name in ('schema65.sqlite', 'manifest.json', 'candidate-metadata.json'):
        secure(inputs / name)
    exported = json.loads((inputs / 'manifest.json').read_text())
    metadata = json.loads((inputs / 'candidate-metadata.json').read_text())
    require(exported['format'] == 'phoenix-prefix65-guest-input-v1' and exported['synthetic_fixture'] is True,
            'only exported synthetic historical65 input allowed')
    require(exported['database']['file'] == 'schema65.sqlite', 'unexpected fixture path')
    require(helper.sha256(inputs / 'schema65.sqlite') == exported['database']['sha256'] == metadata['database_sha256'],
            'fixture hash mismatch')
    require(metadata['identity'] == {'git_sha': CANDIDATE_COMMIT, 'version': CANDIDATE_VERSION}
            and metadata['binary_sha256'] == CANDIDATE_HASH and metadata['registry_source_sha256'] == REGISTRY_HASH,
            'metadata does not bind exact PR TEST INPUT')
    require(helper.installed_runtime_identity(inputs / 'candidate-binary') == helper.Identity(CANDIDATE_VERSION, CANDIDATE_COMMIT),
            'candidate embedded identity mismatch')
    old = helper.installed_runtime_identity(inputs / 'predecessor-binary')
    require(old.version == '0.12.0' and old.git_sha in {PREDECESSOR_COMMIT, PREDECESSOR_COMMIT[:12]},
            'predecessor embedded identity mismatch')
    return metadata, old


def install_predecessor(helper, inputs, old):
    policy = helper.ValidationPolicy.production()
    # Fresh overlay only: never overwrite an existing deployment or unresolved run.
    for path in (*dataclasses.asdict(policy.targets).values(), str(policy.transaction_root.parent), str(DB)):
        require(not Path(path).exists() and not Path(path).is_symlink(), 'fresh overlay required: ' + path)
    for unit in (policy.targets.service, policy.targets.socket):
        require(not Path(unit + '.d').exists(), 'foreign drop-ins present')
    try:
        account = pwd.getpwnam(USER)
    except KeyError:
        run('useradd', '--system', '--home-dir', '/var/lib/phoenix-ide', '--shell', '/usr/sbin/nologin', USER)
        account = pwd.getpwnam(USER)
    helper.validate_service_user(USER)
    DB.parent.mkdir(mode=0o750, parents=True)
    os.chown(DB.parent, account.pw_uid, account.pw_gid)
    shutil.copyfile(inputs / 'schema65.sqlite', DB)
    DB.chmod(0o600)
    os.chown(DB, account.pw_uid, account.pw_gid)
    binary = Path(policy.targets.binary)
    binary.parent.mkdir(mode=0o755, parents=True, exist_ok=True)
    helper.atomic_write(binary, (inputs / 'predecessor-binary').read_bytes(), mode=0o755)
    environment = Path(policy.targets.environment)
    environment.parent.mkdir(mode=0o755, parents=True, exist_ok=True)
    helper.atomic_write(environment, f'PHOENIX_DB_PATH={DB}\nPHOENIX_TLS=off\nPHOENIX_PORT=18031\nHOME={DB.parent}\n'.encode(), mode=0o640)
    os.chown(environment, 0, account.pw_gid)
    helper.atomic_write(Path(policy.targets.service), (
        '[Unit]\nDescription=Phoenix historical65 disposable QA\nRequires=phoenix-ide.socket\nAfter=phoenix-ide.socket\n'
        f'[Service]\nType=simple\nUser={USER}\nEnvironmentFile={environment}\nExecStart={binary}\n'
        'TimeoutStopSec=45\n[Install]\nWantedBy=multi-user.target\n').encode(), mode=0o644)
    helper.atomic_write(Path(policy.targets.socket), (
        '[Unit]\nDescription=Phoenix disposable QA socket\n[Socket]\nListenStream=127.0.0.1:18031\n'
        'NoDelay=true\n[Install]\nWantedBy=sockets.target\n').encode(), mode=0o644)
    helper.atomic_write(Path(policy.targets.deployed_sha), (PREDECESSOR_COMMIT + '\n').encode())
    run('systemctl', 'daemon-reload')
    run('systemctl', 'enable', '--now', 'phoenix-ide.socket', 'phoenix-ide.service')
    deadline = time.monotonic() + 60
    while True:
        try:
            require(helper.fetch_identity(HEALTH) == old, 'predecessor health mismatch')
            break
        except Exception:
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.25)
    return policy


def stage(helper, state):
    inputs = Path(state['inputs'])
    metadata, old = validate_inputs(helper, inputs)
    policy = install_predecessor(helper, inputs, old)
    transaction_id = uuid.uuid4().hex
    transaction = policy.transaction_root / transaction_id
    sources = {'candidate-binary': inputs / 'candidate-binary', 'migrations.rs': inputs / 'migrations.rs',
               'helper.py': Path(state['helper']), 'candidate.service': Path(policy.targets.service),
               'candidate.socket': Path(policy.targets.socket), 'candidate.env': Path(policy.targets.environment)}
    def artifact(name):
        return helper.Artifact(str(transaction / name), helper.sha256(sources[name]))
    manifest = helper.Manifest(
        manifest_version=helper.PROTECTED_HANDOFF_PROTOCOL_VERSION, transaction_id=transaction_id,
        unit_name=policy.unit_name, service_user=USER, source_kind='published_release',
        source_commit=CANDIDATE_COMMIT, release_tag=helper.PUBLISHED_SCHEMA65_TO201_TAG,
        release_commit=CANDIDATE_COMMIT, expected=helper.Identity(CANDIDATE_VERSION, CANDIDATE_COMMIT),
        previous=old, expected_health_url=HEALTH, previous_health_url=HEALTH,
        candidate=helper.CandidateArtifacts(artifact('candidate-binary'), artifact('candidate.service'),
                                            artifact('candidate.socket'), artifact('candidate.env')),
        rollback=helper.RollbackArtifacts(*(helper.OptionalArtifact(None, None) for _ in range(4))),
        targets=policy.targets, status_path=str(policy.status_path), active_path=str(policy.active_path),
        activation_lock_path=str(policy.activation_lock_path), claim_lock_path=str(policy.claim_lock_path),
        previous_deployed_sha=PREDECESSOR_COMMIT, created_at=helper.utc_now(),
        mode=helper.PUBLISHED_SCHEMA65_TO201_MODE, controller_source_commit=state['controller_commit'],
        controller_helper=artifact('helper.py'), registry=artifact('migrations.rs'), database_path=str(DB),
        release_asset_name=helper.PROTECTED_ASSET_NAME, release_asset_sha256=CANDIDATE_HASH)
    raw_manifest = ROOT / 'input-manifest.json'
    helper.atomic_write(raw_manifest, json.dumps(dataclasses.asdict(manifest)).encode())
    sources['manifest.json'] = raw_manifest
    bundle = ROOT / 'bundle.json'
    helper.atomic_write(bundle, json.dumps({'transaction_id': transaction_id, 'files': [
        {'name': name, 'source': str(path), 'sha256': helper.sha256(path)} for name, path in sources.items()
    ]}).encode())
    path = helper.stage_handoff(bundle, helper.sha256(bundle), None, 0, policy)
    manifest = helper.Manifest.load(path)
    helper.validate_manifest(path, manifest, policy)
    require(helper.candidate_registry(manifest) == tuple(tuple(row) for row in metadata['ledger']), 'metadata/real registry mismatch')
    state.update(manifest=str(path), predecessor=dataclasses.asdict(old), phase='activating')
    save(helper, state)
    return manifest


def assert_fenced(helper, manifest):
    helper.verify_start_inhibit_files(manifest)
    ctl = helper.Systemctl(manifest)
    ctl.verify_protected_configuration()
    ctl.assert_inactive()
    attempts = {}
    for unit in (ctl.socket, ctl.service):
        result = ctl.command('start', unit, check=False)
        require(result.returncode != 0, 'manual start unexpectedly admitted: ' + unit)
        attempts[unit] = {'returncode': result.returncode, 'stdout': result.stdout, 'stderr': result.stderr}
        ctl.assert_inactive()
    status = helper.retained_status(manifest)
    require(status['state'] == 'activating', 'unexpected interrupted status')
    require(status['migration_started'] == helper.migration_marker_present(Path(manifest.candidate.binary.path).parent),
            'interrupted status/marker disagreement')
    return attempts


def checkpoint(helper, state, manifest):
    post = state['case'] == 'postmarker' or state['case'] in POSTMARKER_FAULTS
    require(helper.migration_marker_present(Path(state['manifest']).parent) == post, 'wrong marker boundary')
    ledger, digest = helper.database_evidence(DB)
    require(ledger == (helper.candidate_registry(manifest) if post else helper.source_prefix(manifest)), 'wrong checkpoint ledger')
    attempts = assert_fenced(helper, manifest)
    state.update(phase='awaiting-reboot', checkpoint_boot_id=boot_id(), checkpoint_digest=digest,
                 checkpoint_attempts=attempts, checkpoint_ledger=ledger)
    save(helper, state)
    os.sync()
    # Do not unwind activate(): its exception path would perform recovery before reboot.
    try:
        result = subprocess.run(['systemctl', '--no-block', 'reboot'], capture_output=True, text=True, timeout=30)
    except Exception:
        os._exit(75)
    if result.returncode:
        os._exit(75)
    time.sleep(90)
    os._exit(75)  # No reboot is a failure, never an emulated crash/recovery pass.


def sha256(path):
    import hashlib
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def retained_recovery_inputs(helper, manifest):
    root = Path(manifest.candidate.binary.path).parent
    files = ('migration_started', 'source.sqlite', 'source-proof.json', 'rehearsal.sqlite',
             'rehearsal-proof.json')
    return {name: sha256(root / name) for name in files}


def inject_postmarker_fault(helper, state, manifest):
    fault = POSTMARKER_FAULTS[state['case']]
    if fault == 'helper':
        path = Path(manifest.controller_helper.path)
        before = sha256(path)
        require(before == manifest.controller_helper.sha256,
                'retained controller helper was not intact before injected fault')
        with path.open('ab') as retained:
            retained.write(b'\n# disposable QA tamper\n')
        return {'kind': fault, 'path': str(path), 'before_sha256': before,
                'after_sha256': sha256(path), 'expected_sha256': manifest.controller_helper.sha256}
    if fault == 'config':
        path = Path(manifest.targets.environment)
        before = sha256(path)
        with path.open('ab') as environment:
            environment.write(b'\n# harmless disposable QA drift\n')
        return {'kind': fault, 'path': str(path), 'before_sha256': before,
                'after_sha256': sha256(path)}
    if fault == 'lsof':
        resolved = shutil.which('lsof')
        require(resolved is not None, 'guest lacks resolved lsof executable to fault')
        path = Path(resolved).resolve(strict=True)
        metadata = path.stat()
        require(path.is_file() and metadata.st_mode & 0o111, 'resolved lsof is not executable before fault')
        before_hash = sha256(path)
        path.chmod(metadata.st_mode & ~0o111)
        require(shutil.which('lsof') is None, 'another executable lsof remains discoverable')
        return {'kind': fault, 'path': str(path), 'before_mode': metadata.st_mode & 0o7777,
                'after_mode': path.stat().st_mode & 0o7777,
                'before_sha256': before_hash, 'after_sha256': sha256(path)}
    raise RuntimeError('unknown post-marker fault: ' + fault)


def require_refusal_diagnostic(kind, diagnostic):
    expected = {
        'helper': 'controller helper checksum mismatch',
        'config': 'protected installed configuration drift',
        'lsof': 'required lsof executable is unavailable',
    }[kind]
    require(isinstance(diagnostic, str) and expected in diagnostic.lower(),
            f'{kind} refusal diagnostic mismatch: {diagnostic!r}')


def resume_faulted_postmarker(helper, state, manifest):
    # Cross-boot checks happen before this function. Record evidence before the
    # single fault so refusal can prove it neither repaired nor released anything.
    helper.verify_rehearsal_proof(manifest)
    ctl = helper.Systemctl(manifest)
    evidence = helper.database_evidence(DB)
    baseline = {
        'claim': Path(manifest.active_path).read_bytes().decode(),
        'database_sha256': evidence[1],
        'ledger': [list(row) for row in evidence[0]],
        'marker_sha256': sha256(Path(state['manifest']).parent / 'migration_started'),
        'proof_sha256': retained_recovery_inputs(helper, manifest),
        'candidate_sha256': sha256(manifest.targets.binary),
        'deployed_sha': Path(manifest.targets.deployed_sha).read_text(),
        'inhibits': {str(path): {'sha256': sha256(path), 'mode': path.stat().st_mode & 0o7777}
                     for path in helper.start_inhibit_paths(manifest)},
    }
    require(evidence[0] == helper.candidate_registry(manifest), 'fault cases require completed target ledger')
    fault = inject_postmarker_fault(helper, state, manifest)
    migration_calls = []
    real_migration = helper.run_current_migration
    def count_migration(*args, **kwargs):
        migration_calls.append(True)
        return real_migration(*args, **kwargs)
    helper.run_current_migration = count_migration
    try:
        result = helper.recover_current_path(Path(state['manifest']), helper.ValidationPolicy.production())
    finally:
        helper.run_current_migration = real_migration
    require(result == 'current_forward_failed', 'fault did not refuse forward recovery: ' + repr(result))
    status = helper.retained_status(manifest)
    require(status['state'] == result and status['migration_started'] is True,
            'refusal durable state/marker flag mismatch')
    helper.verify_start_inhibit_files(manifest)
    ctl.verify_protected_configuration()
    ctl.assert_inactive()
    diagnostic = status.get('failure')
    require_refusal_diagnostic(fault['kind'], diagnostic)
    after_evidence = helper.database_evidence(DB)
    observed = ctl.inspect()
    require(not observed.service_active and not observed.socket_active and observed.main_pid == 0,
            'refusal did not leave both units stopped with MainPID 0')
    require(Path(manifest.active_path).read_bytes().decode() == baseline['claim']
            and baseline['claim'].strip() == manifest.transaction_id,
            'refusal changed or released exact active claim')
    inhibits = {str(path): {'sha256': sha256(path), 'mode': path.stat().st_mode & 0o7777}
                for path in helper.start_inhibit_paths(manifest)}
    require(inhibits == baseline['inhibits'], 'refusal changed transaction inhibits')
    after_proofs = retained_recovery_inputs(helper, manifest)
    require(after_proofs == baseline['proof_sha256'], 'refusal changed marker/backup/proof evidence')
    require(after_evidence[1] == baseline['database_sha256']
            and [list(row) for row in after_evidence[0]] == baseline['ledger'],
            'refusal changed database digest or ledger')
    require(sha256(manifest.targets.binary) == baseline['candidate_sha256'], 'refusal changed installed candidate')
    require(Path(manifest.targets.deployed_sha).read_text() == baseline['deployed_sha']
            and baseline['deployed_sha'].strip() == manifest.previous_deployed_sha,
            'refusal changed predecessor deployed SHA')
    require(not migration_calls, 'exact-target refusal reran migration')
    inhibit_paths = helper.start_inhibit_paths(manifest)
    require(len(inhibit_paths) == 2 and all(path.is_file() for path in inhibit_paths),
            'refusal removed a transaction inhibit')
    require(sha256(manifest.targets.binary) == CANDIDATE_HASH, 'installed candidate is not pinned test input')
    fault_after = sha256(fault['path']) if fault['kind'] != 'lsof' else Path(fault['path']).stat().st_mode & 0o7777
    expected_fault_after = fault['after_sha256'] if fault['kind'] != 'lsof' else fault['after_mode']
    require(fault_after == expected_fault_after, 'recovery silently repaired injected fault')
    if fault['kind'] == 'lsof':
        require(not fault_after & 0o111, 'lsof fault did not remove all executable mode bits')
        require(sha256(fault['path']) == fault['before_sha256'] == fault['after_sha256'],
                'lsof fault changed executable bytes')
    else:
        require(fault_after != fault['before_sha256'], 'fault did not alter retained bytes')
    state['recovery_refusal'] = {
        'fault': fault, 'result': result, 'diagnostic': diagnostic,
        'baseline': baseline,
        'claim': baseline['claim'], 'units': dataclasses.asdict(observed),
        'inhibits': inhibits, 'database_sha256': after_evidence[1],
        'ledger': [list(row) for row in after_evidence[0]],
        'marker_sha256': sha256(Path(state['manifest']).parent / 'migration_started'),
        'proof_sha256': after_proofs, 'candidate_sha256': sha256(manifest.targets.binary),
        'deployed_sha': Path(manifest.targets.deployed_sha).read_text(),
        'migration_reruns': len(migration_calls),
    }
    save(helper, state)
    return result


def resume_recovery(helper, state, manifest):
    require(boot_id() != state['checkpoint_boot_id'], 'actual guest reboot did not occur')
    state['recovery_boot_id'] = boot_id()
    post = state['case'] == 'postmarker' or state['case'] in POSTMARKER_FAULTS
    require(helper.migration_marker_present(Path(state['manifest']).parent) == post,
            'marker changed across reboot')
    state['reboot_attempts'] = assert_fenced(helper, manifest)
    ledger, digest = helper.database_evidence(DB)
    require(digest == state['checkpoint_digest'], 'database changed across fenced reboot')
    require([list(row) for row in ledger] == state['checkpoint_ledger'], 'ledger changed across reboot')
    save(helper, state)
    if state['case'] in POSTMARKER_FAULTS:
        return resume_faulted_postmarker(helper, state, manifest)
    if state['case'] == 'postmarker':
        def forbidden_migration(*args, **kwargs):
            raise AssertionError('exact-target finalization reran migration')
        helper.run_current_migration = forbidden_migration
    return helper.recover_current_path(Path(state['manifest']), helper.ValidationPolicy.production())


def finish(helper, state, manifest, result):
    pre = state['case'] == 'premarker'
    refused = state['case'] in POSTMARKER_FAULTS
    require(result == ('activation_failed_rolled_back' if pre else
                       'current_forward_failed' if refused else 'committed'), 'lifecycle failed: ' + result)
    if refused:
        refusal = state.get('recovery_refusal')
        require(isinstance(refusal, dict) and refusal['result'] == result,
                'missing expected-refusal receipt')
        report = {**state, 'phase': 'passed', 'result': result, 'final_boot_id': boot_id(),
                  'recovery_refusal': refusal, 'scope': 'TEST INPUT ONLY: real systemd recovery refusal',
                  'python': sys.version, 'sqlite': helper.sqlite3.sqlite_version}
        run('systemctl', 'disable', UNIT)
        helper.atomic_write(ROOT / 'report.json', (json.dumps(report, sort_keys=True, indent=2) + '\n').encode())
        state['phase'] = 'passed'
        save(helper, state)
        return
    expected = manifest.previous if pre else manifest.expected
    require(helper.fetch_identity(HEALTH) == expected, 'final health identity mismatch')
    require(helper.installed_runtime_identity(Path(manifest.targets.binary)) == expected, 'final installed identity mismatch')
    ctl = helper.Systemctl(manifest)
    observed = ctl.inspect()
    require(all((observed.service_active, observed.socket_active, observed.service_enabled, observed.socket_enabled)), 'both real units not active/enabled')
    require(Path(f'/proc/{observed.main_pid}/exe').stat().st_ino == Path(manifest.targets.binary).stat().st_ino,
            'systemd MainPID not running installed binary')
    require(Path(f'/proc/{observed.main_pid}').stat().st_uid == pwd.getpwnam(USER).pw_uid, 'wrong runtime uid')
    require(not any(path.exists() for path in helper.start_inhibit_paths(manifest)), 'inhibits not removed')
    require(helper.sha256(Path(manifest.targets.binary)) == (PREDECESSOR_HASH if pre else CANDIDATE_HASH), 'wrong final runtime bytes')
    source = helper.verify_snapshot_proof(manifest)
    helper.verify_rehearsal_proof(manifest)
    if pre:
        # A resumed server may legitimately write; stopped proof was checked before recovery.
        require(helper.database_evidence(DB)[0] == helper.source_prefix(manifest), 'predecessor migrated source')
        semantic = {'unchanged_offline_source': state['checkpoint_digest'] == source['source_digest']}
        require(semantic['unchanged_offline_source'], 'pre-marker source not unchanged')
    else:
        sys.path.insert(0, str(Path(__file__).parent))
        validator = load_module('prefix65_semantics', Path(__file__).with_name('guest_candidate_validate.py'))
        semantic = validator.validate(DB, json.loads((Path(state['inputs']) / 'candidate-metadata.json').read_text()))
    expected_sha = manifest.previous_deployed_sha if pre else CANDIDATE_COMMIT
    require(Path(manifest.targets.deployed_sha).read_text().strip() == expected_sha, 'deployed SHA mismatch')
    status = json.loads(Path(manifest.status_path).read_text())
    require(status['state'] == result, 'terminal durable status mismatch')
    if Path(manifest.active_path).exists():
        require(helper.release_claim(manifest), 'exact terminal claim not released')
    require(not Path(manifest.active_path).exists(), 'claim remains')
    report = {**state, 'phase': 'passed', 'result': result, 'final_boot_id': boot_id(),
              'systemd': dataclasses.asdict(observed), 'semantic': semantic, 'status': status,
              'scope': 'TEST INPUT ONLY: real systemd lifecycle, not production admission',
              'python': sys.version, 'sqlite': helper.sqlite3.sqlite_version}
    run('systemctl', 'disable', UNIT)
    helper.atomic_write(ROOT / 'report.json', (json.dumps(report, sort_keys=True, indent=2) + '\n').encode())
    state['phase'] = 'passed'
    save(helper, state)


def resume():
    guest_guard()
    secure(STATE)
    state = json.loads(STATE.read_text())
    secure(Path(state['helper']))
    secure(Path(__file__).resolve())
    helper = load_module('prefix65_test_controller', Path(state['helper']))
    require(helper.sha256(Path(__file__).resolve()) == state['harness_sha256'], 'harness changed across boot')
    require(helper.sha256(Path(state['helper'])) == state['helper_sha256'], 'controller changed across boot')
    bind_test_input(helper)
    try:
        validate_inputs(helper, Path(state['inputs']))
        if state['phase'] == 'new':
            manifest = stage(helper, state)
            if state['case'] != 'cutover':
                boundary = 'install_candidate' if state['case'] == 'premarker' else 'run_current_migration'
                wrap_after_real(helper, boundary, lambda m: checkpoint(helper, state, m))
            result = helper.activate(manifest)
        elif state['phase'] == 'awaiting-reboot':
            manifest = helper.Manifest.load(Path(state['manifest']))
            result = resume_recovery(helper, state, manifest)
        else:
            raise RuntimeError('not automatically resumable: ' + state['phase'])
        finish(helper, state, manifest, result)
    except Exception as exc:
        state.update(phase='failed', failure=repr(exc), failure_boot_id=boot_id(),
                     python=sys.version, sqlite=helper.sqlite3.sqlite_version)
        save(helper, state)
        raise


def start(args):
    guest_guard()
    require(args.ack_disposable_guest, 'explicit destructive guest acknowledgement required')
    require(re.fullmatch('[0-9a-f]{40}', args.controller_commit) is not None
            and args.controller_commit != CANDIDATE_COMMIT, 'separate full controller commit required')
    script = Path(__file__).resolve()
    helper_path = args.helper.resolve() if args.helper else script.parents[3] / 'scripts/systemd_deploy_helper.py'
    for path in (script, helper_path, Path(sys.executable).resolve()):
        secure(path)
        require(re.fullmatch(r'/[A-Za-z0-9_./-]+', str(path)) is not None, 'unsafe systemd ExecStart path')
    require(not ROOT.exists(), 'fresh guest overlay required; harness state already exists')
    require(not Path('/etc/systemd/system/' + UNIT).exists(), 'harness unit already exists')
    helper = load_module('prefix65_test_controller', helper_path)
    ROOT.mkdir(mode=0o700)
    save(helper, {'phase': 'new', 'case': args.case, 'inputs': str(args.inputs.resolve()),
                  'helper': str(helper_path), 'helper_sha256': helper.sha256(helper_path),
                  'harness_sha256': helper.sha256(script),
                  'controller_commit': args.controller_commit, 'initial_boot_id': boot_id()})
    helper.atomic_write(Path('/etc/systemd/system/' + UNIT), (
        '[Unit]\nDescription=TEST ONLY Phoenix prefix65 lifecycle\nAfter=network.target phoenix-ide.service phoenix-ide.socket\n'
        f'[Service]\nType=oneshot\nExecStart={Path(sys.executable).resolve()} {script} resume\n'
        'TimeoutStartSec=3600\n[Install]\nWantedBy=multi-user.target\n').encode(), mode=0o644)
    run('systemctl', 'daemon-reload')
    run('systemctl', 'enable', UNIT)
    run('systemctl', '--no-block', 'start', UNIT)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest='command', required=True)
    p = commands.add_parser('start')
    p.add_argument('--case', choices=CASES, required=True)
    p.add_argument('--inputs', type=Path, required=True)
    p.add_argument('--helper', type=Path)
    p.add_argument('--controller-commit', required=True)
    p.add_argument('--ack-disposable-guest', action='store_true')
    commands.add_parser('resume')
    args = parser.parse_args()
    start(args) if args.command == 'start' else resume()


if __name__ == '__main__':
    main()
