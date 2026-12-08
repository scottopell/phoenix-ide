#!/usr/bin/env python3
"""Render the immutable 201 KVM transport with narrowly bounded 202 substitutions.

Rendering is offline. Executing the rendered script needs separate authorization.
"""
from __future__ import annotations

import argparse
from pathlib import Path
import shlex

import binding

HERE = Path(__file__).resolve().parent
HISTORICAL = HERE.parent / 'systemd-prefix65-to201'

RUNTIME_FILES = (
    'docs/qa/systemd-prefix65-to202/runtime_guest.py',
    'docs/qa/systemd-prefix65-to202/runtime_journey.py',
    'docs/qa/systemd-prefix65-to202/runtime_probe.py',
    'docs/qa/systemd-prefix65-to202/runtime_fixture.sql',
    'docs/qa/systemd-prefix65-to202/runtime-plan.json',
    'docs/qa/systemd-prefix65-to202/binding.py',
    'docs/qa/systemd-prefix65-to202/release-binding.json',
    'docs/qa/systemd-prefix65-to202/receipts/runtime-source-f8aa3c735/fixture-manifest.json',
    'docs/qa/systemd-prefix65-to201/guest_lifecycle.py',
    'docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-build-manifest.json',
    'docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-metadata.json',
    'docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-sha256.txt',
    'docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-identity.txt',
    'docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-semantic-report.txt',
    'docs/qa/systemd-prefix65-to201/receipts/lifecycle-550f4a833/test-only-binding.json',
)

# These are the files hashed by the guest's published_recipe_sha256 receipt.
RECIPE_FILES = (
    'guest_lifecycle.py', 'binding.py', 'release-binding.json',
    'historical_guest_lifecycle.py', 'historical_guest_candidate_validate.py',
    'historical_fixture65_failure.py', 'historical_guest_socket_probe.py',
    'fixture65.py', 'fixture65_close.py',
) + tuple('runtime-source/' + name for name in RUNTIME_FILES) + ('frozen201-provenance.json',)
SOURCE_CLOSURE_CHECK = (
    "# BEGIN published source closure verification\n"
    "payload_rows = [line.split(maxsplit=1) for line in (path / 'payload.sha256').read_text().splitlines()]\n"
    "assert all(len(row) == 2 for row in payload_rows), 'malformed staged payload checksum receipt'\n"
    "payload_hashes = {name: digest for digest, name in payload_rows}\n"
    "assert len(payload_hashes) == len(payload_rows), 'duplicate staged payload checksum entry'\n"
    f"expected_recipe = {{name: payload_hashes['./' + name] for name in {RECIPE_FILES!r}}}\n"
    "assert report.get('release_binding_sha256') == expected_recipe['release-binding.json'], 'checked-in binding digest differs from staged payload'\n"
    "assert report.get('published_recipe_sha256') == expected_recipe, 'recipe closure differs from staged payload'\n"
    "# END published source closure verification\n"
)


RUNTIME_ARCHIVE_CHECK = """# BEGIN runtime archive verification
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
"""


def replace_once(text, before, after):
    binding.require(text.count(before) == 1, 'historical transport anchor drift: ' + before[:100])
    return text.replace(before, after, 1)


def section(text, begin, end, replacement):
    binding.require(text.count(begin) == 1 and text.count(end) == 1, 'historical section anchor drift')
    start, stop = text.index(begin), text.index(end)
    binding.require(start < stop, 'historical section order drift')
    return text[:start] + replacement + text[stop:]


