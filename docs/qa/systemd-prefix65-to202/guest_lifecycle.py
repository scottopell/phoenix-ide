#!/usr/bin/env python3
"""Published target202 adapter over the unchanged eight-case historical lifecycle."""
from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import sys

import binding

HERE = Path(__file__).resolve().parent
HISTORICAL = HERE.parent / 'systemd-prefix65-to201'


def historical(name):
    bundled = HERE / ('historical_' + name)
    return bundled if bundled.is_file() else HISTORICAL / name


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    value = importlib.util.module_from_spec(spec)
    sys.modules[name] = value
    spec.loader.exec_module(value)
    return value


class ManifestInputs:
    """Adapt only the historical manifest constructor's tag/mode lookups."""
    def __init__(self, helper):
        self.helper = helper

    def __getattr__(self, name):
        if name in {'PUBLISHED_SCHEMA65_TO201_TAG', 'PUBLISHED_SCHEMA65_TO201_MODE'}:
            return getattr(self.helper, name.replace('TO201', 'TO202'))
        return getattr(self.helper, name)


def configure(data):
    legacy = module('published202_historical_lifecycle', historical('guest_lifecycle.py'))
    original_load = legacy.load_module
    original_start = legacy.start
    original_stage = legacy.stage
    original_validate = legacy.validate_inputs
    original_finish = legacy.finish
    original_save = legacy.save
    original_resume = legacy.resume
    legacy.__file__ = str(HERE / 'guest_lifecycle.py')
    legacy.CANDIDATE_COMMIT = data['git_sha']
    legacy.CANDIDATE_VERSION = data['version']
    legacy.CANDIDATE_HASH = data['asset_sha256']
    legacy.REGISTRY_HASH = data['registry_sha256']

    def load_module(name, path):
        if Path(path).name in {'guest_candidate_validate.py', 'fixture65_failure.py', 'guest_socket_probe.py'}:
            path = historical(Path(path).name)
        return original_load(name, path)

    def validate(helper, inputs):
        binding.verify_helper(helper, data)
        binding.require(json.loads((inputs / 'release-binding.json').read_text()) == data,
                        'guest release binding differs from checked-in controller binding')
        binding.registry(inputs / 'migrations.rs', data)
        metadata, old = original_validate(helper, inputs)
        binding.require(metadata['ledger'] == data['ledger'], 'metadata registry differs from binding')
        return metadata, old

    def start(args):
        legacy.guest_guard()
        source = args.helper.resolve() if args.helper else HERE.parents[2] / 'scripts/systemd_deploy_helper.py'
        legacy.secure(source)
        binding.verify_helper(original_load('published202_initial_helper', source), data)
        # The historical CLI cases materialize a test-rebound helper. All cases
        # here must retain the supplied production helper bytes unchanged.
        cases = legacy.CLI_RECOVERY_CASES
        legacy.CLI_RECOVERY_CASES = set()
        try:
            return original_start(args)
        finally:
            legacy.CLI_RECOVERY_CASES = cases

    def recipe_hashes():
        paths = (Path(__file__).resolve(), HERE / 'binding.py', HERE / 'release-binding.json',
                 historical('guest_lifecycle.py'), historical('guest_candidate_validate.py'),
                 historical('fixture65_failure.py'), historical('guest_socket_probe.py'),
                 HERE / 'fixture65.py', HERE / 'fixture65_close.py')
        for path in paths:
            legacy.secure(path)
        result = {str(path.name): binding.digest(path) for path in paths}
        runtime = HERE / 'runtime-source'
        extra = tuple(path for path in runtime.rglob('*') if path.is_file() and '__pycache__' not in path.parts)
        for path in extra + (HERE / 'frozen201-provenance.json',):
            legacy.secure(path)
            result[str(path.relative_to(HERE))] = binding.digest(path)
        return result

    def resume():
        legacy.guest_guard()
        legacy.secure(legacy.STATE)
        state = json.loads(legacy.STATE.read_text())
        binding.require(state.get('published_recipe_sha256') == recipe_hashes(),
                        'recipe changed before resume')
        return original_resume()

    def save(helper, state):
        hashes = recipe_hashes()
        if 'published_recipe_sha256' in state:
            binding.require(state['published_recipe_sha256'] == hashes, 'recipe changed across reboot')
        state['published_recipe_sha256'] = hashes
        state['release_binding_sha256'] = binding.digest(HERE / 'release-binding.json')
        return original_save(helper, state)

    def finish(helper, state, manifest, result):
        binding.require('test_helper_provenance' not in state, 'identity-rebound helper is forbidden')
        if state['case'] == 'cutover':
            legacy.require(result == 'committed', 'runtime probe requires successful cutover')
            inputs = Path(state['inputs'])
            runtime_dir = inputs / 'runtime-source/docs/qa/systemd-prefix65-to202'
            sys.path.insert(0, str(runtime_dir))
            journey = module('published202_runtime_journey', runtime_dir / 'runtime_journey.py')
            (Path('/tmp') / 'phoenix-runtime-synthetic').mkdir(mode=0o700, exist_ok=False)
            provenance = json.loads((inputs / 'frozen201-provenance.json').read_text())
            legacy.require(provenance['binary_sha256'] == binding.digest(inputs / 'frozen201-binary'),
                           'fixture exporter transport digest mismatch')
            state['runtime_component'] = journey.journey(
                inputs / 'schema65.sqlite', inputs / 'frozen201-binary', inputs / 'candidate-binary',
                legacy.ROOT / 'runtime', runtime_dir / 'runtime-plan.json', runtime_dir / 'release-binding.json')
            legacy.require(state['runtime_component']['component_passed'], 'runtime component failed')
        state['published_release'] = data
        state['qualification'] = {'published_lifecycle': True, 'successor_runtime_delivery': False}
        state['scope'] = 'published target202 lifecycle; runtime successor delivery not qualified'
        if state['case'] in legacy.CLI_RECOVERY_CASES:
            binding.require(binding.digest(manifest.controller_helper.path) == state['helper_sha256'],
                            'retained CLI helper differs from original production helper')
        return original_finish(helper, state, manifest, result)

    legacy.load_module = load_module
    legacy.bind_test_input = lambda helper: binding.verify_helper(helper, data)
    legacy.materialize_test_helper = lambda *args: binding.require(False, 'helper rebinding forbidden')
    legacy.validate_inputs = validate
    legacy.start = start
    legacy.resume = resume
    legacy.stage = lambda helper, state: original_stage(ManifestInputs(helper), state)
    legacy.save = save
    legacy.finish = finish
    return legacy


def main():
    configure(binding.load()).main()


if __name__ == '__main__':
    main()
