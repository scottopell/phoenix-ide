# ADR-413: Named Coordinators Use Exact User Overrides

- **Status:** Accepted
- **Date:** 2026-12-31
- **Affects:** REQ-NCO-001, REQ-NCO-003

## Context

The system-only `coordinators.toml` requires editing `/etc/phoenix-ide` even on a personal installation. Phoenix already has a trusted user config directory. A user definition needs to replace or disable a system definition without losing the existing name's history or accidentally running the system definition when a user edit fails.

## Options considered

- Keep the system file as the only source. This keeps one file to check but still requires system access for every definition change.
- Merge user fields into system entries, or fall back whenever a user definition fails validation. Either can execute with system instructions, model routing or MCP settings the operator did not choose for the override.
- Replace by exact name and distinguish known invalid entries from an unreadable or invalid document. This keeps unrelated names available when Phoenix can tell which name the operator meant to replace.

## Decision

Read the trusted system and user `coordinators.toml` files at startup. Take the user file from the existing `$XDG_CONFIG_HOME/phoenix-ide` or `~/.config/phoenix-ide` config directory. Parse both without expanding environment variables. A valid exact user name replaces the corresponding system entry in full, even when disabled or when its entry fails validation. An invalid or reserved name cannot claim another name. An omitted name or absent user file leaves the system definition in effect.

Keep all-or-nothing validation for the system file: an invalid system file contributes nothing, but a valid user definition can still enable a name. If the user file is unreadable or untrusted, or its syntax or envelope does not establish a reliable set of names, stop named execution instead of falling back. Log the failure without configuration contents.

Preserve owner authentication, immutable name-to-product bindings, history access, and restart-only loading. This changes where the named definition comes from, not the existing [saved-route match](407_pin-exact-model-routes-for-named-coordinators.md), [user MCP catalog behavior](412_named-coordinators-can-follow-the-user-mcp-catalog.md), extension precedence, or Ember's definition.

## Consequences

The Phoenix user can define or disable a name without editing the system file, at the cost of restating any fields the entry should keep. Processes running as that user can also edit the file; this is not a host isolation boundary. A bad user file can stop all named execution until fixed and Phoenix is restarted, but does not delete history. An invalid entry under a recognizable, valid name stops only that name.

## References

- [Named Coordinator requirements](../named-coordinators/requirements.md)
- [ADR-381](381_named-coordinators-use-owner-chat-and-product-bound-tools.md) (named identity and startup policy) and [ADR-377](377_coordinator-extensions-are-operator-activated-and-source-bound.md) (separate extension activation)
