# Phoenix macOS Desktop Release Requirements

## Scope

This specification owns direct-distribution packaging and publication of Phoenix macOS app archives and cumulatively refines the standalone release asset contract in `specs/production-deployment/requirements.md`.

It does not define Mac App Store packaging, DMG or installer production, Sparkle, a desktop updater, or managed launchd/systemd/bare activation.

## REQ-DESKTOP-REL-001 — Publish paired desktop artifacts

WHEN Phoenix publishes a stable release for a supported macOS architecture,
THE SYSTEM SHALL publish a Phoenix.app archive for that architecture,
SHALL embed the exact signed `phoenix_ide` bytes published separately for that architecture,
AND SHALL prove that the helper version and source identity resolve to the tagged commit.

## REQ-DESKTOP-REL-002 — Preserve standalone server artifacts

THE SYSTEM SHALL publish desktop archives as additions to the standalone server set,
SHALL preserve `phoenix_ide-aarch64-apple-darwin`, `phoenix_ide-x86_64-unknown-linux-musl`, and `phoenix_ide-aarch64-unknown-linux-musl`,
SHALL preserve `phoenix_ide-x86_64-unknown-linux-musl-debug` and `phoenix_ide-aarch64-unknown-linux-musl-debug`,
SHALL link each Linux server once from the size-optimized profile and derive both of its artifacts from that link,
SHALL publish as each `-debug` artifact the symbol file of the exact published server, identified by the same build-id,
SHALL refuse to publish when the server has no build-id, the two build-ids differ, separating symbols changes the server's code, or fewer than half of a sample of Phoenix functions resolve to source lines through the symbol file,
SHALL publish for each macOS server a `phoenix_ide-<target>-dSYM.zip` holding the dSYM of that server's own link, with the same UUID as the signed server published separately and inside Phoenix.app,
SHALL refuse to publish when the macOS server has no UUID, the server, its signed copy and its dSYM differ in UUID, stripping changes the server's code, the stripped server keeps a debug map, or fewer than half of a sample of Phoenix functions resolve to source lines through the dSYM,
AND SHALL build every named artifact from one exact tagged main commit.

A `-debug` artifact describes the size-optimized server that users run. It is not a separately optimized build and is not executable by itself. The same holds for a `-dSYM.zip` artifact.

For the single fixed operation `release-frozen-rc7`, the tagged source is the exact immutable candidate `86071b4cc2ab0f9efdb8a3debf03b8569baf26f9`, whose sole parent is frozen application base `d3b57573ccf8662d05125338aad2307bb03da598`. The base SHALL be an ancestor of `main`; the candidate SHALL differ from that base only by the exact `0.13.2-rc.4` to `0.13.2-rc.7` version edits in `crates/phoenix-ide/Cargo.toml` and `Cargo.lock`. The protected operation SHALL require a completed successful `workflow_dispatch` CI run for the exact candidate, reject any nonempty tag input before fetching the frozen candidate ref, and refuse creation or replacement when the RC7 tag already exists. This narrow exception permits tagged artifacts from that candidate without asserting that the candidate itself is on `main`; it SHALL NOT select or incorporate later `main` application changes. It does not alter the normal tagged-main rule for any other operation and does not authorize deployment or installation.

