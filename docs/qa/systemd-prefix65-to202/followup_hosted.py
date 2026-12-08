#!/usr/bin/env python3
"""Hosted single-guest runtime follow-up; never replays lifecycle cases."""
from __future__ import annotations
import argparse, json
from pathlib import Path
import binding, hosted, transport

HERE = Path(__file__).resolve().parent
RUNTIME_FILE = 'docs/qa/systemd-prefix65-to202/runtime_followup.py'


def replace_once(text, before, after):
    binding.require(text.count(before) == 1, 'follow-up transport anchor drift: ' + before[:100])
    return text.replace(before, after, 1)


def render(data):
    # Isolated override: keep the shared transport renderer unchanged.
    original_files, original_recipe = transport.RUNTIME_FILES, transport.RECIPE_FILES
    transport.RUNTIME_FILES += (RUNTIME_FILE,)
    transport.RECIPE_FILES += ('runtime-source/' + RUNTIME_FILE,)
    try:
        text = hosted.render(data)
    finally:
        transport.RUNTIME_FILES, transport.RECIPE_FILES = original_files, original_recipe
    text = replace_once(text,
        'for case_name in cutover premarker postmarker postmarker-cli-recovery migration68-repair-replay postmarker-helper-tamper postmarker-config-tamper postmarker-lsof-unavailable; do',
        'for case_name in cutover; do')
    text = replace_once(text,
        "for name in ('state.json', 'report.json'):\n    path = root / name\n    if path.exists() and path.stat().st_size <= 2 * 1024 * 1024:\n        try:\n            data = json.loads(path.read_text())\n            print('PHOENIX_LIFECYCLE_' + ('REPORT' if name == 'report.json' else 'STATE') + '=' + json.dumps(data, sort_keys=True), flush=True)\n        except ValueError as exc:\n            print('PHOENIX_EXPORT_FAILURE=' + repr(exc), flush=True)",
        "runtime_report = root / 'runtime' / 'runtime-followup-evidence.json'\n"
        "if runtime_report.is_file() and runtime_report.stat().st_size <= 1024 * 1024:\n"
        "    data = json.loads(runtime_report.read_text())\n"
        "    print('PHOENIX_FOLLOWUP_REPORT=' + json.dumps(data, sort_keys=True), flush=True)")
    text = replace_once(text,
        'python3 /root/qa-inputs/guest_lifecycle.py start --case "$case_name" \\\n  --inputs /root/qa-inputs --helper /root/qa-inputs/helper.py \\\n  --controller-commit "$controller" --ack-disposable-guest',
        'if python3 /root/qa-inputs/runtime-source/docs/qa/systemd-prefix65-to202/runtime_followup.py '
        '--source65 /root/qa-inputs/schema65.sqlite '
        '--frozen201 /root/qa-inputs/frozen201-binary '
        '--candidate /root/qa-inputs/candidate-binary '
        '--data-dir /var/lib/phoenix-prefix65-qa/runtime '
        '--plan /root/qa-inputs/runtime-source/docs/qa/systemd-prefix65-to202/runtime-plan.json '
        '--binding /root/qa-inputs/release-binding.json; then :; '
        'else echo PHOENIX_FOLLOWUP_RUNNER_FAILED; fi')
    text = replace_once(text, 'phase=$(python3 - "$root/state.json"', 'phase=$(python3 - "$root/runtime/runtime-followup-evidence.json"')
    text = replace_once(text, "print(json.loads(pathlib.Path(sys.argv[1]).read_text()).get('phase', 'missing'))", "print('passed' if pathlib.Path(sys.argv[1]).is_file() else 'missing')")
    start = '  if ! python3 - "$case_dir" "$case_name" "$controller" "$result" "$helper_sha256" <<\'PY\''
    end = 'PY\n  then\n    all_passed=false\n  fi'
    validator = '''  if ! python3 - "$case_dir" "$case_name" "$controller" "$result" <<'PY'
import base64, gzip, hashlib, io, json, pathlib, tarfile, sys
path, case, controller, result = sys.argv[1:]
path = pathlib.Path(path)
lines = (path / 'serial-normalized.log').read_text(errors='replace').splitlines()
assert result == '0', 'QEMU timeout or failure: ' + result
assert not any('PHOENIX_EXPORT_FAILURE=' in line for line in lines), 'guest exporter failed'
frames = [line.split('=', 1)[1] for line in lines if line.startswith('PHOENIX_FOLLOWUP_REPORT=')]
assert len(frames) == 1, 'missing or duplicate runtime follow-up report frame'
report = json.loads(frames[0])
assert isinstance(report, dict), 'runtime report must be an object'
cpu = [json.loads(line.split('=', 1)[1]) for line in lines if line.startswith('PHOENIX_CPU202=')]
failures = [line for line in lines if line.startswith('PHOENIX_CPU202_FAILURE=')]
assert not failures and len(cpu) == 1, 'missing/failed noAVX CPU receipt'
assert cpu[0]['identity'].get('git_sha') == report.get('candidate_git_sha')
assert cpu[0]['binary_sha256'] == report.get('candidate_sha256')
assert cpu[0]['cpu_flags'] and all(not (set(row) & {'avx','avx2','bmi1','bmi2'}) for row in cpu[0]['cpu_flags']), 'CPU mask mismatch'
archives = [line.split('=', 1)[1] for line in lines if line.startswith('PHOENIX_RUNTIME_ARCHIVE=')]
assert len(archives) == 1, 'missing or duplicate runtime archive frame'
expected, encoded = archives[0].split(':', 1)
payload = base64.b64decode(encoded, validate=True)
assert len(payload) <= 16 * 1024 * 1024 and hashlib.sha256(payload).hexdigest() == expected, 'runtime archive digest/size mismatch'
with gzip.GzipFile(fileobj=io.BytesIO(payload)) as stream:
    unpacked = stream.read(64 * 1024 * 1024 + 1)
assert len(unpacked) <= 64 * 1024 * 1024, 'runtime archive expanded size exceeds bound'
evidence = None
with tarfile.open(fileobj=io.BytesIO(unpacked), mode='r:') as archive:
    seen = set()
    for index, member in enumerate(archive):
        assert index < 4096 and member.name not in seen, 'archive member count/duplicate violation'
        seen.add(member.name)
        name = pathlib.PurePosixPath(member.name)
        assert not name.is_absolute() and '..' not in name.parts, 'unsafe archive path'
        assert member.isfile() or member.isdir(), 'unsafe archive member type'
        if member.name == 'runtime-followup-evidence.json':
            assert member.isfile() and member.size <= 1024 * 1024
            evidence = json.load(archive.extractfile(member))
assert evidence == report, 'archive evidence differs from report frame'
(path / 'runtime-followup-evidence.json').write_text(json.dumps(report, sort_keys=True, indent=2) + '\\n')
(path / 'runtime-evidence.tar.gz').write_bytes(payload)
status = 'component_passed' if report.get('component_passed') is True else 'component_failed'
(path / 'runtime-followup-report.json').write_text(json.dumps({'status':status,'full_qualification':False,'report':report},sort_keys=True,indent=2)+'\\n')
assert report.get('component_passed') is True, 'runtime component did not pass'
assert report.get('full_qualification') is False, 'runtime follow-up cannot claim the full gate'
PY
  then
    all_passed=false
  fi'''
    binding.require(text.count(start) == 1 and text.count(end) == 1, 'historical report validator anchors drift')
    text = text[:text.index(start)] + validator + text[text.index(end) + len(end):]
    return text


