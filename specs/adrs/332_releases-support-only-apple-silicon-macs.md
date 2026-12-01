# ADR-332: Releases support only Apple Silicon Macs

- **Status:** Accepted
- **Date:** 2026-11-30
- **Affects:** REQ-DESKTOP-REL-002/004/005/010/011/012/013/014, REQ-PD-017

## Context

Every release builds, signs, notarizes and natively checks an Intel Mac server, browser CLI and desktop app on a `macos-15-intel` runner. That runner is scarce, and a failure in it blocks the whole release. In the last 16 published release candidates each Intel asset has 1 to 4 downloads, the baseline that release verification itself produces. No Intel user is evident. That is suggestive, not proof.

Published tags have exact asset sets that include Intel, and their retries compare against those sets.

## Options considered

1. Keep Intel. Serves users that cannot be ruled out, at the cost of the runner and an extra failure point on every release.
2. Cross-compile Intel on Apple Silicon runners. Removes the runner but not the work, and loses native acceptance.
3. Drop Intel for every source. Simplest, but a retry of an existing tag would demand a different asset set from the one its source was released with.
4. Drop Intel for new sources and let each immutable source state whether it packages Intel.

## Decision

Choose option 4. New releases publish nine payloads and `SHA256SUMS`. The release gate reads the selected commit's desktop packager: if it accepts `x86_64-apple-darwin`, that source keeps its Intel build and asset set. This needs no version cutoff and leaves the fixed RC operations unchanged. `dev.py prod deploy --release` refuses on an Intel Mac for every tag, including old ones that have an Intel asset.

## Consequences

- New releases lose a scarce runner and a failure point. They are not expected to be much faster: the Apple Silicon build takes about as long as the Intel one.
- Intel users, if any, stop receiving releases. A source build may work but is unsupported.
- Retrying an Intel-era tag still needs `macos-15-intel`. When GitHub withdraws that runner, those retries cannot complete.
- An x86_64 Python under Rosetta on Apple Silicon is refused as Intel; an arm64 Python is needed.

## References

- ADR-063 and ADR-065 (release signing, versions and channels)
- `specs/desktop-release/`, `specs/production-deployment/`