For the single fixed operation `release-frozen-rc8`, the tagged source SHALL be candidate `d5d2a45651035f58f3231f0dc82fd9ef59b7cb3c`, tree `5ebc83729fc5630f8ffcd03477b0aaac1187982b`, version `0.13.2-rc.8`, and deployment helper digest `936886046a098896cb9656326d705776a66ed9d472161fdafc27f865c40f832e`. The operation SHALL run from the exact current `main` workflow commit, verify immutable candidate ref `candidate/rc8-helper-correction`, candidate ancestry from frozen RC7 `86071b4cc2ab0f9efdb8a3debf03b8569baf26f9`, and `main` ancestry from frozen application base `d3b57573ccf8662d05125338aad2307bb03da598`. It SHALL reject nonempty tag input before candidate qualification, require the latest `workflow_dispatch` CI run for the exact candidate to be completed successfully (without falling back to an older successful run), and refuse if `v0.13.2-rc.8` exists or is not newer than existing supported release tags. It SHALL additionally require protected preparation run `44975553897`, attempt 1, to be completed successfully from `.github/workflows/release.yml` by workflow dispatch at controller `b2af8a67d592a415cdf16e13eaf72c1b648ff072`, with nonexpired `desktop-preparation-aarch64-apple-darwin-<candidate>` and `desktop-preparation-x86_64-apple-darwin-<candidate>` payload artifacts (where `<candidate>` is the full candidate commit above) and the corresponding `headless-acceptance-<target>-<candidate>-44975553897-1-success` artifacts. Missing, unreadable, incomplete, failed, or mismatched qualification evidence SHALL refuse admission. This exception authorizes rebuilding release bytes from the exact candidate through the existing release matrices and publisher, not promoting preparation bytes; preparation artifacts do not establish byte identity or substitute for release-build signing, native acceptance, or publication checks. It SHALL NOT include later `main` application changes or alter the prepare-frozen-rc8 no-tag/no-release contract, REQ-DESKTOP-REL-010, or REQ-DESKTOP-REL-014.

## REQ-DESKTOP-REL-003 — Sign and notarize distributable apps

BEFORE a Phoenix.app archive becomes public,
THE SYSTEM SHALL sign the standalone macOS helper once with a configured Developer ID Application identity,
SHALL verify that identity against configured release authority,
SHALL embed the exact signed helper bytes without mutating them,
SHALL sign the outer app with hardened runtime and a secure timestamp,
SHALL verify the complete signature,
SHALL obtain Apple notarization,
SHALL staple and validate the notarization ticket,
SHALL pass Gatekeeper assessment,
AND SHALL reject the release when protected configuration is unavailable or any check fails.

BEFORE retaining a successfully verified macOS architecture pair for preparation or release,
THE SYSTEM SHALL execute unchanged artifact copies on the matching native host with isolated home, state, database, temporary paths, authentication, and a fresh loopback port,
SHALL verify exact source/version/architecture and instance identity, normal authentication, graceful stop and listener closure, database integrity and foreign keys, and unchanged artifact digests,
AND SHALL retain only sanitized headless verification receipts as separate workflow artifacts, not additional public release assets.

## REQ-DESKTOP-REL-004 — Publish architecture-specific archives

WHEN preparing current `main` or publishing a desktop release,
THE SYSTEM SHALL build one desktop archive for Apple Silicon, the only supported macOS architecture,
SHALL run the build on a matching macOS architecture,
AND SHALL reject an archive whose embedded helper lacks the required architecture.

WHEN an exact-tag retry or fixed operation selects an immutable source whose desktop packager accepts `x86_64-apple-darwin`,
THE SYSTEM SHALL additionally build, verify, natively accept, and require that source's Intel standalone, desktop, and applicable browser CLI artifacts on a matching Intel host,
AND SHALL refuse the operation when the architectures of the selected source cannot be read.

This historical-source rule does not apply to the single-target incident operations under REQ-DESKTOP-REL-012 and REQ-DESKTOP-REL-013.

## REQ-DESKTOP-REL-005 — Checksum the exact release set

THE direct-distribution release surface SHALL publish exactly the five standalone server executables and Linux symbol artifacts, one macOS dSYM, three browser CLI artifacts under REQ-DESKTOP-REL-011, one desktop archive, and `SHA256SUMS`,
AND `SHA256SUMS` SHALL contain exactly one matching SHA-256 digest for each of the ten non-manifest assets.

WHEN retrying a historical tagged source without the browser CLI entrypoint,
THE SYSTEM SHALL omit the browser CLI artifacts from that source's exact artifact contract.

