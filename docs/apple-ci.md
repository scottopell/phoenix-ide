# Apple checks in GitHub Actions

PRs run the ordinary Linux checks. No GitHub Mac runner starts unless a maintainer adds an Apple label:

| Label | GitHub Mac jobs |
| --- | --- |
| `ci:macos` | Full macOS app, native launchd restart, Bash launch, and release-helper qualification suites |
| `ci:app` | Swift desktop app and packaging |
| `ci:launchd` | Native launchd restart |
| `ci:bash` | Bash launch |
| `ci:helper` | macOS release-helper qualification |
| `ci:ios` | iOS unit/device build and simulator fixture suites |

Adding a narrow label requests only its suite for the current PR head; `ci:macos` and `ci:ios` remain full-suite requests. Multiple labels combine, and a broad `ci:macos` request still includes every macOS suite. Requests are limited to open PRs targeting this repository's `main`; draft PRs remain eligible. Pushes and reopens request all labels still present; removal stops future requests, not jobs already running. Fork PRs use read-only `pull_request` jobs without secrets and remain subject to GitHub's fork-run approval. The Linux advice job explains what main will test. It suggests the narrowest matching label only as an option for specific Apple risks, not for routine shared-Rust rebuilds or version-only packaging; incomplete impact suggests all available opt-ins because it cannot safely narrow. Broad labels run full suites; narrow labels run only their named suite. No label is required; add one only if you need the results before merge. The advice job never labels a PR or runs its code with a write token.

For a PR to `main` that only bumps the `phoenix_ide` version in its package manifest and matching `Cargo.lock` entry, Linux CI verifies the complete tested merge diff and checks the new version against the release rules. The plan summary records what it proved. Early source checks and task validation still run; expensive Linux checks are skipped on that PR, not reported as tested. If a version bump includes other changes or the comparison cannot be proven, all Linux lanes run. Other PRs retain normal path selection. This doesn't affect Apple labels, full CI on `main`, or exact-source release-helper receipts.

## Main

`Apple Main` classifies each push's full `before` → `after` comparison on Ubuntu. An unknown or incomplete comparison selects conservatively. Every selected suite has its own concurrency group. GitHub leaves the running suite alone and can replace its one pending entry. Once a suite gets the slot it resolves `main` again, so the surviving work tests the latest tree, including changes from replaced entries. The resolved SHA is in each job's name. If the queued workflow definition has changed, the suite hands off to the current definition before allocating a Mac. Unrelated pushes don't enter the suite's queue; for example, editing only Swift desktop code doesn't queue native launchd.

Each suite records failures in its own issue with the source, run and failed step or GitHub's incomplete outcome. Queue replacement before the suite gets a slot is not a failed test. A successful run closes an issue only when it still covers main. For a GitHub runner shortage or cancellation, look at the Actions job and re-run all jobs in the affected `Apple Main` run, or dispatch that suite on `main`. A partial rerun that keeps the old source selection reports its result in the run summary but does not update the failure issue. Ordinary Linux `CI` remains per commit.

For deliberate diagnostics, use Actions → **Bash launch settlement** (select the ref) or **macOS app** (the owned-Chrome diagnostic; enter its exact source SHA). An explicit **CI** dispatch still qualifies the release helper on Linux and macOS. These runs don't require PR labels.

## Release boundaries

The Release queue retains pending releases rather than replacing them with later pushes. An ordinary version push keeps both release-helper platforms in the exact-source `CI` workflow, including a version-only bump. That work never uses the Apple Main queue. Release checks exact successful CI and, for sources that carry helper qualification, both matching receipts. It verifies the full Linux and Apple asset set before making a private draft public. If an exact-tag retry's helper receipts expired, rerun the original source's push CI rather than substituting a newer main run or a manual dispatch.

[TestFlight](../ios/README.md#testflight) is separate. Both real iOS jobs in one Apple Main run on `main` must have passed for the same iOS inputs. A successful workflow that skipped iOS does not qualify; during rollout TestFlight needs the first genuine Apple Main iOS result.

See [the historical replay](apple-ci-replay.md) for observed job counts and what the new rules would have selected.
