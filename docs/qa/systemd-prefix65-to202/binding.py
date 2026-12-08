"""Offline release binding. No default candidate identity and no identity rebinding."""
from __future__ import annotations

import hashlib
import json
from pathlib import Path
import re

HERE = Path(__file__).resolve().parent
BINDING = HERE / 'release-binding.json'
ASSET = 'phoenix_ide-x86_64-unknown-linux-musl'
MODE = 'systemd_schema65_to202'
VERSIONS = [v for v in range(1, 203) if v not in {99, 154, 157}]


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def load(path=None):
    path = Path(path) if path is not None else BINDING
    require(path.is_file(), 'verified checked-in release-binding.json is required; release is not bound')
    data = json.loads(path.read_text())
    require(data.get('format') == 'phoenix-published-schema65-to202-v1', 'unsupported release binding')
    for key, length in [('git_sha', 40), ('asset_sha256', 64), ('registry_sha256', 64)]:
        require(re.fullmatch('[0-9a-f]{' + str(length) + '}', data.get(key, '')) is not None,
                'invalid binding ' + key)
    require(isinstance(data.get('version'), str) and data['version'] != '', 'missing release version')
    require(data.get('release_tag') == 'v' + data['version'], 'release tag/version mismatch')
    require(data.get('asset_name') == ASSET, 'wrong release asset')
    ledger = data.get('ledger')
    require(isinstance(ledger, list) and all(isinstance(row, list) and len(row) == 2
            and type(row[0]) is int and isinstance(row[1], str) and row[1] for row in ledger),
            'binding requires ordered version/name pairs')
    require([row[0] for row in ledger] == VERSIONS, 'binding is not the exact target202 interval')
    require(ledger[-1][1] == 'subagent_successor_parent_access', 'wrong migration202')
    require(isinstance(data.get('verification'), dict) and data['verification'].get('evidence'),
            'independent published-release verification evidence required')
    return data


def verify_helper(helper, data):
    expected = {'MODE': MODE, 'TAG': data['release_tag'], 'COMMIT': data['git_sha'],
                'VERSION': data['version'], 'ASSET_SHA256': data['asset_sha256'],
                'REGISTRY_SHA256': data['registry_sha256']}
    for suffix, value in expected.items():
        require(getattr(helper, 'PUBLISHED_SCHEMA65_TO202_' + suffix, None) == value,
                'production target202 helper contract is missing or differs: ' + suffix)


def registry(path, data):
    require(digest(path) == data['registry_sha256'], 'release registry hash mismatch')
    body = re.search(rb'const MIGRATIONS: &\[Migration\] = &\[(.*?)\n\];', Path(path).read_bytes(), re.S)
    require(body is not None, 'missing concrete migration registry')
    rows = [[int(v), n.decode()] for v, n in re.findall(
        rb'version:\s*(\d+),\s*name:\s*"([^"]+)"', body[1])]
    require(rows == data['ledger'], 'release registry differs from verified binding')
    return rows