WHEN retrying a historical tagged source that supports Intel macOS under REQ-DESKTOP-REL-004,
THE SYSTEM SHALL retain that source's exact contract of six standalone server executables and Linux symbol artifacts, two macOS dSYMs, two desktop archives, and, when the source includes the browser CLI entrypoint, four browser CLI artifacts.

## REQ-DESKTOP-REL-006 — Keep packaging locally verifiable

THE SYSTEM SHALL provide an unsigned test mode that verifies packaging orchestration, helper provenance, architecture, resolved Info.plist version fields, exact helper bytes, and archive naming without bypassing the signed release path.

## REQ-DESKTOP-REL-007 — Keep incomplete publication private

WHEN an exact-tag publication starts or resumes,
THE SYSTEM SHALL keep incomplete release contents inaccessible to consumers,
SHALL recover private publication work using the exact required asset and checksum set,
AND SHALL make the release public only after exact names, digests, tag identity, and commit identity verify.

IF an already-public release contains the exact required names and digests,
THE SYSTEM SHALL treat retry as an idempotent success without mutating the release.

IF an already-public release is incomplete or differs from the required set,
THE SYSTEM SHALL fail without replacing its assets or moving its tag.

IF the version tag identifies a different commit,
THE SYSTEM SHALL refuse the release from the current commit.

WHEN the immutable tagged source supplies reviewed release notes,
THE SYSTEM SHALL include those notes in the request that makes the verified private release public,
AND SHALL NOT rely on a subsequent edit of a public release to disclose acceptance limitations.

## REQ-DESKTOP-REL-008 — Stamp release-specific app versions truthfully

WHEN packaging a desktop release for a supported stable `X.Y.Z` or release-candidate `X.Y.Z-rc.N` version,
THE SYSTEM SHALL reject the release before tag creation unless `X < 9999`, `Y < 100`, `Z < 99`, and any release-candidate number satisfies `1 <= N <= 98`,
SHALL use `MARKETING_VERSION=X.Y.Z`,
SHALL map versions before `0.13.0` to the established numeric `CURRENT_PROJECT_VERSION=X+1.Y.Z`,
SHALL map `X.Y.Z-rc.N` to `CURRENT_PROJECT_VERSION=X+1.Y.(Z*100+N)`,
SHALL map final stable `X.Y.Z` versions at or after `0.13.0` to `CURRENT_PROJECT_VERSION=X+1.Y.(Z*100+99)`,
AND SHALL verify the built app carries both exact resolved values before publication.

The authoritative helper and release identity SHALL remain the complete SemVer, including `-rc.N`; numeric Apple bundle fields SHALL NOT replace it.

## REQ-DESKTOP-REL-009 — Bound release channels to validated versions

WHEN a release version is validated,
THE SYSTEM SHALL accept only stable `X.Y.Z` or release-candidate `X.Y.Z-rc.N` syntax with a positive bounded `N`
AND SHALL derive the release channel from that version.

WHEN a release candidate is prepared or retried,
THE SYSTEM SHALL produce the same complete signed, notarized, stapled, Gatekeeper-validated, checksummed artifact set as a stable release
AND SHALL keep the GitHub Release private until exact verification succeeds
AND SHALL publish it with `prerelease = true` and `make_latest = false`.

WHEN a stable release is prepared or retried,
THE SYSTEM SHALL publish it with `prerelease = false` and `make_latest = true`.

IF existing private or public release metadata differs from the channel derived from its validated version,
THEN THE SYSTEM SHALL fail without rewriting public metadata or mutating public assets.

Stable promotion SHALL use a new stable version and the normal version-bump release flow; the system SHALL NOT relabel release-candidate bytes as stable or move an existing tag.

WHEN a release workflow is running,
THE SYSTEM SHALL prevent another release workflow from concurrently creating a tag or mutating release publication.

IF GitHub replaces a pending workflow because another release request enters the same concurrency group,
THEN THE SYSTEM SHALL expose that canceled run in Actions history for operator inspection and explicit disposition after the active workflow completes: resume it only when its exact tag and version remain valid, otherwise retain its safe stale-version refusal.

