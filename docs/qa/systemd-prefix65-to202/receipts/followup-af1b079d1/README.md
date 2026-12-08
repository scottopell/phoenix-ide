# Second runtime-only follow-up: synthetic cwd rejection

- Controller: `af1b079d17393f1bff9661c285950e01c1002a55`.
- Hosted run: [48020975089](https://github.com/scottopell/phoenix-ide/actions/runs/48020975089).
- Artifact: `16148693797`; original ZIP size: 8,459,756 bytes. Its verified SHA-256 is recorded in `artifact-zip-receipt.json` and matches `artifact-metadata.json`.
- Candidate: `259791e33667eccdebf741d3d3f7ffdf54b77a09`, binary SHA-256 `f1b6f4ad2b19513918c6fcdc5a79bd1746fea7fdce09bf824b4637c36f6107c8`.
- Result: **failed; no runtime component pass, no exact-origin replay, no full qualification**. This is a synthetic-fixture/harness failure, not an external runner gate or evidence that the targeted product assertions failed.

Unlike the first follow-up, this attempt retained the failed runner's report and evidence archive. `runtime-evidence/cutover/runtime-followup-report.json` records `component_failed` and four failed cases: `foreign`, `scope`, `archive`, and `restart`. Each records `HTTPError: HTTP Error 400: Bad Request`.

The original `runtime-evidence/cutover/runtime-evidence.tar.gz` contains each case's `candidate-first.stdout`. Those logs identify the cause: `Rejected invalid persisted conversation cwd`, with cwd `/tmp/phoenix-runtime-synthetic` and `No such file or directory (os error 2)`. The subsequent `POST /api/conversations/{id}/chat` returned 400. The foreign case names `synthetic-foreign-parent`; the other three name `synthetic-runtime-successor`. The controller source calls this kickoff before the targeted runtime checks. The cases therefore do not establish foreign/scope isolation, archive behavior, or restart delivery. The repair belongs to the fixture setup; weakening cwd validation or runtime assertions is not justified by this evidence.

The original host summary is retained unedited, including its `status: pending`, `runtime_component: false`, and `runtime component failed` failure entry. That literal pending field is not a successful or still-running verdict: the guest report and hosted job establish failure. This run does not supersede the separate eight-case lifecycle/runtime component pass from run `48009354116`; full qualification remains **NO-GO**.

## Retention audit

All 17 entries in the original `runtime-evidence/receipts.sha256` were independently verified, and all retained runtime files match the original downloaded ZIP. Originals were not rewritten. `RETENTION-SHA256SUMS` is a separate inventory of this retained directory, excluding itself.

The retained `runtime-controller-source.tar.gz` is 107,504 bytes. All 26 regular members were independently compared byte-for-byte with Git blobs at the exact af1 controller (not the working tree). Both this source tar (35 members) and the inner evidence tar (197 members, 133 regular files) have unique relative paths, no traversal components, and no links or special members. Inspection read archive members in memory only; no archived code was executed and neither archive was extracted. See `controller-source-file-verification.json` for member hashes and `independent-retention-audit.json` for the independent audit results.

The first follow-up's oversized original source archive remains protected server-local evidence under `.phoenix/qa-evidence/`; its receipt is in the sibling `followup-9469d9890` directory. It was not deleted or replaced by this smaller archive.
