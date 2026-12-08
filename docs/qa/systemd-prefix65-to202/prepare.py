#!/usr/bin/env python3
"""Offline payload metadata preparation; never fetch or execute a candidate."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import shutil
import sqlite3

import binding

FIXTURE = {'conversation_id': 'fixture-conversation-65', 'message_id': 'fixture-user-message-65',
           'scope_id': 'fixture-work-scope-65', 'content': '{"text":"Historical prefix-65 migration fixture"}',
           'title': 'Prefix 65 conversation fixture'}


def prepare(candidate, inputs, payload, evidence, registry=None):
    data = binding.load()
    registry = registry or candidate / 'migrations.rs'
    rows = binding.registry(registry, data)
    binding.require(binding.digest(candidate / binding.ASSET) == data['asset_sha256'],
                    'candidate is not the verified published asset')
    exported = json.loads((inputs / 'manifest.json').read_text())
    binding.require(exported['format'] == 'phoenix-prefix65-guest-input-v1'
                    and exported['synthetic_fixture'] is True, 'synthetic prefix65 export required')
    binding.require(exported['database']['file'] == 'schema65.sqlite', 'wrong fixture filename')
    source_hash = binding.digest(inputs / 'schema65.sqlite')
    binding.require(exported['database']['sha256'] == source_hash, 'fixture hash mismatch')
    binding.require(exported['database']['ledger'] == [dict(version=v, name=n) for v, n in rows[:65]],
                    'exported ledger is not the exact release prefix65')
    with sqlite3.connect('file:' + str(inputs / 'schema65.sqlite') + '?mode=ro', uri=True) as db:
        binding.require(db.execute('SELECT version, name FROM _migrations ORDER BY version').fetchall()
                        == [tuple(row) for row in rows[:65]], 'fixture database prefix mismatch')
    metadata = {'identity': {'git_sha': data['git_sha'], 'version': data['version']},
                'target': 'x86_64-unknown-linux-musl', 'binary_sha256': data['asset_sha256'],
                'registry_source_sha256': data['registry_sha256'], 'ledger': rows,
                'database_sha256': source_hash, 'fixture': FIXTURE}
    shutil.copyfile(registry, payload / 'migrations.rs')
    shutil.copyfile(binding.BINDING, payload / 'release-binding.json')
    (payload / 'candidate-metadata.json').write_text(json.dumps(metadata, sort_keys=True) + '\n')
    (evidence / 'published-release-binding.json').write_text(json.dumps(data, sort_keys=True) + '\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('candidate', 'inputs', 'payload', 'evidence'):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    prepare(args.candidate, args.inputs, args.payload, args.evidence)
