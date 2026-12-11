#!/usr/bin/env python3
"""The tools the server installs, against the iOS app's tool table.

Server tool names are read from the Rust sources under crates/*/src: every string a
tool's `fn name(&self)` can return, as a literal, a `match` arm or a constant. A constant
is the one its file defines or imports with `use`; crates define constants of the same
name, so it is looked up by name alone only when one crate defines it. These are the
rules of `ToolRoutingTests.serverToolNames` in the iOS tests; the two must match.

Exit status 1, with the names on each side, when the sets differ.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

TABLE = "ios/PhoenixMobile/Sources/Views/ToolViews.swift"

CONSTANT = re.compile(r"""const\s+([A-Z_]+)\s*:\s*&(?:'static\s+)?str\s*=\s*"([a-z_]+)\"""")
NAME = re.compile(r"fn name\(&self\) -> &(?:'static )?str \{")
LITERAL = re.compile(r'"([a-z_]+)"')
IDENTIFIER = re.compile(r"\b([A-Z][A-Z_]+)\b")
IMPORTS = re.compile(r"use\s+([a-z_][a-z_0-9:]*)::(?:\{([^}]*)\}|([A-Z_]+))")
TABLE_START = re.compile(r"static let table: KeyValuePairs<String, ToolRenderer> = \[")
TABLE_KEY = re.compile(r'^\s*"([a-z_0-9]+)"\s*:', re.MULTILINE)


class Ambiguous(Exception):
    pass


def server_tool_names(root: Path) -> set[str]:
    crates = root / "crates"
    texts = {
        str(path.resolve()): path.read_text(encoding="utf-8")
        for path in crates.rglob("*.rs")
        if "/src/" in str(path)
    }
    constants: dict[str, dict[str, str]] = {}
    for path, text in texts.items():
        for match in CONSTANT.finditer(text):
            constants.setdefault(path, {})[match.group(1)] = match.group(2)

    def module_file(module: str, path: str) -> str | None:
        parts = [part for part in module.split(":") if part]
        if not parts:
            return None
        first = parts.pop(0)
        if first == "crate":
            at = path.find("/src/")
            if at < 0:
                return None
            source = path[: at + len("/src/")]
        elif first.startswith("phoenix_"):
            source = str((crates / first.replace("_", "-")).resolve()) + "/src/"
        else:
            return None
        return source + ("/".join(parts) + ".rs" if parts else "lib.rs")

    def resolve(identifier: str, path: str) -> str | None:
        own = constants.get(path, {}).get(identifier)
        if own is not None:
            return own
        for match in IMPORTS.finditer(texts.get(path, "")):
            listed = match.group(2) if match.group(2) is not None else match.group(3)
            names = [name for name in re.split(r"[,\s]+", listed) if name]
            source = module_file(match.group(1), path)
            if identifier in names and source is not None and identifier in constants.get(source, {}):
                return constants[source][identifier]
        everywhere = {defined[identifier] for defined in constants.values() if identifier in defined}
        if len(everywhere) > 1:
            raise Ambiguous(f"{identifier} in {path} is defined more than once, and its import was not found")
        return next(iter(everywhere), None)

    names: set[str] = set()
    for path, text in texts.items():
        for match in NAME.finditer(text):
            depth, end = 1, match.end()
            while depth > 0 and end < len(text):
                if text[end] == "{":
                    depth += 1
                elif text[end] == "}":
                    depth -= 1
                end += 1
            body = text[match.end() : end]
            names.update(LITERAL.findall(body))
            for identifier in IDENTIFIER.findall(body):
                value = resolve(identifier, path)
                if value is not None:
                    names.add(value)
    return names


def table_names(root: Path) -> set[str]:
    text = (root / TABLE).read_text(encoding="utf-8")
    start = TABLE_START.search(text)
    if start is None:
        raise ValueError(f"no `static let table` in {TABLE}")
    end = text.index("\n    ]", start.end())
    return set(TABLE_KEY.findall(text[start.end() : end]))


def differences(root: Path) -> list[str]:
    server, table = server_tool_names(root), table_names(root)
    problems = []
    if missing := sorted(server - table):
        problems.append(
            f"tools the server installs without a line in ToolRenderer.table ({TABLE}): {', '.join(missing)}"
        )
    if extra := sorted(table - server):
        problems.append(f"lines in ToolRenderer.table ({TABLE}) for tools the server does not install: {', '.join(extra)}")
    return problems


def main() -> int:
    problems = differences(Path(__file__).resolve().parents[1])
    for problem in problems:
        print(problem, file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
