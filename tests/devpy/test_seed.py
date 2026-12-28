import importlib.util
import os
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]


def load_devpy():
    spec = importlib.util.spec_from_file_location("devpy_seed_under_test", ROOT / "dev.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class MigrateSeedDatabaseTest(unittest.TestCase):
    def test_migrate_only_uses_external_cargo_target_binary_and_environment(self):
        dev = load_devpy()
        with tempfile.TemporaryDirectory(prefix="phoenix-seed-target-") as directory:
            target = Path(directory) / "cargo-target"
            binary = target / "debug" / "phoenix_ide"
            binary.parent.mkdir(parents=True)
            binary.touch()
            db_path = Path(directory) / "seed.db"
            with (
                mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": str(target)}),
                mock.patch.object(dev, "get_db_path", return_value=db_path),
                mock.patch.object(dev.subprocess, "run") as run,
            ):
                dev._migrate_seed_database(build=False, release=False)

            run.assert_called_once()
            args, kwargs = run.call_args
            self.assertEqual([str(binary), "--migrate-only"], args[0])
            self.assertEqual(str(db_path), kwargs["env"]["PHOENIX_DB_PATH"])
            self.assertEqual(str(target), kwargs["env"]["CARGO_TARGET_DIR"])
            self.assertTrue(kwargs["check"])


class ModernSeedTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.dev = load_devpy()
        binary = cls.dev._cargo_target_dir(ROOT, os.environ) / "debug" / "phoenix_ide"
        cls.dev.build_rust()
        if not binary.exists():
            raise AssertionError(f"debug phoenix_ide binary was not built: {binary}")

    def test_fresh_seed_and_fixture_repair_use_migrated_schema(self):
        with tempfile.TemporaryDirectory(prefix="phoenix-modern-seed-") as directory:
            db_path = Path(directory) / "seed.db"
            seed_worktree_root = Path(directory) / "seed-worktrees"
            with (
                mock.patch.object(self.dev, "get_db_path", return_value=db_path),
                mock.patch.object(self.dev, "get_pid", return_value=None),
                mock.patch.object(
                    self.dev,
                    "SEED_WORKTREE_ROOT",
                    seed_worktree_root,
                ),
            ):
                self.dev.cmd_seed(build=False)
                with sqlite3.connect(db_path) as conn:
                    self._assert_sequences_start_at_one(conn)
                    columns = {
                        row[1] for row in conn.execute("PRAGMA table_info(conversations)")
                    }
                    self.assertNotIn("cwd", columns)
                    self.assertNotIn("conv_mode", columns)
                    self.assertEqual(
                        conn.execute(
                            "SELECT COUNT(*) FROM conversations WHERE work_scope_id IS NULL"
                        ).fetchone()[0],
                        0,
                    )
                    direct_scope_groups = conn.execute(
                        "SELECT COUNT(*), COUNT(DISTINCT work_scope_id)"
                        " FROM conversations"
                        " WHERE slug GLOB 'refactor-the-database-connection-pool-current*'"
                    ).fetchone()
                    self.assertEqual(direct_scope_groups[0], direct_scope_groups[1])
                    fixture = conn.execute(
                        "SELECT id FROM conversations WHERE slug = 'fixture-diff-review'"
                    ).fetchone()
                    self.assertIsNotNone(fixture)
                    fixture_id = fixture[0]
                    fixture_scope = conn.execute(
                        "SELECT work_scope_id FROM conversations WHERE id = ?",
                        (fixture_id,),
                    ).fetchone()[0]
                    user_content = conn.execute(
                        "SELECT content FROM messages"
                        " WHERE conversation_id = ? AND message_type = 'user'",
                        (fixture_id,),
                    ).fetchone()[0]
                    self.assertNotIn('"images"', user_content)

                    columns = [
                        row[1] for row in conn.execute("PRAGMA table_info(conversations)")
                    ]
                    source = conn.execute(
                        f"SELECT {', '.join(columns)} FROM conversations WHERE id = ?",
                        (fixture_id,),
                    ).fetchone()
                    successor = dict(zip(columns, source, strict=True))
                    successor.update({
                        "id": "seed-repair-successor",
                        "slug": "seed-repair-successor",
                        "title": "Seed Repair Successor",
                        "parent_conversation_id": None,
                        "seed_label": None,
                        "continued_in_conv_id": None,
                    })
                    conn.execute("PRAGMA defer_foreign_keys = ON")
                    conn.execute(
                        "INSERT INTO product_continuation_reservations ("
                        " predecessor_conversation_id, successor_conversation_id,"
                        " product_conversation_id"
                        ") VALUES (?, ?, ?)",
                        (fixture_id, successor["id"], successor["product_conversation_id"]),
                    )
                    conn.execute(
                        "UPDATE conversations SET continued_in_conv_id = ? WHERE id = ?",
                        (successor["id"], fixture_id),
                    )
                    conn.execute(
                        f"INSERT INTO conversations ({', '.join(columns)})"
                        f" VALUES ({', '.join('?' for _ in columns)})",
                        tuple(successor[column] for column in columns),
                    )
                    conn.execute(
                        "DELETE FROM product_continuation_reservations "
                        "WHERE predecessor_conversation_id = ?",
                        (fixture_id,),
                    )
                    conn.execute(
                        "DELETE FROM messages WHERE conversation_id = ?", fixture
                    )
                    conn.execute(
                        "UPDATE work_scopes SET worktree_path = ? WHERE id = ?",
                        ("/tmp/stale-seed-worktree", fixture_scope),
                    )
                    conn.commit()

                self.dev.cmd_seed(build=False)

                with sqlite3.connect(db_path) as conn:
                    self.assertEqual(
                        conn.execute(
                            "SELECT COUNT(*) FROM messages m"
                            " JOIN conversations c ON c.id = m.conversation_id"
                            " WHERE c.slug = 'fixture-diff-review'"
                        ).fetchone()[0],
                        1,
                    )
                    self.assertEqual(
                        conn.execute(
                            "SELECT work_scope_id FROM conversations WHERE id = ?",
                            ("seed-repair-successor",),
                        ).fetchone()[0],
                        fixture_scope,
                    )
                    self.assertEqual(
                        conn.execute(
                            "SELECT COUNT(*) FROM work_scopes WHERE id = ?",
                            (fixture_scope,),
                        ).fetchone()[0],
                        1,
                    )
                    repaired_scope = conn.execute(
                        "SELECT work_scope_id FROM conversations"
                        " WHERE slug = 'fixture-diff-review'"
                    ).fetchone()[0]
                    self.assertNotEqual(repaired_scope, fixture_scope)
                    self.assertEqual(
                        conn.execute(
                            "SELECT worktree_path FROM work_scope_environments"
                            " WHERE work_scope_id = ?",
                            (repaired_scope,),
                        ).fetchone()[0],
                        str(seed_worktree_root / "diff-review-fixture"),
                    )
                    self.assertEqual(
                        conn.execute(
                            "SELECT COUNT(*) FROM messages"
                            " WHERE message_type = 'user'"
                            " AND json_type(content, '$.images') IS NOT NULL"
                        ).fetchone()[0],
                        0,
                    )
                    self.assertEqual(
                        conn.execute(
                            "SELECT s.environment_kind FROM conversations c"
                            " JOIN work_scopes s ON s.id = c.work_scope_id"
                            " WHERE c.slug = 'fixture-diff-review'"
                        ).fetchone()[0],
                        "allocated_worktree",
                    )

    def test_reseed_renumbers_zero_based_messages(self):
        with tempfile.TemporaryDirectory(prefix="phoenix-zero-seed-") as directory:
            db_path = Path(directory) / "seed.db"
            with (
                mock.patch.object(self.dev, "get_db_path", return_value=db_path),
                mock.patch.object(self.dev, "get_pid", return_value=None),
                mock.patch.object(
                    self.dev, "SEED_WORKTREE_ROOT", Path(directory) / "seed-worktrees"
                ),
            ):
                self.dev.cmd_seed(build=False)
                order_sql = (
                    "SELECT conversation_id, message_id FROM messages"
                    " ORDER BY conversation_id, sequence_id"
                )
                with sqlite3.connect(db_path) as conn:
                    expected_order = conn.execute(order_sql).fetchall()
                    conn.execute("UPDATE messages SET sequence_id = -sequence_id")
                    conn.execute("UPDATE messages SET sequence_id = -1 - sequence_id")
                    self.assertEqual(
                        conn.execute("SELECT MIN(sequence_id) FROM messages").fetchone()[0],
                        0,
                    )
                    conn.commit()

                self.dev.cmd_seed(build=False)

                with sqlite3.connect(db_path) as conn:
                    self._assert_sequences_start_at_one(conn)
                    self.assertEqual(conn.execute(order_sql).fetchall(), expected_order)
                    self.assertEqual(
                        conn.execute(
                            "SELECT COUNT(*) FROM conversations WHERE clear_watermark != 0"
                        ).fetchone()[0],
                        0,
                    )

    def _assert_sequences_start_at_one(self, conn):
        ranges = conn.execute(
            "SELECT MIN(sequence_id), MAX(sequence_id) - COUNT(*)"
            " FROM messages GROUP BY conversation_id"
        ).fetchall()
        self.assertTrue(ranges)
        self.assertEqual({(1, 0)}, set(ranges))


if __name__ == "__main__":
    unittest.main()