WHEN creating a new release tag,
THE SYSTEM SHALL require its supported version to follow every existing supported release tag.

WHEN publishing a stable draft,
THE SYSTEM SHALL refuse to make it latest if a newer stable release is already latest.

WHEN retrying an existing exact release tag,
THE SYSTEM SHALL preserve the historical tagged build identity while using the protected workflow's current publication verifier.

## REQ-DESKTOP-REL-010 — Protected preparation without release mutation

WHEN an authorized operator requests desktop artifact preparation from `main`,
THE SYSTEM SHALL bind preparation to the exact current `main` commit and source version, run every macOS architecture required by REQ-DESKTOP-REL-004 through the same protected Developer ID signing, notarization, stapling, Gatekeeper, embedded-helper, and checksum verification path used for release artifacts, and retain the resulting artifacts and sanitized verification receipts as GitHub Actions artifacts that are not attached to or published as a GitHub Release.

Preparation SHALL emit receipt schema `1`: operation `prepare-main`, exact full source commit and version, host target, exact standalone basename and SHA-256, and checks for Developer ID signature, hardened runtime, accepted notarization with submission UUID, validated stapled ticket, accepted Gatekeeper, and identical embedded helper bytes. Local receipt validation SHALL NOT authenticate workflow origin; the operator SHALL establish the protected run/source association independently.

WHILE executing preparation,
THE SYSTEM SHALL NOT create or move a tag, create or mutate a GitHub release, run release publication, deploy, or install the prepared artifacts.

The preparation identity SHALL NOT authorize a release version, release tag, stable/RC classification decision, or byte-identical future rebuild. Public release SHALL continue to require the separately authorized version-bump/tag/publication flow.

## REQ-DESKTOP-REL-014 — Fixed corrected-candidate preparation

WHEN an authorized operator selects `prepare-frozen-rc8` from the exact current protected `main` workflow,
THE SYSTEM SHALL prepare both macOS architectures supported by that source from immutable candidate `d5d2a45651035f58f3231f0dc82fd9ef59b7cb3c`, tree `5ebc83729fc5630f8ffcd03477b0aaac1187982b`, version `0.13.2-rc.8`, with release-bound `scripts/launchd_deploy_helper.py` SHA-256 `936886046a098896cb9656326d705776a66ed9d472161fdafc27f865c40f832e`.

This fixed source exception to REQ-DESKTOP-REL-010 SHALL require the candidate ref to match the immutable pin, candidate ancestry from frozen RC7 `86071b4cc2ab0f9efdb8a3debf03b8569baf26f9`, that RC7 commit's parent matching frozen application base `d3b57573ccf8662d05125338aad2307bb03da598`, `main` ancestry from that application base, exact manifest/lockfile version and helper digest, and the latest exact-candidate `workflow_dispatch` CI run to be completed successfully. It SHALL reject tag input and SHALL NOT accept source, version, or CI-run selection inputs. The controller SHALL be materialized outside candidate source from the exact workflow commit, not supplied by the candidate checkout. Preparation SHALL NOT incorporate other `main` application changes or introduce independent helper trust.

Both pairs SHALL pass the existing protected signing, notarization, staple, Gatekeeper, architecture, embedded identity, checksum, protected-material cleanup and native headless acceptance gates. Schema-1 packaging receipts SHALL remain unchanged; a separate sanitized provenance artifact SHALL bind candidate commit/tree/version, deployment Python helper path/digest, distinct workflow controller commit, preparation run/attempt, and the successful qualification CI run/attempt selected by the gate. That Python helper digest SHALL NOT be represented as the compiled server executable digest. The exact-candidate CI SHALL exercise the actual release-selected/materialized deployment helper's source identity, protocol and fixture checks.

