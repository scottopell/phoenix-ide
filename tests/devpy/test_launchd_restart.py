import json
import os
import subprocess
import sys
import tempfile
import unittest
import importlib.util
from pathlib import Path
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


class RestartCommandTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.dev = load(ROOT / "dev.py", "phoenix_dev_launchd_restart_test")

    def _isolated_operation_paths(self, root: Path):
        restart = root / "restart"
        deploy = root / "deploy"
        return mock.patch.multiple(
            self.dev,
            LAUNCHD_INSTALL_DIR=root / "install",
            LAUNCHD_PLIST_PATH=root / "service.plist",
            PROD_SHA_PATH=root / "deployed.sha",
            LAUNCHD_RESTART_DIR=restart,
            LAUNCHD_RESTART_TRANSACTIONS_DIR=restart / "transactions",
            LAUNCHD_RESTART_ACTIVE_PATH=restart / "active",
            LAUNCHD_DEPLOY_DIR=deploy,
            LAUNCHD_DEPLOY_STATUS_PATH=deploy / "status.json",
            LAUNCHD_DEPLOY_ACTIVE_PATH=deploy / "active",
            LAUNCHD_DEPLOY_CLAIM_LOCK_PATH=deploy / "claim.lock",
            LAUNCHD_DEPLOY_LOCK_PATH=deploy / "activate.lock",
        )

    def test_atomic_json_write_fsyncs_file_and_containing_directory(self):
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "status.json"
            real_fsync = os.fsync

            with mock.patch.object(self.dev.os, "fsync", wraps=real_fsync) as fsync:
                self.dev._write_json_atomic(path, {"state": "committed"})

            self.assertEqual(2, fsync.call_count)
            self.assertEqual({"state": "committed"}, json.loads(path.read_text()))

    def test_durable_mkdir_fsyncs_new_ancestors_and_existing_parent(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            leaf = root / "restart" / "transactions" / "tx"

            with mock.patch.object(self.dev, "_fsync_directory") as fsync_directory:
                self.dev._mkdir_durable(leaf, mode=0o700)

            self.assertTrue(leaf.is_dir())
            self.assertEqual(
                [
                    mock.call(leaf),
                    mock.call(leaf.parent),
                    mock.call(leaf.parent.parent),
                    mock.call(root),
                ],
                fsync_directory.call_args_list,
            )

    def test_deploy_rejected_by_active_restart_is_durably_recorded(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)

            with self._isolated_operation_paths(root):
                self.dev.LAUNCHD_RESTART_DIR.mkdir(parents=True)
                self.dev.LAUNCHD_RESTART_ACTIVE_PATH.write_text("restart-owner\n")
                with mock.patch.object(
                    self.dev,
                    "_launchd_candidate_env",
                    return_value=({}, None),
                ), mock.patch.object(
                    self.dev,
                    "_preflight_prod_bind_auth",
                ), mock.patch.object(self.dev, "prod_build") as build:
                    with self.assertRaisesRegex(
                        self.dev.ActiveLaunchdRestart,
                        "restart-owner",
                    ):
                        self.dev.launchd_prod_deploy()

                rejection = json.loads(
                    self.dev.LAUNCHD_DEPLOY_STATUS_PATH.read_text()
                )
                self.assertEqual("rejected_concurrent", rejection["state"])
                self.assertEqual("local_head", rejection["source_kind"])
                self.assertIn("restart-owner", rejection["failure"])
                self.assertEqual(
                    "restart-owner\n",
                    self.dev.LAUNCHD_RESTART_ACTIVE_PATH.read_text(),
                )
                self.assertFalse(self.dev.LAUNCHD_DEPLOY_ACTIVE_PATH.exists())
                build.assert_not_called()

    def test_restart_status_uses_completion_chronology(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            transactions = root / "restart" / "transactions"
            owner = transactions / "owner"
            rejected = transactions / "rejected"
            owner.mkdir(parents=True)
            rejected.mkdir()
            (owner / "status.json").write_text(json.dumps({
                "transaction_id": "owner",
                "state": "committed",
                "created_at": "2026-01-01T00:00:00+00:00",
                "updated_at": "2026-01-01T00:00:03+00:00",
            }))
            (rejected / "status.json").write_text(json.dumps({
                "transaction_id": "rejected",
                "state": "rejected_concurrent",
                "created_at": "2026-01-01T00:00:01+00:00",
                "updated_at": "2026-01-01T00:00:02+00:00",
            }))

            with self._isolated_operation_paths(root), \
                 mock.patch("builtins.print") as output:
                self.dev._print_launchd_restart_status()

            rendered = " ".join(str(call) for call in output.call_args_list)
            self.assertIn("Last restart: committed (owner)", rendered)

    def test_restart_status_surfaces_active_claim_with_unreadable_status(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            transaction = root / "restart" / "transactions" / "owner"
            transaction.mkdir(parents=True)
            (transaction / "status.json").write_text("not-json\n")
            (root / "restart" / "active").write_text("owner\n")

            with self._isolated_operation_paths(root), \
                 mock.patch("builtins.print") as output:
                self.dev._print_launchd_restart_status()

            rendered = " ".join(str(call) for call in output.call_args_list)
            self.assertIn("Active restart: status unavailable (owner)", rendered)
            self.assertIn("UNRESOLVED", rendered)
            self.assertIn("confirm no helper is running", rendered)

    def test_launchctl_failure_is_not_reported_as_not_loaded(self):
        failure = subprocess.CompletedProcess(
            [],
            64,
            "",
            "launchctl domain temporarily unavailable",
        )
        with mock.patch.object(self.dev.subprocess, "run", return_value=failure):
            inspection = self.dev._inspect_launchd_job()

        self.assertIsInstance(inspection, self.dev.LaunchdJobInspectionFailed)
        self.assertEqual(64, inspection.exit_code)
        self.assertIn("temporarily unavailable", inspection.detail)

    def test_prod_status_surfaces_launchctl_failure_without_deploy_guidance(self):
        inspection = self.dev.LaunchdJobInspectionFailed(64, "permission denied")
        with mock.patch.object(self.dev, "_inspect_launchd_job", return_value=inspection), \
             mock.patch.object(self.dev, "_print_launchd_deploy_status"), \
             mock.patch.object(self.dev, "_print_launchd_restart_status"), \
             mock.patch("builtins.print") as output:
            self.dev.launchd_prod_status()

        rendered = " ".join(str(call) for call in output.call_args_list)
        self.assertIn("status unavailable", rendered)
        self.assertIn("permission denied", rendered)
        self.assertNotIn("prod deploy", rendered)

    def test_command_routes_launchd_without_touching_systemd_or_bare_linux(self):
        with mock.patch.object(self.dev, "detect_prod_env", return_value="launchd"), \
             mock.patch.object(self.dev, "launchd_prod_restart") as launchd, \
             mock.patch.object(self.dev, "prod_daemon_restart") as bare:
            self.dev.cmd_prod_restart()
        launchd.assert_called_once_with()
        bare.assert_not_called()

    def _installed_binary(self, root: Path) -> Path:
        binary = root / "install" / "phoenix-ide"
        binary.parent.mkdir(parents=True)
        binary.write_text("#!/bin/sh\n")
        return binary

    def _command_result(self, document, returncode=0, stderr=""):
        stdout = document if isinstance(document, str) else json.dumps(document)
        return subprocess.CompletedProcess([], returncode, stdout, stderr)

    def test_restart_delegates_to_the_installed_binary_without_build_env_or_checkout(self):
        success = {
            "schema_version": 1, "ok": True, "state": "prepared", "transaction_id": "tx-1",
            "status_path": "/x/status.json", "helper_label": "com.phoenix-ide.restart.tx-1",
            "previous_pid": 7, "expected": {"version": "2.0.0", "git_sha": "a" * 40}, "error": None,
        }
        with tempfile.TemporaryDirectory() as td, self._isolated_operation_paths(Path(td)):
            binary = self._installed_binary(Path(td))
            with mock.patch.object(self.dev.subprocess, "run", return_value=self._command_result(success)) as run, \
                 mock.patch.object(self.dev, "prod_build") as build, \
                 mock.patch.object(self.dev, "_load_env_file") as env_file, \
                 mock.patch("builtins.print") as output:
                self.dev.launchd_prod_restart()

        self.assertEqual(
            [str(binary), "launchd", "restart", "--json"], run.call_args.args[0]
        )
        self.assertEqual(1, run.call_count)
        build.assert_not_called()
        env_file.assert_not_called()
        rendered = " ".join(str(call) for call in output.call_args_list)
        self.assertIn("Restart handed to an independent launchd helper", rendered)
        self.assertIn("tx-1", rendered)
        self.assertIn("a" * 40, rendered)

    def test_concurrent_rejection_keeps_the_concurrent_operation_error(self):
        rejection = {
            "schema_version": 1, "ok": False, "state": "rejected_concurrent", "transaction_id": "tx-2",
            "status_path": "/x", "helper_label": None, "previous_pid": None, "expected": None,
            "error": {"code": "concurrent_operation", "message": "another launchd deployment (deploy-9) is active"},
        }
        with tempfile.TemporaryDirectory() as td, self._isolated_operation_paths(Path(td)):
            self._installed_binary(Path(td))
            with mock.patch.object(
                self.dev.subprocess, "run", return_value=self._command_result(rejection, returncode=1)
            ):
                with self.assertRaisesRegex(self.dev.ConcurrentLaunchdOperation, "deploy-9"):
                    self.dev.launchd_prod_restart()

    def test_other_rejections_report_the_structured_reason(self):
        rejection = {
            "schema_version": 1, "ok": False, "state": "precondition_failed", "transaction_id": "tx-3",
            "status_path": "/x", "helper_label": None, "previous_pid": None, "expected": None,
            "error": {"code": "not_socket_activated", "message": "runtime does not report launchd socket activation"},
        }
        with tempfile.TemporaryDirectory() as td, self._isolated_operation_paths(Path(td)):
            self._installed_binary(Path(td))
            with mock.patch.object(
                self.dev.subprocess, "run", return_value=self._command_result(rejection, returncode=1)
            ):
                with self.assertRaisesRegex(SystemExit, "precondition_failed.*socket activation"):
                    self.dev.launchd_prod_restart()

    def test_an_installed_binary_that_predates_native_restart_is_not_bypassed(self):
        with tempfile.TemporaryDirectory() as td, self._isolated_operation_paths(Path(td)):
            self._installed_binary(Path(td))
            result = self._command_result(
                "", returncode=1, stderr='Error: "usage: phoenix_ide [--migrate-only]"'
            )
            with mock.patch.object(self.dev.subprocess, "run", return_value=result), \
                 mock.patch.object(self.dev, "prod_build") as build:
                with self.assertRaisesRegex(SystemExit, "predates native restart.*prod deploy"):
                    self.dev.launchd_prod_restart()
            build.assert_not_called()

    def test_an_unusable_result_points_at_status_not_at_a_redeploy(self):
        with tempfile.TemporaryDirectory() as td, self._isolated_operation_paths(Path(td)):
            self._installed_binary(Path(td))
            for result in (
                self._command_result("", returncode=101, stderr="thread panicked"),
                self._command_result({"schema_version": 2, "ok": True}),
                self._command_result([1, 2]),
            ):
                with mock.patch.object(self.dev.subprocess, "run", return_value=result):
                    with self.assertRaisesRegex(SystemExit, "no usable restart result.*prod status"):
                        self.dev.launchd_prod_restart()

    def test_a_timed_out_command_asks_for_a_status_check(self):
        with tempfile.TemporaryDirectory() as td, self._isolated_operation_paths(Path(td)):
            self._installed_binary(Path(td))
            timeout = subprocess.TimeoutExpired(["phoenix-ide"], 300)
            with mock.patch.object(self.dev.subprocess, "run", side_effect=timeout) as run:
                with self.assertRaisesRegex(SystemExit, "did not finish.*prod status"):
                    self.dev.launchd_prod_restart()
            self.assertTrue(run.call_args.kwargs["start_new_session"])

    def test_restart_without_an_installed_binary_asks_for_a_deploy(self):
        with tempfile.TemporaryDirectory() as td, self._isolated_operation_paths(Path(td)):
            with mock.patch.object(self.dev.subprocess, "run") as run:
                with self.assertRaisesRegex(SystemExit, "no complete launchd production installation"):
                    self.dev.launchd_prod_restart()
            run.assert_not_called()

    def test_checkout_helper_script_is_retired(self):
        self.assertFalse((ROOT / "scripts" / "launchd_restart_helper.py").exists())
        self.assertFalse(hasattr(self.dev, "LAUNCHD_RESTART_HELPER_SOURCE"))


if __name__ == "__main__":
    unittest.main()
