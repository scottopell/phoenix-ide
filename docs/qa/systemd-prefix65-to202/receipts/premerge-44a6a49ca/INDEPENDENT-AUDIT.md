# Corrected baseline independent evidence audit

Parent transcription of read-only reviewer `d2fbd004-553c-419e-bc14-fa0dfb75dd9a`, same run ID. Review was against the retained archive/files and exact local Git sources, without builds, guest execution, network or writes.

## Verdict

**Bounded no-AVX candidate migration PASS; not full qualification, startup or candidate no-op evidence.** Export retention has a defect: the semantic-report text is truncated by interleaved systemd output. Raw bytes remain unchanged. The parent separately reconstructed the JSON in `derived-semantic-report.json`, with exact source line/hash/transformation provenance in `derived-report-provenance.json`. This is an audit reconstruction, not an original machine-readable export.

## Independently checked

- Artifact16176512048, run48077566156: ZIP65,435 bytes, SHA256 `12286464fddaedbe92bcf1316eef468313eb8da507d9d6fd928aa40152707f64`, API match, CRC valid, 15 unique safe members without symlinks; all extracted bytes match and all13 receipt checksums verify.
- Clean source44a6a49cae25cf1f87bac4280719a0ff254869af, attempt1, musl release-min; all26 manifest source hashes match exact Git. Candidate SHA `15b2a3e9014fcd2aa4484da259ac7a78ec9ba13b4db26e91f021e482e4ba7a93`, runtime identity version0.13.2-rc.38/full44a6 SHA. This is not published rc38 or RC39.
- Full migration ledger matches exact source:199 entries through202, only holes99/154/157. Whole migration-registry source SHA-256 `8c72c24fa75fffb940c5b36d0221ec0c57a9a1d3adc2f26875088eff438ba38f`. Synthetic input DB hash and validator/payload recipe identities checked.
- Serial CPU flags lack avx/avx2/bmi1/bmi2; payload hashes verified. Historical published rc38 reproduces SIGILL132; fresh-copy44a candidate exits0 and emits BASELINE_CANDIDATE_MIGRATION=VERIFIED.
- Exact validator checks binary/input identities, invokes candidate migration once, compares complete ledger, integrity=ok/FKs empty, ordinary/historical/Close semantics before success. Serial fragments reconstruct the full matching report.

## Limits and follow-up

No second candidate invocation/no-op assertion exists in this probe. Historical host-evidence JSON is rc38/0518de3 through201, not guest44a through202. Guest ZIP contains no ELF/input or postmigration DB, so those cannot be rehashed/queried from this ZIP alone. Parent subsequently downloaded the separately API-bound candidate ZIP and independently rehashed ELF/debug/manifest; see `candidate-artifact-audit.json`. This is a parent follow-up, not part of the original reviewer verdict.

Metadata retains qualification_pass=false/server_startup_tested=false. No protected service/socket/reboot/rollback, production data, latest-main, release or replay claim follows.

**TODO before using this generic baseline as machine-readable evidence:** replace grep-based serial-report extraction with an existing reliable guest export/encoding mechanism and fail on invalid/missing JSON, with a regression for shutdown interleaving. This discovered harness-retention issue is recorded, not silently treated as resolved by reconstruction. No cosmetic rerun of passing RC39 cases is justified. The failure does not alter the narrowly supported migration result above.

The registry-contract fix also received independent read-only review `0b114aeb-233b-4b79-aadd-49c5278245e0`: historical65/201 commits retain exact contracts/pinned registry digest; default201 rejects current202 while explicit202 accepts the full sequence. Reviewer found no concrete blocker. Local113 focused tests and devpy/spec-shape/cargo-fmt results are retained verbatim.

On-host checklist received read-only review `0aff9f34-6219-4b14-99b2-11a254a96665`: copy-only candidate migration is distinct from canonical protected helper activation, which has no shipping alternate-path dry-run. No execution authorization is implied.

## Independent follow-up

Same child, follow-up run `continued-run:tool-result:36:1fe6457c-92ec-4eed-9caf-d16317febe67:call_1ef145cc72874e158338b8d28b87135b`, independently reproduced the parent reconstruction byte rules (raw lines835/864), parsed equality with the derived document, checked all199 ledger entries and integrity/semantic fields, and rehashed the private candidate ZIP/four members. Candidate manifest is byte-identical to the guest manifest; full source/version/ELF/API bindings match. **PASS** for reconstruction and artifact binding. No substantive overclaim found in corrected-baseline portions of PREMERGE/audit; broader delivery/host/replay sections were read but not independently requalified in that follow-up. The private ZIP is not part of committed evidence, and the report export TODO/no-op absence remain.
