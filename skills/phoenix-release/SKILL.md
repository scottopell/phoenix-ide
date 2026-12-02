---
name: phoenix-release
description: Cut a new phoenix-ide version by merging a version-bump PR, which triggers GitHub Actions to tag, build, and publish the binary, then replace the auto-generated release notes with a sub-agent-drafted, human-reviewable changelog. Use when the user says "cut a release", "publish a version", "ship vX.Y.Z", "tag a new release", or asks how to publish.
---

# Phoenix IDE Release

End-to-end: open a version-bump PR → merge it → CI tags, builds, and publishes the binary → replace the auto-generated notes with a polished, human-reviewable changelog via `gh release edit`.

The CI half is fully automated. `.github/workflows/release.yml` fires when a change to `crates/phoenix-ide/Cargo.toml` lands on `main`; it reads the version, creates the `vX.Y.Z` tag **at that main commit**, and builds + publishes. Nobody pushes a tag by hand — that makes "tag is `v`-prefixed" and "tag points to a main commit" structural, not disciplinary. The interesting work is (1) the version bump and (2) writing notes that a human would actually read.

## Preconditions

- Clean working tree on `main`, in sync with origin.
- Local `gh` authenticated with push + release-edit rights on `scottopell/phoenix-ide`.
- The user has explicitly authorized the release. Push and tag operations are shared-state — never proceed without confirmation.

## Optional pre-release desktop preparation

When the user authorizes signing/notarization preparation but has not authorized a version, tag, or publication, dispatch the exact current `main` commit through the protected preparation operation:

```bash
gh workflow run release.yml --ref main -f operation=prepare-main
```

This runs only the production macOS signing/notarization matrix and retains commit-qualified Actions artifacts plus sanitized receipts. It does not create or move a tag, build Linux release assets, create or mutate a GitHub Release, publish, deploy, or install. Actions artifacts in this public repository are not confidential; they are qualification artifacts not attached to a GitHub Release. Preparation does not authorize a version or promise byte-identical future release builds.

## Step 1 — Decide the version

Read current version from `crates/phoenix-ide/Cargo.toml` (the root `Cargo.toml` is workspace-only since the `crates/` restructure — it has no `[package]` block).

```bash
grep -m1 '^version' crates/phoenix-ide/Cargo.toml
git tag --sort=-creatordate | head -5
git rev-list <last-tag>..HEAD --count   # how much accumulated
```

Choose the exact target with the user. Supported targets are stable `X.Y.Z` and bounded release candidate `X.Y.Z-rc.N`. With no explicit target the helper proposes the next version from authoritative remote release tags: stable advances the patch and RC advances `rc.N`. Never infer a major bump or promote an RC to stable automatically. The exact target still requires user authorization before the helper may create shared state.

## Step 2 — Open the version-bump PR (requires user authorization)

The release is triggered by a bump landing on `main`, so this step opens the PR; merging it (Step 3) is what actually ships. Get explicit go-ahead before opening it.

The helper script bumps `crates/phoenix-ide/Cargo.toml` on a fresh branch off `origin/main`, commits, pushes, and opens the PR. It does **not** create a tag — the workflow does that on merge.

```bash
./scripts/tag-release.sh vX.Y.Z        # stable; v-prefix optional
./scripts/tag-release.sh vX.Y.Z-rc.N   # release candidate; v-prefix optional
```

It refuses if the exact stable or RC tag already exists, if the target syntax/bounds are unsupported, if the target does not follow every supported remote release tag, or if Cargo.toml is already at that version. `main` is branch-protected — never try to commit the bump straight to `main`; it will be rejected. The script always routes through a branch + PR for exactly this reason.

You do *not* hand-craft or push a tag. A tag pushed by a human is the historical source of two failures this flow now prevents by construction: a missing `v` prefix (silently no-ops the old `v[0-9]+.*` trigger) and a tag pointing off-`main`. The workflow generates the `v`-prefixed tag at the merged main commit instead.

