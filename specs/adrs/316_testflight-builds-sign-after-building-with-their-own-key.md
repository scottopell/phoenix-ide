# ADR-316: TestFlight builds sign after building, with their own key

- **Status:** Accepted
- **Date:** 2026-11-30
- **Affects:** REQ-IOS-027

## Context

The iOS app had no distribution path. App Store Connect needs an Apple
Distribution signature and an upload credential. The repository holds a
Developer ID certificate and an App Store Connect key in `macos-release-signing`,
used to notarize the macOS release. The certificate cannot sign iOS apps and the
key's role is unknown.

Apple lists cloud-managed certificates as usable by Account Holder and Admin, and
by App Manager and Developer with granted access. Developer forum reports, not
Apple documentation, say that `xcodebuild` with a team key can use them only when
the key has the Admin role. A key's role cannot be changed after creation.

## Options considered

1. **Reuse `macos-release-signing`.** Nothing to create, if the key happens to be
   an Admin key. Otherwise the notarization key must be replaced by an Admin key,
   which gives every macOS release job account-wide reach.
2. **A separate environment and key, with cloud-managed signing.** One Admin key,
   separately revocable, reachable only from this workflow on `main`. No private
   signing key is stored.
3. **A separate environment with a distribution certificate and profile, and a
   Developer key.** The least privileged key, at the price of storing an
   exportable private key and renewing it and the profile yearly.
4. **Local only, with the Xcode account.** No stored secret. Ties every build to
   one Mac that also runs production.

## Decision

Choose option 2, and keep option 4 as a second way to run the same script. Cloud
signing with a key is unproven until the first run, and the local way does not
depend on it. Option 3 is the fallback if an Admin key is refused.

Building runs code nobody here reviews each time: XcodeGen from Homebrew, cargo
build scripts, Xcode build phases. Such code could rewrite the release script or
watch the runner's files, so a later step of the same job is no protection. One job,
with no environment, builds the unsigned archive. A second job, on a fresh runner with
the environment, checks out the commit, installs nothing, verifies the archive's
digest, which the build job reports as an output, and then signs and uploads. The
digest only proves the transfer, so the job reads the archive as data first and refuses
anything but one plain unsigned app: a link, a nested bundle or an entitlement would
otherwise reach the signing tool together with the key.

The build number is the UTC minute, so nothing has to be stored.

iOS CI is filtered by path, so most commits on `main` have no run of their own.
The gate accepts the newest run whose filtered sources equal the build commit's. Both
the gate and the signing job require the commit to be the head of `main`, so re-running
an old run cannot ship older code.

## Consequences

- **Positive:** the macOS release credentials are unchanged, and each route can be
  withdrawn alone.
- **Negative:** an Admin key is powerful. Only the environment's branch policy and
  required reviewer stand between it and a workflow on `main`, and automation holding
  the owner's GitHub credentials can give that approval.
- **Negative:** every build waits for two macOS runners, and a merge to `main` in
  between makes it start again.
- **Negative:** the digest proves that the archive is the one the build job made, not
  that the build was honest. Compromised build code can still ship a bad app, but
  cannot reach the key.
- **Negative:** build numbers follow the building machine's clock. A clock set back, or
  a hosted and a local archive uploaded out of order, gives a number that is not
  higher. App Store Connect refuses a duplicate.
- **Neutral:** the unsigned archive is an artifact of a public repository for a day.

## References

- `scripts/ios_release.py`, `.github/workflows/ios-testflight.yml`, `ios/README.md`
- [Apple: roles](https://developer.apple.com/help/account/access/roles/)
- [Apple: cloud-managed certificates](https://developer.apple.com/help/account/certificates/cloud-managed-certificates/)
- [Forum: cloud signing with API keys](https://developer.apple.com/forums/thread/698117)