def validate(evidence):
    failures = []
    try:
        data = hosted.checked_binding()
        receipt = json.loads((evidence / 'cutover/runtime-followup-report.json').read_text())
        binding.require(receipt.get('full_qualification') is False, 'full qualification must remain false')
        binding.require(receipt.get('status') == 'component_passed', 'runtime component failed')
        binding.require(receipt['report'].get('component_passed') is True, 'component receipt missing')
    except (OSError, ValueError, KeyError, RuntimeError) as error:
        data = None
        failures.append(str(error))
    result = {'format': 'phoenix-prefix65-runtime-followup-v1', 'status': 'pending',
              'runtime_component': not failures, 'full_qualification': False,
              'release_binding_sha256': binding.digest(binding.BINDING) if data else None,
              'failures': failures}
    evidence.mkdir(parents=True, exist_ok=True)
    (evidence / 'runtime-followup-summary.json').write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result, indent=2))
    return 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=('preflight','download','fixture-exporter','fixtures','render','summarize'))
    parser.add_argument('path', nargs='?', type=Path)
    args = parser.parse_args()
    if args.command == 'preflight': hosted.admission()
    elif args.command == 'download': hosted.download(args.path.resolve())
    elif args.command == 'fixture-exporter': hosted.fixture_exporter(args.path.resolve())
    elif args.command == 'fixtures': hosted.fixtures(args.path.resolve())
    elif args.command == 'render':
        with args.path.open('x') as output: output.write(render(hosted.admission()))
    else: return validate(args.path)
    return 0

if __name__ == '__main__':
    raise SystemExit(main())