## Step 3 — Merge the PR, wait for the build, verify the release

Merge the bump PR only after the user separately authorizes release publication. The workflow tags the resulting `main` commit, builds the standalone and desktop artifacts, verifies the private draft, and then publishes it.

```bash
gh run watch $(gh run list --workflow=release.yml --limit 1 --json databaseId -q '.[0].databaseId') --exit-status
bash scripts/verify-published-release.sh scottopell/phoenix-ide vX.Y.Z stable \
  phoenix_ide-x86_64-unknown-linux-musl \
  phoenix_ide-aarch64-unknown-linux-musl \
  phoenix_ide-x86_64-unknown-linux-musl-debug \
  phoenix_ide-aarch64-unknown-linux-musl-debug \
  phoenix_ide-aarch64-apple-darwin \
  phoenix_ide-aarch64-apple-darwin-dSYM.zip \
  phoenix-browser-x86_64-unknown-linux-musl \
  phoenix-browser-aarch64-unknown-linux-musl \
  phoenix-browser-aarch64-apple-darwin \
  Phoenix-macos-aarch64-apple-darwin-vX.Y.Z.zip
gh release view vX.Y.Z --json url -q .url
```

The verifier downloads by captured asset IDs and checks the exact eleven-name set, `SHA256SUMS`, downloaded bytes, GitHub-reported digests, stable-release classification, and tag identity. Expect status `success` and eleven assets: server and browser CLI binaries for `aarch64-apple-darwin`, `aarch64-unknown-linux-musl`, and `x86_64-unknown-linux-musl`; a `-debug` symbol file for each Linux server; the macOS server's dSYM as `phoenix_ide-aarch64-apple-darwin-dSYM.zip`; the Apple Silicon `Phoenix.app` ZIP; and `SHA256SUMS` covering all ten payload assets. Releases published before the dSYM was added have no `-dSYM.zip`: leave it out when verifying them. A historical tag keeps the set its own source declares: when `git grep -F 'x86_64-apple-darwin)' vX.Y.Z -- macos/Phoenix/scripts/package-desktop-release.sh` matches, add `phoenix_ide-x86_64-apple-darwin`, `phoenix_ide-x86_64-apple-darwin-dSYM.zip`, `phoenix-browser-x86_64-apple-darwin`, and `Phoenix-macos-x86_64-apple-darwin-vX.Y.Z.zip` (fifteen names with the manifest); when the source has no browser CLI, omit every browser name. `retry-release` selects the same set from the tagged source, so retrying an Intel-era tag still uses the `macos-15-intel` runner. A `-debug` file holds symbols for the exact published server (same build-id), not a runnable binary: keep it beside the server under its published name for gdb to find it, or pass it to `addr2line -e`. A tag published with a runnable `--release` build under that name keeps it: publication never changes a published tag and refuses differing digests. The release body at this point is GitHub's auto-generated "What's Changed" list — keep it as a fallback but replace it in the next step.

For an explicitly authorized RC, substitute the exact `vX.Y.Z-rc.N` tag and `rc` channel. Verify GitHub reports `prerelease=true` and `isLatest=false`; artifact names include the full RC tag. RCs use the same signed, notarized, stapled, Gatekeeper-validated, checksummed path. Final stable promotion is a new version bump and build, never relabeling RC bytes.

If the build fails, do not retry blindly. Open the run and fix the underlying issue. An exact-tag manual retry uses `gh workflow run release.yml --ref main -f operation=retry-release -f tag=vX.Y.Z` (or the exact RC tag) and may run only when that existing tag still points at the exact `main` commit. The publisher may recover an incomplete private draft, but it never replaces a differing public release or moves a tag. Never `--force` a tag.

