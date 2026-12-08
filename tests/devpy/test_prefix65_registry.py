"""Exact registry admission without release downloads, builds, or guest execution."""
import hashlib
import importlib.util
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch


FIXTURES = Path(__file__).resolve().parents[2] / "docs/qa/systemd-prefix65-to201"
sys.path.insert(0, str(FIXTURES))
try:
    spec = importlib.util.spec_from_file_location("prefix65_registry_rehearse", FIXTURES / "rehearse.py")
    rehearse = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(rehearse)
finally:
    sys.path.remove(str(FIXTURES))


def versions(tip):
    return [v for v in range(1, tip + 1) if v not in {99, 154, 157}]


def registry_source(sequence):
    return ("const MIGRATIONS: &[Migration] = &[\n" + "\n".join(
        f'    Migration {{ version: {v}, name: "migration_{v}" }},' for v in sequence
    ) + "\n];").encode()


class RegistryTests(unittest.TestCase):
    def registry(self, sequence, commit="HEAD", **kwargs):
        source = registry_source(sequence)
        with patch.object(rehearse.subprocess, "run", return_value=SimpleNamespace(stdout=source)) as git:
            result = rehearse.registry(commit, **kwargs)
        self.assertEqual(git.call_args.args[0],
                         ["git", "show", f"{commit}:crates/phoenix-db/src/migrations.rs"])
        self.assertEqual(result, ([(v, f"migration_{v}") for v in sequence], hashlib.sha256(source).hexdigest()))
        return result

    def test_historical_prefix65_remains_exact(self):
        self.registry(versions(65), rehearse.OLD_COMMIT)
        with self.assertRaisesRegex(RuntimeError, "unexpected source registry versions"):
            self.registry(versions(66), rehearse.OLD_COMMIT)

    def test_frozen201_default_and_explicit_contract(self):
        self.registry(versions(201))
        self.registry(versions(201), expected_tip=201)
        with self.assertRaisesRegex(RuntimeError, "expected exact tip 201"):
            self.registry(versions(202))

    def test_source202_requires_explicit_tip_and_preserves_hash(self):
        self.registry(versions(202), expected_tip=202)
        for actual_tip, expected_tip in ((201, 202), (202, 201), (203, 202), (200, 201)):
            with self.subTest(actual_tip=actual_tip, expected_tip=expected_tip):
                with self.assertRaisesRegex(RuntimeError, "unexpected source registry versions"):
                    self.registry(versions(actual_tip), expected_tip=expected_tip)

    def test_exact_sequence_rejects_wrong_gaps_duplicates_and_order(self):
        for tip in (201, 202):
            exact = versions(tip)
            bad_sequences = [
                [v for v in exact if v != 100],
                sorted(exact + [99]),
                sorted(exact + [154]),
                sorted(exact + [157]),
                exact + [tip],
                exact[:1] + [3, 2] + exact[3:],
            ]
            for sequence in bad_sequences:
                with self.subTest(tip=tip, sequence=sequence):
                    with self.assertRaisesRegex(RuntimeError, "unexpected source registry versions"):
                        self.registry(sequence, expected_tip=tip)

    def test_source_contract_cannot_become_a_moving_interval(self):
        for tip in (65, 200, 203, 0, -1, "202", True):
            with self.subTest(tip=tip), patch.object(rehearse.subprocess, "run") as git:
                with self.assertRaisesRegex(RuntimeError, "fixed 201 or 202 contract"):
                    rehearse.registry("HEAD", expected_tip=tip)
                git.assert_not_called()

    def test_pinned_release_digest_is_not_relaxed(self):
        with self.assertRaisesRegex(RuntimeError, "candidate registry source digest mismatch"):
            self.registry(versions(201), rehearse.NEW_COMMIT)

    def test_pinned_historical_tip_cannot_be_reinterpreted(self):
        for commit in (rehearse.OLD_COMMIT, rehearse.NEW_COMMIT):
            with self.subTest(commit=commit):
                with self.assertRaisesRegex(RuntimeError, "differs from pinned historical registry"):
                    rehearse.registry(commit, expected_tip=202)

    def test_pinned201_checks_digest_and_exact_sequence(self):
        pinned_digest = "2ba4569ccc530a2f610e28f2299c182779287fbfaee1c2f77193db2bc2ba3cf0"
        with patch.object(rehearse.hashlib, "sha256", return_value=SimpleNamespace(hexdigest=lambda: pinned_digest)):
            self.registry(versions(201), rehearse.NEW_COMMIT)
            with self.assertRaisesRegex(RuntimeError, "unexpected source registry versions"):
                self.registry(versions(202), rehearse.NEW_COMMIT)


if __name__ == "__main__":
    unittest.main()