def render(data):
    text = (HISTORICAL / 'kvm_lifecycle_probe.sh').read_text()
    text = replace_once(text, 'script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)',
                        'script_dir=' + shlex.quote(str(HERE)))
    text = replace_once(text,
        'for name in guest_lifecycle.py guest_candidate_validate.py fixture65.py fixture65_close.py guest_socket_probe.py fixture65_failure.py; do\n'
        '  install -m 600 "$script_dir/$name" "$payload/$name"\ndone',
        'for name in guest_lifecycle.py binding.py release-binding.json; do\n'
        '  install -m 600 "$script_dir/$name" "$payload/$name"\ndone\n'
        'for name in guest_lifecycle.py guest_candidate_validate.py guest_socket_probe.py fixture65_failure.py; do\n'
        '  install -m 600 "$script_dir/../systemd-prefix65-to201/$name" "$payload/historical_$name"\ndone\n'
        'for name in fixture65.py fixture65_close.py; do\n'
        '  install -m 600 "$script_dir/../systemd-prefix65-to201/$name" "$payload/$name"\ndone')
    runtime_stage = '\n'.join(
        'install -D -m 600 "$repo/' + name + '" "$payload/runtime-source/' + name + '"'
        for name in RUNTIME_FILES)
    text = replace_once(text, 'helper_sha256=$(sha256sum',
        runtime_stage + '\n'
        'install -m 700 "$candidate_dir/frozen201-binary" "$payload/frozen201-binary"\n'
        'install -m 600 "$candidate_dir/frozen201-provenance.json" "$payload/frozen201-provenance.json"\n'
        'helper_sha256=$(sha256sum')
    text = replace_once(text, 'chmod 700 /root/qa-inputs\n',
        'cp -R /mnt/runtime-source /root/qa-inputs/\n'
        'install -m 700 /mnt/frozen201-binary /root/qa-inputs/frozen201-binary\n'
        'install -m 600 /mnt/frozen201-provenance.json /root/qa-inputs/frozen201-provenance.json\n'
        'chmod 700 /root/qa-inputs\n')
    text = replace_once(text, 'chmod 600 /root/qa-inputs/*',
        'find /root/qa-inputs -type d -exec chmod 700 {} +\n'
        'find /root/qa-inputs -type f -exec chmod 600 {} +\n'
        'chmod 700 /root/qa-inputs/frozen201-binary')
    text = section(text, 'test_copy_expected_sha256=$(python3', 'sudo -n apt-get update',
        'python3 "$script_dir/prepare.py" "$candidate_dir" "$input_dir" "$payload" "$evidence_dir"\n')
    text = replace_once(text,
        'candidate-metadata.json,guest_lifecycle.py,guest_candidate_validate.py,fixture65.py,fixture65_close.py,guest_socket_probe.py,fixture65_failure.py,helper.py',
        'candidate-metadata.json,guest_lifecycle.py,binding.py,release-binding.json,historical_guest_lifecycle.py,'
        'historical_guest_candidate_validate.py,fixture65.py,fixture65_close.py,historical_guest_socket_probe.py,'
        'historical_fixture65_failure.py,helper.py')
    text = replace_once(text,
        "  printf 'candidate_commit=2da55e5c055614903922e43ead6c277839c1de60\\nartifact_run=47840947541\\n'",
        "  printf '%s\\n' " + shlex.quote('candidate_commit=' + data['git_sha']) + ' '
        + shlex.quote('published_release=' + data['release_tag']) + ' '
        + shlex.quote('candidate_sha256=' + data['asset_sha256']))
    text = replace_once(text, '"$helper_sha256" "$test_copy_expected_sha256" <<\'PY\'',
                        '"$helper_sha256" <<\'PY\'')
    text = replace_once(text,
        'path, case, controller, result, source_helper_sha256, expected_test_copy_sha256 = sys.argv[1:]',
        'path, case, controller, result, source_helper_sha256 = sys.argv[1:]')
    text = section(text, "        provenance = report.get('test_helper_provenance')",
                   "    if case == 'postmarker-cli-recovery':",
        "        assert 'test_helper_provenance' not in report, 'test identity rebound is forbidden'\n"
        "        cli = report.get('recovery_cli')\n"
        "        assert isinstance(cli, dict) and cli.get('helper_sha256') == source_helper_sha256\n"
        "        assert cli.get('returncode') == 0 and cli.get('stdout', '').strip() == 'committed'\n"
        "        argv = cli.get('argv')\n"
        "        assert isinstance(argv, list) and len(argv) == 5 and argv[1] == str(pathlib.Path(report['manifest']).parent / 'helper.py') and argv[2:] == ['recover-current', '--manifest', report['manifest']]\n")
    text = replace_once(text, '[v for v in range(1, 202) if v not in {99, 154, 157}]',
                        '[v for v in range(1, 203) if v not in {99, 154, 157}]')
    text = replace_once(text, "assert report['controller_commit'] == controller",
        "assert report['controller_commit'] == controller\n"
        "binding = json.loads((path.parent / 'published-release-binding.json').read_text())\n"
        "assert report.get('published_release') == binding, 'guest release identity mismatch'\n"
        + SOURCE_CLOSURE_CHECK)
    export_runtime = """import base64, hashlib, io, tarfile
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
"""
    text = replace_once(text, "for name in ('state.json', 'report.json'):",
                        export_runtime + "for name in ('state.json', 'report.json'):")
    text = replace_once(text, 'report = reports[0]\n',
                        'report = reports[0]\n' + RUNTIME_ARCHIVE_CHECK)
    binding.require('candidate_commit=2da55e5c' not in text and 'test_copy_expected_sha256' not in text,
                    'historical candidate rebound leaked into target202 transport')
    return text


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path, help='new shell script; rendering never executes it')
    args = parser.parse_args()
    with args.output.open('x') as output:
        output.write(render(binding.load()))