The operation SHALL retain only preparation Actions artifacts and sanitized evidence. It SHALL NOT create or move tags, mutate or publish a GitHub Release, build Linux publication assets, deploy, install, or imply production performance or compatibility admission. Its separate provenance SHALL distinguish the fixed operation from the unchanged packaging receipt's `prepare-main` label; that receipt alone SHALL NOT establish protected workflow origin or normal-current-main preparation. Publication and rollout require separate authorization and qualification of the exact bytes being used.

For the fixed operation `prepare-frozen-rc9`, the same preparation-only contract SHALL apply independently to candidate `35ee3cacf590e755d62b88ed4f140b7ae4d7acc8`, tree `57fa3c14e2830d06a629026086268c2e96279cd0`, version `0.13.2-rc.9`, helper SHA-256 `ef126688b3b194bcb3ee7466011be66858a72f40a1f71b0d497825d9594fdb3e`, and immutable ref `candidate/rc9-helper-qualification`. Frozen RC7 `86071b4cc2ab0f9efdb8a3debf03b8569baf26f9` SHALL be its sole direct parent. Its complete changed-path set SHALL be `.github/workflows/ci.yml`, `Cargo.lock`, `crates/phoenix-ide/Cargo.toml`, `scripts/launchd_deploy_helper.py`, `tests/devpy/test_backup_comparator.py`, `tests/devpy/test_backup_verification_scale.py`, `tests/devpy/test_simple_launchd_helper.py`, `tests/integration/backup_verification_scale.py`, and `tests/integration/qualify_release_helper.py`; both version-bearing files SHALL equal RC7 bytes except their own-package version replacement. The pinned tree SHALL bind all bytes and modes. The exact current-main controller, application-base ancestry, latest exact-candidate manual CI, protected two-architecture security/native gates, external controller materialization, unchanged packaging receipts, and separate provenance obligations above SHALL apply to this identity. Provenance SHALL identify `prepare-frozen-rc9`; RC8 source or preparation evidence SHALL NOT qualify RC9. Exact-candidate helper qualification SHALL require ordinary successful execution of both pre-migration proof-publication witnesses; skipped or expected-failure witnesses SHALL NOT qualify. This operation SHALL NOT admit RC9 publication, tag creation, deployment, or installation, nor change RC8's fixed operations or pins.

For each fixed preparation operation, a failed, incomplete, unreadable, or mismatched source or latest CI predicate SHALL refuse preparation; an older successful run SHALL NOT substitute.

Carrying out either fixed preparation requires operator authorization independently of the existence of its controller implementation.

## REQ-DESKTOP-REL-011 — Publish standalone browser CLI binaries

WHEN the immutable release source includes the browser CLI entrypoint,
THE SYSTEM SHALL build and publish `phoenix-browser-aarch64-apple-darwin`, `phoenix-browser-aarch64-unknown-linux-musl`, and `phoenix-browser-x86_64-unknown-linux-musl` from that same exact tagged commit,
SHALL include those bytes in the exact private/public asset and checksum verification,
AND SHALL execute browser-free help and schema discovery on each matching native build host before publication.

BEFORE publishing a macOS browser CLI binary,
THE SYSTEM SHALL sign it with the configured Developer ID Application authority, hardened runtime, and secure timestamp,
SHALL strictly verify the signature and configured team,
AND SHALL require accepted Apple notarization of the signed bytes.

Browser CLI publication SHALL NOT change the protected desktop-only preparation asset or receipt contract.

## REQ-DESKTOP-REL-012 — Exact ARM packaging incident preparation

WHEN an authorized operator selects `prepare-incident-237100-arm64` from the protected `main` workflow,
THE SYSTEM SHALL prepare only `aarch64-apple-darwin` from immutable candidate `237100c79d9ce672867b284167a099fa0b7a2bcf`,
SHALL verify that candidate is an ancestor of `origin/main`, its source version is exactly `0.13.0-rc.4`, and its complete `crates/phoenix-db/src/migrations.rs` git object has SHA-256 `a4eb047e59b21997ea068f1bd5e97c9c943f74a4c5670cdd8ff8ac10ffd5eee6`,
AND SHALL reject candidate, target, or release-tag selection inputs.

