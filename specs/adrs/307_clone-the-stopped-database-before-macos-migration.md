# ADR-307: Clone the stopped database before macOS migration

- **Status:** Accepted
- **Date:** 2026-11-30
- **Affects:** REQ-LDD-002, REQ-LDD-029–031, REQ-LDD-034, REQ-COMP-021, REQ-COMP-023, REQ-PD-010
- **Supersedes:** [ADR-272](272_bound-exhaustive-backup-verification-to-fifteen-minutes.md) and the verified-backup portion of [ADR-263](263_verify-native-backup-and-bound-predecessor-recovery-for-macos-deploy.md)

## Context

ADR-230 removed snapshots and exhaustive scans from macOS deployment. ADR-263
added a verified backup back, and its deadline grew from 10 to 15 to 20 minutes
with the database. On a 15.5 GB database a successful deployment spent about 16
of 17 minutes, with the service stopped, copying and checking that backup. Of 15
recorded verifications, 3 timed out and none reported a defective backup.

The owner asked that every step justify its existence, and approved replacing
the verified backup with a clone.

## Options considered

1. Raise the deadline again. Outage keeps growing with the database.
2. Take no backup, as in ADR-230. A bad migration has no local recovery artifact.
3. Clone the stopped database file and remove verification.

## Decision

Choose option 3. After predecessor stop, truncate the WAL into the main file,
hold the `BEGIN IMMEDIATE` writer reservation, confirm the WAL is empty, and
`clonefile` the database into the transaction directory. Record its path and
size. There is no integrity check, row comparison, hash, verification deadline
or copy fallback. A failed checkpoint or clone fails before the candidate
boundary and may recover the unchanged predecessor.

Capacity admission uses the bounded residual reserve instead of a full database
size, because a clone shares blocks with its source.

ADR-263's writer reservation, boundary recording, predecessor recovery and
postboundary fail-stop remain. The handoff protocol stays 4: the manifest is
unchanged.

## Consequences

- Cloning does not scale with database size: 0.12 seconds, including checkpoint
  of a 20 MB WAL, on a 15.5 GB copy.
- The clone protects against a bad migration. It does not protect against disk
  damage, since it shares physical blocks. The earlier backup was on the same disk.
- Existing corruption is no longer detected at deploy time.
- The clone consumes space as the live database diverges from it.
- Deployment requires the database and deploy directory on one APFS volume.
- A transaction's recorded backup no longer carries a SHA-256.

## References

- [macOS launchd deployment requirements](../launchd-deployment/requirements.md)
- [Compatibility policy](../compatibility/requirements.md)
