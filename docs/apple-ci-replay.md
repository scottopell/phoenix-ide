# Apple CI replay: 21 merged PRs

**With no Apple labels, ordinary PRs would schedule zero Mac jobs.** The sampled final PR heads actually selected 34 Mac job slots; 31 got runners and used **873 runner-minutes**. The pre-policy rules, frozen at `b30edeb6f`, would select 36. Offering a full label for every affected suite would select **46 jobs on 17 PRs** if all advice were followed. The targeted advice does not offer a full label for routine shared-Rust rebuilds or version-only packaging coverage. If every targeted suggestion were followed, it would select **34 jobs on 14 PRs**. Even a targeted label requests the full platform suite; leave it off unless the PR needs those results before merge.

## Sample and job counts

The sample is the last 21 first-parent PR squashes through [`b30edeb6f`](https://github.com/scottopell/phoenix-ide/commit/b30edeb6f981090d0aadd0cfb11b729287b1a181), merged from **Dec 14, 2026 15:21:54 UTC through Dec 15 15:53:16 UTC**, inclusive. This contiguous window includes iOS, Swift desktop, native Rust, web, task-only and release-version changes. It is iOS-heavy, not a long-run or random sample. Each row represents one final PR head and one corresponding main push, not the PR's full edit history.

| PR | Squash | Observed PR slots / assigned | Old PR model | Classifier finds | Broad opt-in jobs | Targeted opt-in jobs |
|---|---|---:|---:|---|---:|---:|
| #1559 | `b30edeb6f` | 2 / 1 | 2 | Mac app | 4 | 4 |
| #1575 | `f20a8ae67` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1554 | `e0a1c2c08` | 0 / 0 | 0 | — | 0 | 0 |
| #1573 | `3e78036f2` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1569 | `7d551c4f0` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1553 | `93a00601e` | 0 / 0 | 0 | — | 0 | 0 |
| #1556 | `bb92cb78b` | 0 / 0 | 0 | Launchd, Bash | 4 | 0 |
| #1557 | `3e0814490` | 6 / 6 | 6 | All five suites | 6 | 6 |
| #1572 | `23084fd2c` | 0 / 0 | 0 | — | 0 | 0 |
| #1568 | `3e5824c5a` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1567 | `13603dc29` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1563 | `14d56be64` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1565 | `3f26894e8` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1541 | `541b3da3d` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1571 | `077220009` | 0 / 0 | 0 | — | 0 | 0 |
| #1536 | `a9717c7bc` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1540 | `e41cccfea` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1566 | `bfb84e2c1` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1564 | `3e3252692` | 2 / 2 | 2 | iOS | 2 | 2 |
| #1555 | `18b08748a` | 2 / 0 | 4 | Mac app (version only) | 4 | 0 |
| #1549 | `e128c8550` | 0 / 0 | 0 | Launchd, Bash | 4 | 0 |
| **Total** | **21 PRs** | **34 / 31** | **36** | | **46** | **34** |

- **Main, separately:** GitHub showed 55 slots and 40 assigned jobs across 21 pushes; 39 finished jobs accounted for 501 runner-minutes at collection time. The frozen old rules select 56 jobs (21 Mac helper, 28 iOS, 6 Mac app/launchd, 1 Bash). The classifier alone selects 36 across the individual push diffs (1 helper, 26 iOS, 6 Mac app/launchd, 3 Bash). This is not a simulation of main's queue: it assumes each predecessor was fully tested, ignores coalescing and catch-up, and does not count exact-source release work. In particular #1559's Swift-only change does not itself require native launchd.
- **Slack-only #1556:** Both Rust Mac suites compile `phoenix_ide`, which includes the changed Slack parser. Main still schedules both builds; the advice does not suggest all four macOS jobs for this transitive compile coverage. The same distinction applies to the model-only #1549.

- **Why observed and old-model counts differ:** #1555 (RC.42) shows two unassigned iOS jobs on its PR. The pinned old workflow would also have picked both macOS app jobs: #1557 added the Cargo PR filters and native launchd job after RC.42. The classifier treats the coupled version edit as a desktop-package change, not a dependency change; exact-source release checks are separate.
- **Two older controls, not in the totals:** #1489 (`63888553a`, a true Cargo dependency edit) selects all five classifier suites; #1189 (`7c5814bec`, a direct Bash change) selects Bash and native launchd. The frozen PR filters select six and one jobs respectively. GitHub actually allocated four and two, under the workflows in force when those PRs ran.

## Timing estimate

Sum the median successful PR execution time per job type: iOS unit **21.7 min** and fixture **38.6 min** (13 each); Mac app **5.3 min** (2); native launchd **5.1 min**, Bash **6.3 min**, Mac helper **0.35 min** (1 each). That gives **882 runner-minutes** for the frozen old PR model, **0** for unlabeled PRs, and **869** if all broad labels are added once per final head (five `ci:macos`, thirteen `ci:ios`, one PR with both), or **818** if every targeted suggestion is followed (two `ci:macos`, thirteen `ci:ios`, one PR with both). The broad scenario is roughly flat despite more jobs: it swaps one expensive simulator pair for more desktop jobs. The small desktop samples make the difference too uncertain to treat as a savings forecast. These are summed runner-minutes, not billed minutes or PR wall time; they exclude queue delays, retries in the model, and earlier PR heads. For example, the observed iOS fixture jobs alone ranged from 32.7 to 64.6 minutes.

## Reproduce or inspect

Run `uv run --no-project --python 3.13 python scripts/replay_apple_ci.py` from a checkout with the historical Git objects. It applies the embedded path lists from the four old workflows at `b30edeb6f` and the new `compare()` classifier and its targeted advice policy to each squash parent → squash. We also fetched the exact final PR heads in a scratch Git repo and compared each to its PR merge base: all 23 cases had the same changed paths, classifier suites, and version-only result. The old model applies the pinned rules to complete local diffs and assumes eligible, non-draft PRs; it does not emulate GitHub's file-list limits or historical workflow revisions.

Observed data came from GitHub's public API on Dec 15, 2026, 16:50–16:52 UTC. Lookup: `GET /repos/scottopell/phoenix-ide/pulls/{number}`, then `/actions/runs?event=pull_request&head_sha={head.sha}` or `?event=push&head_sha={merge_commit_sha}`, then `/actions/runs/{run_id}/jobs?filter=all`. Count ordinary Mac jobs in CI, macOS app, Bash launch settlement and iOS. A slot is one non-skipped job name in a workflow run; count assigned executions by nonzero `runner_id`, deduplicating reused rerun records by run, job name, runner and start time. Sum `completed_at − started_at` only when both are present on an assigned job. For examples see the [#1559 app run](https://github.com/scottopell/phoenix-ide/actions/runs/49561238062), [#1557 app run](https://github.com/scottopell/phoenix-ide/actions/runs/49391465544), and [#1555 iOS run](https://github.com/scottopell/phoenix-ide/actions/runs/49354684409). Diagnostic, manual, release and TestFlight jobs are out of scope. The replay did not apply labels or test GitHub's delivery of label events.