The controller SHALL come from the exact workflow commit, distinct from the candidate, and SHALL materialize outside the candidate workspace after its clean native build. Candidate checkout, packaging source, embedded identity, and receipt schema `1` SHALL remain unchanged. A separate sanitized provenance artifact SHALL record the operation, full controller and candidate commits, target, workflow run and attempt, and retry policy. Its operation SHALL distinguish this single-architecture preparation from normal `prepare-main`; the unchanged packaging receipt SHALL NOT alone establish incident workflow origin.

Only exact `xcrun stapler staple <app>` and `xcrun stapler validate <app>` invocations for the candidate packager's absolute ARM `Phoenix.app` path under `RUNNER_TEMP` SHALL receive retries. The wrapper SHALL delegate every other invocation, including notarization and credential-bearing arguments, unchanged to absolute `/usr/bin/xcrun` without adding argument logging. It SHALL suppress stapler child output and emit only static retry/failure messages. Only service response code `68` SHALL allow at most four attempts with delays of 10, 30, and 60 seconds, a 45-second command timeout and a 300-second execution/retry deadline per invocation. The nominal maximum scheduled command time plus retry delays SHALL be 280 seconds (`4 × 45 + 10 + 30 + 60`). Other failures, including invalid ticket data code `65`, SHALL fail immediately. Timeout or cancellation SHALL SIGKILL the child process group and reap the child before failing packaging; timeout SHALL NOT itself authorize retry. Mandatory reaping can exceed the execution/retry budget when the kernel cannot immediately terminate a process; the budget SHALL NOT imply an absolute wall-clock termination guarantee. The protected packaging step SHALL have a 30-minute runner timeout as an outer guard, without shortening the native build step.

The incident SHALL retain every candidate-owned signature, accepted notarization, staple validation, Gatekeeper, embedded-helper, checksum, protected-material cleanup and native headless acceptance gate before retaining qualified payload artifacts. It SHALL NOT create or move tags, mutate or publish GitHub Releases, deploy, install, or expand compatibility admission under `specs/compatibility/requirements.md` REQ-COMP-015. Normal `prepare-main` and release operations SHALL continue to require every macOS architecture under REQ-DESKTOP-REL-004 without this wrapper.

## REQ-DESKTOP-REL-013 — Exact Linux artifact incident preparation

WHEN an authorized operator selects `prepare-incident-237100-linux-x86_64` from the protected `main` workflow,
THE SYSTEM SHALL prepare only `x86_64-unknown-linux-musl` from immutable candidate `237100c79d9ce672867b284167a099fa0b7a2bcf`,
SHALL verify that candidate is an ancestor of `origin/main`, its source version is exactly `0.13.0-rc.4`, and its complete `crates/phoenix-db/src/migrations.rs` git object has SHA-256 `a4eb047e59b21997ea068f1bd5e97c9c943f74a4c5670cdd8ff8ac10ffd5eee6`,
AND SHALL reject candidate, target, or release-tag selection inputs.

The operation SHALL build from a clean checkout of that exact candidate using the controller from the exact protected workflow commit, distinct from the candidate. It SHALL verify the resulting artifact is the exact nonempty statically linked ELF64 x86-64 asset with embedded version `0.13.0-rc.4` and full candidate commit identity. Its Actions artifact SHALL contain exactly two files: `phoenix_ide-x86_64-unknown-linux-musl-prepared-237100c79d9c` and `LINUX-PREPARATION-RECEIPT-x86_64-unknown-linux-musl.json`.

The schema-1 receipt SHALL contain exactly these top-level fields: `schema` (`1`), `operation` (`prepare-incident-237100-linux-x86_64`), `target` (`x86_64-unknown-linux-musl`), `version` (`0.13.0-rc.4`), `commit` (the full candidate commit), `controller_commit` (the distinct full workflow commit), `registry_sha256` (the complete candidate registry digest above), `run_id` and `run_attempt` (positive integers), `event` (`workflow_dispatch`), `ref` (`refs/heads/main`), `sha256` (an object with only the prepared artifact basename mapped to its lowercase SHA-256), and `checks` (an object containing only `clean_source`, `static_elf`, and `embedded_identity`, each equal to `verified`). The receipt SHALL be generated only after verifying the clean source, ELF architecture/static linkage, and embedded identity; no other field, file, checksum manifest, or runtime data is part of this payload.

