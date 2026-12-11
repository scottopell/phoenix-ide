# ADR-375: Load MCP servers from the native user config

- **Status:** Accepted
- **Date:** 2026-12-11
- **Affects:** REQ-MCP-001, REQ-MCP-015

## Context

Phoenix reads model, access, and worker settings from a shared user TOML file.
MCP operators currently store server definitions in legacy JSON files, often
shared with another application.

## Options considered

- Use the existing general-purpose MCP JSON file. That retains a second
  config file and still requires sharing the legacy discovery contract.
- Read a native table in Phoenix's existing user config and reuse one
  server classifier for both formats.

## Decision

Read `mcp_servers` in the version 1 Phoenix user config before the existing
JSON files. Use the same entry fields, classifier, and reconciliation path.
Source location is irrelevant to server identity or OAuth grant ownership.
Reject invalid native MCP configuration before reconciliation, so an invalid
edit cannot be interpreted as intentional removal of a server and its grant.

## Consequences

An operator can populate the native table and verify the new source before
removing equivalent legacy definitions. Other top-level sections are still
owned by their respective consumers.
