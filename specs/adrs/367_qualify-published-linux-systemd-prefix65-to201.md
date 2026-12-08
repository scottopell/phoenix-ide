# ADR-367: Qualify the published Linux systemd prefix65-to-201 route as a sibling mode

- **Status:** Accepted
- **Date:** 2026-12-07
- **Affects:** REQ-PD-033, REQ-COMP-024; Linux x86_64 protected systemd deployment

## Context

The published protected systemd transition in REQ-PD-023 and REQ-COMP-014 admits one fixed RC4 candidate and migration registry ending at 128. A separate published release is proposed for the exact source-ledger prefix through migration 65 to target 201. Repointing the existing admission would erase the previous closed contract and conflate different candidate and registry evidence.

The pinned published identity is tag `v0.13.2-rc.38`, commit `0518de34141f3e7184c96f896b36eca8670a3eab`, version `0.13.2-rc.38`, asset `phoenix_ide-x86_64-unknown-linux-musl`, asset SHA-256 `fe72904d95bbf61514070355b450a7b352708a4acd7897a8dea9ab989f8f39fc`, and registry SHA-256 `2ba4569ccc530a2f610e28f2299c182779287fbfaee1c2f77193db2bc2ba3cf0`. The pinned registry has versions 1–201, gaps 99, 154, and 157, and 198 entries. The user-provided source authority identifies the exact release tag and main commit; this identity is not evidence that the candidate has completed a real schema-65 migration or Linux systemd/reboot rehearsal.

## Options considered

1. **Replace the existing published candidate pins.** Rejected because it would silently change the previous exact RC4 qualification.
2. **Generalize protected systemd admission to arbitrary release/registry pairs.** Rejected because it would turn bounded evidence into a generic migration guarantee.
3. **Add a sibling exact published mode with independent pins and retain the existing lifecycle.** Chosen; it adds one closed qualification without changing the old mode or prepared mode.

## Decision

Add REQ-PD-033 and REQ-COMP-024 for this exact Linux x86_64 systemd candidate only. Keep its protocol-2 admission separate from the existing published RC4 protocol-2 mode and the prepared protocol-3 mode. Require the complete ordered source ledger prefix through 65, exact registry bytes, and separately selected controller/helper identity. Reuse REQ-PD-024/025 and REQ-COMP-014 lifecycle, stop/inhibit, backup/rehearsal, marker, recovery and retention guarantees without weakening them. After the live marker, only the retained exact candidate may continue forward; no database replay or predecessor restart is allowed.

Do not infer support for another tag, candidate, source ledger, registry, target, architecture, backend, downgrade, or rollback behavior. Specification and local test coverage alone do not establish release readiness: qualification remains incomplete until the exact candidate performs a real migration from an authentic schema-65 database and a real Linux x86_64 systemd/reboot rehearsal is evidenced.

## Consequences

The prior fixed RC4 published route and the prepared candidate contract remain unchanged. Operators must distinguish this sibling mode by its exact release and pins and must separately select the controller source. The added contract permits no generic route-selection mechanism. The exact migration and host lifecycle remain operationally unqualified until the required external evidence exists.

## References

- `specs/production-deployment/requirements.md` REQ-PD-023–025, REQ-PD-029, REQ-PD-033
- `specs/compatibility/requirements.md` REQ-COMP-014, REQ-COMP-016, REQ-COMP-024
- `specs/production-deployment/production-deployment.allium`
- `skills/phoenix-deployment/SYSTEMD.md`