Release operations use one non-cancelling concurrency group across tag creation, builds, and publication; preparation uses a separate non-cancelling group so it cannot replace a pending release. GitHub keeps at most one pending run in a concurrency group, so a third overlapping request can visibly cancel and replace the older pending run. This is not a lossless queue. After the active release finishes, inspect every canceled release workflow: resume it only if its exact tag and version remain valid; otherwise record the intentional stale-version refusal. Exact-tag and private-draft retries converge without moving tags or mutating a differing public release, while an older version safely refuses after a newer release exists.

## Step 4 — Draft polished release notes via sub-agent

The auto-generated notes are a commit dump. For any release with >20 commits, swap in a sub-agent-drafted writeup.

**Spawn a `general-purpose` agent with the verbatim prompt in [`release-notes-prompt.md`](release-notes-prompt.md).** Substitute the version pair (`v0.6.0..v0.7.0` etc.) and the release URL. The prompt does its own investigation: walks the commit range, reads PR bodies, checks `tasks/` for richer context, skims new `specs/` dirs, and emits markdown ready to pipe into `gh release edit`.

The prompt deliberately:

- Tells the agent *not* to post the notes — output text only, you review before posting.
- Constrains length and structure (Highlights / New features / Fixes / Performance / Under the hood / Upgrading / Full changelog).
- Demands a separate "judgment calls" section so you know what was bucketed where.

## Step 5 — Verify the agent's flagged uncertainties

The sub-agent will end with a "judgment calls" paragraph naming anything it inferred or couldn't confirm. **Verify each one before posting.** Typical things to check:

- **Migration/schema claims** — grep `crates/phoenix-ide/src/db/migrations.rs` and `crates/phoenix-ide/src/db.rs` for any column or table the notes mention. (Some columns are added via the older init-time `ALTER TABLE … IF NOT EXISTS` pattern in `db.rs`, not the versioned runner in `db/migrations.rs`; both run on startup, but the wording of "table vs column" matters.)
- **Env var / config claims** — grep the named identifier in `crates/`. Confirm the semantic the notes describe matches the code.
- **"Removed" claims** — `git log --diff-filter=D --summary v<prev>..HEAD` to confirm files actually gone.

Fix any wording the verification surfaces. Don't post inaccurate notes — the changelog is the highest-visibility doc in the repo.

## Step 6 — Prepend the AI-generated banner and post

Every AI-drafted release body **must** begin with this banner verbatim, before any other content:

```markdown
> _The notes below this line are AI-generated from the v<prev>..v<new> commit and PR history. A human exec-summary may appear above this banner._
```

The banner exists so the user can optionally write their own exec summary above it later without retroactively making the AI section look human-authored. Don't move it, don't reword it, don't drop it on the grounds that "the user will know" — the audience for the banner is future readers, not the current session.

Then post:

```bash
gh release edit vX.Y.Z --notes-file /tmp/v<X.Y.Z>-notes.md
gh release view vX.Y.Z --json url -q .url
```

Print the URL back to the user. Done.

## Anti-patterns

- **Pushing a tag by hand.** Tagging is the workflow's job now. A hand-pushed tag is how you get a missing `v` prefix or a tag that points off-`main`; the merge-triggered flow exists to make both impossible. Bump via PR (Step 2) and let the merge tag for you.
- **Force-pushing a tag to "fix" notes.** Re-edit the release body via `gh release edit` — the tag and binary stay valid.
- **Letting the sub-agent post directly.** It does not see the verification step. Always human-review then post.
- **Dropping the AI banner because "this one's really good".** It's a structural marker, not a quality disclaimer.

## Related skills

- `phoenix-deployment` — deploying a built release to production (separate from publishing it on GitHub).
- `phoenix-development` — `./dev.py up/check` etc., used during the optional pre-release sanity build.

## Direct-distribution boundary

The release workflow produces Developer ID signed and notarized direct-distribution ZIPs. It does not produce a Mac App Store package, DMG, installer, Sparkle feed, or desktop updater. Protected signing/notarization configuration and clean-host acceptance remain release-readiness gates outside this skill.
