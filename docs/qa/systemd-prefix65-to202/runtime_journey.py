#!/usr/bin/env python3
"""Guarded synthetic guest component journey; never a full runtime qualification.

Source65 authenticity remains caller-bound. No VM/systemd management, exact-origin
retry, or foreign/scope/archive refusal qualification is performed here.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time

import binding
import runtime_guest as guest
import runtime_probe as probe

HERE = Path(__file__).resolve().parent
FINAL_TEXT = 'Synthetic continuation delivery observed.'


def environment(data_dir, provider_port, api_port):
    """Construct from nothing: no inherited credentials, proxies or integrations."""
    return {
        'PATH': '/usr/sbin:/usr/bin:/sbin:/bin', 'HOME': str(data_dir / 'home'),
        'XDG_CONFIG_HOME': str(data_dir / 'config'), 'XDG_DATA_HOME': str(data_dir / 'xdg-data'),
        'PHOENIX_DATA_DIR': str(data_dir), 'PHOENIX_DB_PATH': str(data_dir / 'runtime.sqlite'),
        'PHOENIX_BIND_ADDR': '127.0.0.1', 'PHOENIX_PORT': str(api_port), 'PHOENIX_TLS': 'off',
        'ANTHROPIC_API_KEY': 'synthetic-runtime-probe-not-a-credential',
        'ANTHROPIC_BASE_URL': f'http://127.0.0.1:{provider_port}/v1/messages',
    }


def start(argv, data_dir, env, label, children, evidence):
    with probe.private_output(data_dir / (label + '.stdout')) as out:
        with probe.private_output(data_dir / (label + '.stderr')) as err:
            child = subprocess.Popen(argv, cwd=data_dir, env=env, stdin=subprocess.DEVNULL,
                                     stdout=out, stderr=err)
    children.append(child)
    evidence.setdefault('processes', []).append({'label': label, 'pid': child.pid, 'argv': argv})
    return child


def stop(child):
    if child.poll() is None:
        child.terminate()
    # Never SIGKILL or signal a discovered PID. A timeout is an operator-visible failure.
    child.wait(timeout=15)


def wait_for(check, children, timeout):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        for child in children:
            probe.require(child.poll() is None, f'owned child {child.pid} exited: {child.returncode}')
        try:
            return check()
        except (RuntimeError, ConnectionError, FileNotFoundError) as error:
            last = error
        time.sleep(0.1)
    raise RuntimeError(f'bounded journey wait timed out: {last}')


def tcp_ready(port):
    # Connect/close only: never consume a deterministic provider HTTP request.
    with socket.create_connection(('127.0.0.1', port), timeout=0.2):
        return True


def provider_records(path, plan=None):
    probe.require(path.exists(), 'provider log not yet created')
    payload = path.read_text()
    probe.require(not payload or payload.endswith('\n'), 'provider log write in progress')
    records = []
    discovery = {'event': 'model_discovery', 'method': 'GET', 'path': '/v1/models',
                 'models': [probe.catalog_model(plan or {})]}
    for line in payload.splitlines():
        record = json.loads(line)
        if record == discovery:
            continue
        probe.require(isinstance(record, dict)
                      and set(record) == {'step', 'request', 'method', 'path'}
                      and type(record['step']) is int
                      and isinstance(record['request'], dict)
                      and record['method'] == 'POST' and record['path'] == '/v1/messages',
                      'unexpected or unsuccessful provider record')
        probe.require(record['request'].get('model') == probe.catalog_model(plan or {})
                      and record['request'].get('stream') is True,
                      'unexpected inference model/stream')
        records.append(record)
    probe.require(len(records) == 3 and [r['step'] for r in records] == [1, 2, 3],
                  'expected exactly three successful provider requests')
    return records


def final_state(database, plan):
    with probe.read_db(database) as db:
        row = db.execute('SELECT state_kind,state FROM conversations WHERE id=?',
                         (plan['successor'],)).fetchone()
        probe.require(row and row['state_kind'] == 'idle' and json.loads(row['state'])['type'] == 'idle',
                      'successor is not durably idle')
        matches = []
        for message in db.execute("SELECT message_id,content FROM messages WHERE conversation_id=? AND message_type='agent'",
                                  (plan['successor'],)):
            blocks = json.loads(message['content'])
            if any(b.get('type') == 'text' and b.get('text') == FINAL_TEXT for b in blocks):
                matches.append(message['message_id'])
        probe.require(len(matches) == 1, 'exact provider final text not durably stored once')
        return {'final_message_id': matches[0], 'state': 'idle', 'text': FINAL_TEXT}


def completed(database, plan, log):
    records = provider_records(log, plan)
    return {'provider_requests': records, 'delivery': probe.delivery(database, plan),
            'final': final_state(database, plan)}


def journey(source65, frozen201, candidate, data_dir, plan_path, binding_path,
            *, provider_port=19081, api_port=19082, timeout=60, settle_seconds=2):
    # Must precede path writes, fixture work, network operations and subprocesses.
    guest.guest_guard()
    probe.require(0 < provider_port < 65536 and 0 < api_port < 65536 and provider_port != api_port,
                  'distinct valid provider/API ports required')
    probe.require(0 < timeout <= 300 and 0 < settle_seconds <= 30, 'bounded positive waits required')
    data_dir = Path(data_dir)
    probe.require(data_dir.is_absolute() and data_dir == data_dir.resolve() and not data_dir.exists(),
                  'fresh canonical private data directory required')
    candidate = Path(candidate).resolve(strict=True)
    approved = binding.load(binding_path)
    probe.require(candidate.is_file() and os.access(candidate, os.X_OK)
                  and binding.digest(candidate) == approved['asset_sha256'], 'exact approved candidate required')
    plan_path = Path(plan_path).resolve(strict=True)
    binding_path = Path(binding_path).resolve(strict=True)
    plan = probe.plan_load(plan_path)
    env = environment(data_dir, provider_port, api_port)
    database, log = data_dir / 'runtime.sqlite', data_dir / 'provider.jsonl'
    receipt = data_dir / 'synthetic-fixture-receipt.json'
    children, errors = [], []
    evidence = {'format': 'phoenix-runtime-journey-component-v1', 'component_passed': False,
                'scope': 'synthetic component only; source65 provenance remains caller-bound',
                'qualification': {'successor_runtime_delivery': False, 'exact_origin_retry': False,
                                  'foreign_scope_archive_runtime_refusals': False},
                'candidate': {'path': str(candidate), 'sha256': approved['asset_sha256']}}
    try:
        evidence['fixture'] = guest.export_fixture(source65, frozen201, data_dir, plan_path,
                                                   HERE / 'runtime_fixture.sql', binding_path)
        before = probe.snapshot(database, approved['ledger'][:-1])
        guest.private_write(data_dir / 'snapshot201.json', json.dumps(before, sort_keys=True).encode())
        for number in (1, 2):
            child = start([str(candidate), '--migrate-only'], data_dir, env,
                          f'candidate-migrate-{number}', children, evidence)
            code = child.wait(timeout=180)
            probe.require(code == 0, f'candidate migration pass {number} failed: {code}')
            after = probe.compare_migration(database, before, approved['ledger'])
            if number == 1:
                first = after
            else:
                probe.require(after == first, 'second migration pass changed the database')
            evidence[f'migration_pass_{number}'] = {'returncode': code, 'preserved': True}
        provider = start([sys.executable, str(HERE / 'runtime_probe.py'), '--binding', str(binding_path),
                          'provider', str(plan_path), str(log), '--port', str(provider_port),
                          '--database', str(database), '--data-dir', str(data_dir),
                          '--fixture-receipt', str(receipt)], data_dir, env, 'provider', children, evidence)
        wait_for(lambda: tcp_ready(provider_port), [provider], timeout)
        url = f'http://127.0.0.1:{api_port}'
        server = start([str(candidate)], data_dir, env, 'candidate-first', children, evidence)
        evidence['first_identity'] = wait_for(
            lambda: probe.process_check(server.pid, database, url, approved), [provider, server], timeout)
        evidence['drive'] = probe.drive(database, plan, url, server.pid, approved,
                                       data_dir=data_dir, receipt=receipt, timeout=timeout)
        observed = wait_for(lambda: completed(database, plan, log), [provider, server], timeout)
        evidence['before_reopen'] = observed
        stop(server)
        server = start([str(candidate)], data_dir, env, 'candidate-reopened', children, evidence)
        evidence['reopened_identity'] = wait_for(
            lambda: probe.process_check(server.pid, database, url, approved), [provider, server], timeout)
        deadline = time.monotonic() + settle_seconds
        while True:
            probe.require(provider.poll() is None and server.poll() is None, 'owned process exited after reopen')
            reopened = completed(database, plan, log)
            probe.require(reopened == observed, 'delivery identities, final text or provider requests changed on reopen')
            if time.monotonic() >= deadline:
                break
            time.sleep(0.1)
        evidence['after_reopen'] = reopened
        stop(server)
        stop(provider)
        probe.require(completed(database, plan, log) == observed, 'durable result changed during shutdown')
        evidence['component_passed'] = True
    except BaseException as error:
        errors.append(error)
    finally:
        for child in reversed(children):
            try:
                stop(child)
            except BaseException as error:
                errors.append(error)
        evidence['errors'] = [f'{type(e).__name__}: {e}' for e in errors]
        evidence['component_passed'] = evidence['component_passed'] and not errors
        for record, child in zip(evidence.get('processes', []), children):
            record['returncode'] = child.poll()
        if data_dir.is_dir():
            try:
                guest.private_write(data_dir / 'runtime-journey-evidence.json',
                                    json.dumps(evidence, sort_keys=True, indent=2).encode() + b'\n')
            except BaseException as error:
                errors.append(error)
    if errors:
        details = '; '.join(f'{type(error).__name__}: {error}' for error in errors)
        raise RuntimeError(f'runtime journey component failed; inspect private evidence: {details}') from errors[0]
    return evidence


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('source65', 'frozen201', 'candidate', 'data-dir', 'plan'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--binding', type=Path, default=HERE / 'release-binding.json')
    parser.add_argument('--provider-port', type=int, default=19081)
    parser.add_argument('--api-port', type=int, default=19082)
    args = parser.parse_args()
    print(json.dumps(journey(args.source65, args.frozen201, args.candidate, args.data_dir,
                             args.plan, args.binding, provider_port=args.provider_port,
                             api_port=args.api_port), sort_keys=True))


if __name__ == '__main__':
    main()
