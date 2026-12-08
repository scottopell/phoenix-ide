# ADR-366: Replace CPU-incompatible RC38 pins with exact official RC39

- **Status:** Accepted
- **Date:** 2026-12-07
- **Affects:** REQ-PD-025/033, REQ-COMP-024; Linux x86_64 protected systemd deployment

## Context

ADR-367 added a closed published Linux systemd prefix65-to-201 sibling route without broadening the fixed-128 published or prepared routes. Its pinned RC38 candidate is CPU-incompatible with the intended host. Historical macOS fixture evidence does not qualify Linux CPU compatibility or systemd operation. A verified official RC39 release supplies a replacement candidate with a registry ending at 202.

The verified release workflow run is `47967451269`, attempt 2, success, source `259791e33667eccdebf741d3d3f7ffdf54b77a09`, tag `v0.13.2-rc.39`, embedded version `0.13.2-rc.39`. The official `phoenix_ide-x86_64-unknown-linux-musl` payload SHA-256 is `f1b6f4ad2b19513918c6fcdc5a79bd1746fea7fdce09bf824b4637c36f6107c8`. Its complete registry SHA-256 is `114956ed7f168f189effcb362b8f128290536326eda1ce9a5d95e0510dd824f1`: exactly 199 entries spanning versions 1–202, holes 99/154/157, terminal `(202, subagent_successor_parent_access)`. The independently verified official ELF/debug pair has debug SHA-256 `36eb4c3a5ff7cd0d40b74a3db814a69afcbeb9b72ebb50f286ffd4fb76c86da9` and BuildID `ecb0ae9149a1c38f94fd7a0a80bbab5dff4bbe7e`.

These checks establish official artifact provenance and pair identity, not actual 202-target migration, CPU execution, or systemd qualification. No such RC39 runtime results exist at this decision.

## Options considered

1. **Retain ADR-367's RC38/201 pins.** Rejected because the selected candidate is CPU-incompatible; successful source tests cannot cure an executable incompatibility.
2. **Broaden the fixed-128 routes or admit arbitrary releases and registries.** Rejected because neither artifact provenance nor a single replacement provides evidence for a general compatibility guarantee.
3. **Replace only the sibling route with exact official RC39/202 pins.** Chosen: preserve the bounded admission and full lifecycle while selecting an independently identified candidate for further qualification.

## Decision

Supersede ADR-367's RC38/201 candidate and registry selection with the exact official RC39/202 identities above under REQ-PD-033 and REQ-COMP-024. Preserve ADR-367's body as immutable history; record supersession here and in the shared index. The fixed published RC4 and prepared target128 routes, and their protocol contracts, remain unchanged. The replacement keeps its distinct closed protocol-2 admission and rejects RC38 and all other unpinned identities.

Require exact full ordered source-ledger prefix through 65, exact registry bytes and terminal entry, independently selected different full controller/helper identity, preserved installed configuration, persistent verified service/socket inhibits, both-unit stop and exclusive offline ownership, pristine backup, isolated exact-candidate rehearsal, durable live migration marker, exact-target verification, and retained evidence. Recovery remains unchanged-predecessor-only before the marker and exact-retained-candidate-only forward completion after it. No alternate artifact, backup replay, predecessor restart after the marker, moving latest, generic rollback, or weakened hard check is authorized.

Treat runtime qualification as pending. Require actual execution on the intended CPU, authentic schema-65 migration to the exact 202 registry with integrity/foreign-key and preservation checks, and real Linux x86_64 systemd/reboot rehearsal before claiming live readiness. Source-level tests, verified release metadata, ELF/debug matching, and historical RC38 fixture results are not RC39 release qualification.

## Consequences

- **Positive:** the selected candidate and terminal registry are explicit without broadening fixed-128 compatibility or lifecycle guarantees.
- **Negative:** RC39 requires its own actual runtime/CPU/systemd qualification; no readiness can be inherited from RC38 or source tests.
- **Neutral:** no deployment, production mutation, network action, CI run, merge, or rollback follows from this specification decision.

## References

- [ADR-367](367_qualify-published-linux-systemd-prefix65-to201.md), superseded candidate/target selection; retained unchanged as history.
- `specs/production-deployment/requirements.md` REQ-PD-023–025/029/033
- `specs/production-deployment/production-deployment.allium`
- `specs/compatibility/requirements.md` REQ-COMP-014/016/024
- Official workflow evidence: https://github.com/scottopell/phoenix-ide/actions/runs/47967451269/attempts/2
- Official release: https://github.com/scottopell/phoenix-ide/releases/tag/v0.13.2-rc.39
