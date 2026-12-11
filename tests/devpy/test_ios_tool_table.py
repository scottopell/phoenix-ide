"""scripts/ios_tool_table.py: the iOS tool table is the server's tools.

A pull request that adds, renames or drops a server tool changes crates/, which runs this
lane; it fails here until ToolRenderer.table follows, without waiting for iOS CI.
"""

import importlib.util
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/ios_tool_table.py"
spec = importlib.util.spec_from_file_location("ios_tool_table", SCRIPT)
table = importlib.util.module_from_spec(spec)
spec.loader.exec_module(table)

TOOL = 'impl Tool for T {{\n    fn name(&self) -> &str {{\n        {body}\n    }}\n}}\n'
SWIFT = (
    "enum ToolRenderer {{\n"
    "    static let table: KeyValuePairs<String, ToolRenderer> = [\n{lines}    ]\n"
    "}}\n"
)


class RepositoryTests(unittest.TestCase):
    def test_the_table_is_the_servers_tools(self):
        self.assertGreater(len(table.server_tool_names(ROOT)), 50, "the server's source was read")
        self.assertEqual(table.differences(ROOT), [])

    def test_a_constant_is_the_one_its_file_imports(self):
        names = table.server_tool_names(ROOT)
        self.assertIn("tool_search", names)
        self.assertNotIn("tool_search_tool_regex", names, "another crate's constant of the same name")


class RuleTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, path, text):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def tool(self, path, body):
        self.write(path, TOOL.format(body=body))

    def swift(self, *names):
        self.write(table.TABLE, SWIFT.format(lines="".join(f'        "{name}": .plain,\n' for name in names)))

    def test_literals_and_match_arms(self):
        self.tool("crates/phoenix-a/src/one.rs", '"alpha"')
        self.tool("crates/phoenix-a/src/two.rs", 'match self { A => "beta", B => "gamma" }')
        self.assertEqual(table.server_tool_names(self.root), {"alpha", "beta", "gamma"})

    def test_a_constant_of_its_own_file(self):
        self.write("crates/phoenix-a/src/one.rs", 'const NAME: &str = "own";\n' + TOOL.format(body="NAME"))
        self.write("crates/phoenix-b/src/lib.rs", 'pub const NAME: &str = "other";\n')
        self.assertEqual(table.server_tool_names(self.root), {"own"})

    def test_an_imported_constant_is_the_one_its_use_names(self):
        self.write("crates/phoenix-a/src/names.rs", 'pub const SEARCH: &str = "search";\n')
        self.write("crates/phoenix-b/src/names.rs", 'pub const SEARCH: &str = "search_regex";\n')
        self.write(
            "crates/phoenix-c/src/tool.rs",
            "use phoenix_a::names::{SEARCH, Other};\n" + TOOL.format(body="SEARCH"),
        )
        self.write(
            "crates/phoenix-b/src/tool.rs",
            "use crate::names::SEARCH;\n" + TOOL.format(body="SEARCH"),
        )
        self.assertEqual(table.server_tool_names(self.root), {"search", "search_regex"})

    def test_a_constant_defined_twice_without_its_import_is_an_error(self):
        self.write("crates/phoenix-a/src/lib.rs", 'pub const NAME: &str = "a";\n')
        self.write("crates/phoenix-b/src/lib.rs", 'pub const NAME: &str = "b";\n')
        self.tool("crates/phoenix-c/src/tool.rs", "NAME")
        with self.assertRaises(table.Ambiguous):
            table.server_tool_names(self.root)

    def test_tests_outside_src_are_not_read(self):
        self.tool("crates/phoenix-a/tests/fake.rs", '"fake"')
        self.tool("crates/phoenix-a/src/real.rs", '"real"')
        self.assertEqual(table.server_tool_names(self.root), {"real"})

    def test_a_server_tool_without_a_line_names_the_file_to_edit(self):
        self.tool("crates/phoenix-a/src/one.rs", 'match self { A => "alpha", B => "added" }')
        self.swift("alpha")
        (problem,) = table.differences(self.root)
        self.assertIn("added", problem)
        self.assertIn(table.TABLE, problem)
        self.assertIn("without a line", problem)

    def test_a_line_for_a_tool_the_server_dropped_names_the_file_to_edit(self):
        self.tool("crates/phoenix-a/src/one.rs", '"alpha"')
        self.swift("alpha", "dropped")
        (problem,) = table.differences(self.root)
        self.assertIn("dropped", problem)
        self.assertIn(table.TABLE, problem)
        self.assertIn("does not install", problem)

    def test_equal_sets_pass(self):
        self.tool("crates/phoenix-a/src/one.rs", '"alpha"')
        self.swift("alpha")
        self.assertEqual(table.differences(self.root), [])


if __name__ == "__main__":
    unittest.main()