After finalizing the validated receipt, the workflow SHALL hash its exact bytes. Only after successful artifact upload SHALL it publish `receipt_sha256` and `artifact_id` as successful job outputs and record them in authenticated Actions run evidence together with repository/workflow identity, run ID, run attempt, full application and workflow-controller commits, and receipt basename. Failed validation or upload SHALL NOT publish successful receipt evidence. This receipt-byte digest SHALL NOT be represented as the uploaded archive digest or stored as a receipt self-hash or third payload file. The operator SHALL obtain the expected digest independently from the authenticated selected run evidence, never by hashing the mutable local payload directory; the installer admission value is `--expected-preparation-receipt-sha256 <lowercase-64-hex>`.

This operation SHALL NOT create or move tags, mutate or publish GitHub Releases, deploy, install, or expand compatibility admission under `specs/compatibility/requirements.md` REQ-COMP-015. It SHALL NOT authorize any other candidate, version, Linux architecture/target, operation, or ordinary preparation/release behavior. Its Linux target does not alter REQ-DESKTOP-REL-012's ARM-only operation or the normal macOS preparation/release requirements.

Artifact production alone grants no deployment or compatibility authority. The exact prepared-systemd source is admitted only under `specs/compatibility/requirements.md` REQ-COMP-016 and `specs/production-deployment/requirements.md` REQ-PD-029, including independent receipt-digest admission. No bare-Linux activation, downgrade, predecessor rollback, or other deployment source is admitted.

## REQ-DESKTOP-REL-015 — Qualify ordinary release source with exact-source CI

AT initial workflow admission for an ordinary version-push release or exact-tag retry, BEFORE downstream tag or publication jobs can run, THE SYSTEM SHALL identify the latest GitHub Actions run of `ci.yml` triggered by `push` on `main` whose head commit is the exact release source commit, SHALL wait up to 3600 seconds for that run to complete, AND SHALL proceed only when it completes successfully.

An automatic release SHALL require a change in the Phoenix server package version between the main push event's exact `before` and source commits. Release and CI SHALL use the same version comparison; a manifest edit that leaves the package version unchanged is not a release. A later workflow invocation SHALL NOT replace a release already waiting in the publication queue.

For sources that include release-helper CI, the successful run SHALL also contain successful `ubuntu-latest` and `macos-15` release-helper jobs and a matching receipt from each successful upload in the selected attempt. The receipts SHALL identify the exact source, platform, tested helper, materializer, harness and test suite. A successful helper job retained in the selected attempt may supply its own receipt; a skipped or failed job cannot borrow an older receipt. A source on main before release-helper CI existed SHALL still require successful exact push CI, without requiring jobs that did not yet exist.

The gate SHALL fail closed on an Actions API error, timeout, any conclusion other than success, or missing, expired or mismatched required receipts. It SHALL NOT substitute a pull-request run, a parent or other commit's run, or another workflow, including coalesced Apple CI. This requirement applies to historical exact-tag retries as well as new ordinary version pushes; a historical source without qualifying exact-source evidence SHALL be refused.

A successful gate is an admission snapshot for that Release run. A partial rerun that retains the successful gate MAY reuse that admission; rerunning the gate SHALL requalify the exact source. The gate is not continuous monitoring of CI during builds or publication.

This gate does not change the fixed `release-frozen-rc7` publication exception in REQ-DESKTOP-REL-002, the fixed `prepare-frozen-rc8` operation in REQ-DESKTOP-REL-014, or normal/incident preparation operations. It grants no deployment, installation, or compatibility authority.
