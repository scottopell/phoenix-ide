"""Compare exact Git trees and prove a two-file Phoenix version change."""

from __future__ import annotations

import hashlib
import os
import re
import subprocess
import tomllib
from dataclasses import dataclass
from pathlib import Path

MANIFEST = "crates/phoenix-ide/Cargo.toml"
LOCKFILE = "Cargo.lock"

_OBJECT_ID = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")
_EMPTY_TREES = {
    hashlib.new(algorithm, b"tree 0\0", usedforsecurity=False).hexdigest().encode("ascii")
    for algorithm in ("sha1", "sha256")
}


def git(cwd: Path | str, *args: str) -> bytes:
    """Run a Git query without replacement objects or lazy fetches."""
    return subprocess.run(
        ["git", "--no-replace-objects", *args], cwd=cwd, check=True, capture_output=True,
        env={**os.environ, "GIT_NO_LAZY_FETCH": "1"}, timeout=30,
    ).stdout


@dataclass(frozen=True)
class Change:
    path: str
    before_mode: bytes
    after_mode: bytes
    before_oid: bytes
    after_oid: bytes


def exact_changes(cwd: Path | str, base: str, head: str) -> list[Change]:
    """Read the complete tracked diff between full commit IDs or raise an error."""
    for commit in (base, head):
        if not _OBJECT_ID.fullmatch(commit) or git(
            cwd, "rev-parse", "--verify", "--end-of-options", f"{commit}^{{commit}}",
        ).strip() != commit.encode("ascii"):
            raise ValueError("expected an exact commit object ID")

    # No rename detection: old and new names are seen independently as D/A,
    # even for a low-similarity move or a diff with many rename candidates.
    raw = git(
        cwd, "diff-tree", "-r", "-t", "-z", "--raw", "--no-commit-id", "--no-abbrev",
        "--no-relative", "--no-renames", "--no-ext-diff", "--no-textconv", "--no-color",
        "--ignore-submodules=none", base, head, "--",
    )
    *records, terminator = raw.split(b"\0")
    if terminator or len(records) % 2:
        raise ValueError("incomplete Git diff output")
    changes = []
    for header, name in zip(records[::2], records[1::2], strict=True):
        before, after, old, new, status = header.removeprefix(b":").split(b" ")
        if not header.startswith(b":") or not name or status not in (b"A", b"D", b"M", b"T"):
            raise ValueError("unrecognized Git diff record")
        if any(len(oid) != len(base) or not _OBJECT_ID.fullmatch(oid.decode("ascii")) for oid in (old, new)):
            raise ValueError("expected full object IDs in Git diff")
        # Git also emits ancestor trees with -t. Their leaves carry the changes;
        # only an explicit empty tree can change without a corresponding leaf.
        if {before, after} <= {b"040000", b"000000"} and not (
            old in _EMPTY_TREES or new in _EMPTY_TREES
        ):
            continue
        changes.append(Change(os.fsdecode(name), before, after, old, new))
    return changes


_VERSION = rb'((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-rc\.[1-9][0-9]*)?)'
_MANIFEST_VERSION = re.compile(rb'(?m)^version = "' + _VERSION + rb'"\r?$')
_LOCK_VERSION = re.compile(rb'(?m)^\[\[package\]\]\r?\nname = "phoenix_ide"\r?\nversion = "' + _VERSION + rb'"\r?$')


def _unchanged_lock_references(package: dict) -> bool:
    dependencies = package.get("dependencies", [])
    if not isinstance(dependencies, list):
        return False
    references = [package["replace"], *dependencies] if "replace" in package else dependencies
    for reference in references:
        if not isinstance(reference, str):
            return False
        fields = reference.split(maxsplit=1)
        # A qualified phoenix_ide reference cannot resolve to both versions.
        if not fields or (fields[0] == "phoenix_ide" and len(fields) > 1):
            return False
    return True


def _server_version(data: bytes, *, lockfile: bool) -> bytes | None:
    try:
        document = tomllib.loads(data.decode("utf-8"))
    except (ValueError, RecursionError):
        return None
    packages = document.get("package")
    if lockfile:
        if not isinstance(packages, list):
            return None
        if "root" in document:  # Legacy lockfiles can put a package here too.
            packages = [*packages, document["root"]]
        if not all(isinstance(entry, dict) and _unchanged_lock_references(entry) for entry in packages):
            return None
    else:
        if not isinstance(packages, dict):
            return None
        packages = [packages]
    own = [entry for entry in packages if entry.get("name") == "phoenix_ide"]
    if len(own) != 1 or "source" in own[0]:
        return None
    version = own[0].get("version")
    return version.encode("ascii") if isinstance(version, str) and version.isascii() else None


def _version_blobs(cwd: Path | str, change: Change) -> tuple[bytes, bytes] | None:
    if change.before_mode != change.after_mode or change.before_mode not in (b"100644", b"100755"):
        return None
    return (
        git(cwd, "cat-file", "blob", change.before_oid.decode("ascii")),
        git(cwd, "cat-file", "blob", change.after_oid.decode("ascii")),
    )


def touches_server_version(cwd: Path | str, changes: list[Change]) -> bool:
    """True if either version value changed or cannot be compared."""
    for change in changes:
        if change.path not in (MANIFEST, LOCKFILE):
            continue
        blobs = _version_blobs(cwd, change)
        if blobs is None:
            return True
        before, after = (_server_version(blob, lockfile=change.path == LOCKFILE) for blob in blobs)
        if before is None or after is None or before != after:
            return True
    return False


def version_pair(cwd: Path | str, changes: list[Change]) -> tuple[str, str] | None:
    """Return the matching before/after versions proven by the exact diff.

    A pair proves the edits, not release eligibility or endpoint freshness.
    """
    if len(changes) != 2 or {change.path for change in changes} != {MANIFEST, LOCKFILE}:
        return None
    versions = set()
    for change in changes:
        blobs = _version_blobs(cwd, change)
        if blobs is None:
            return None
        before, after = blobs
        lockfile = change.path == LOCKFILE
        pattern = _LOCK_VERSION if lockfile else _MANIFEST_VERSION
        old = _server_version(before, lockfile=lockfile)
        new = _server_version(after, lockfile=lockfile)
        if old is None or new is None or old == new:
            return None
        matches = [match for match in pattern.finditer(before) if match[1] == old]
        if len(matches) != 1 or not re.fullmatch(_VERSION, new):
            return None
        start, end = matches[0].span(1)
        if after != before[:start] + new + before[end:]:
            return None
        versions.add((old, new))
    if len(versions) != 1:
        return None
    [(old, new)] = versions
    return old.decode("ascii"), new.decode("ascii")
