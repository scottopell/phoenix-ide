# RC39 runtime attempt — candidate API reached, model/provider harness refused

**NO-GO. Runtime component failed; seven non-cutover lifecycle reports passed.**

- Controller: `a5497c3a8bae79b86a9deb105473e9383f8283c3`.
- Run [47999882630](https://github.com/scottopell/phoenix-ide/actions/runs/47999882630), job `147252167750`, attempt 1: **failure**.
- Artifact `16141023061`, 108254969 bytes; original ZIP SHA256 `d8f9f70b71c4302578dea90216ca532ab3cfe62d9e644ddacb8e35b1e8253e16`.
- Separate exact-controller normal CI [47999889435](https://github.com/scottopell/phoenix-ide/actions/runs/47999889435): **success**. This does not turn qualification green.

## Observed execution

All guests passed input ownership; cutover also passed genuine201 metadata admission. Seven cases emitted expected terminal results: `premarker` → `activation_failed_rolled_back`; `postmarker`, `postmarker-cli-recovery`, `migration68-repair-replay` → `committed`; `postmarker-config-tamper`, `postmarker-helper-tamper`, `postmarker-lsof-unavailable` → `current_forward_failed` (expected refusal). Cutover did not emit a passing report.

The bounded original runtime archive was exported successfully from the same `legacy.ROOT / runtime` directory written by the journey. Its component receipt is false, not an admissible component pass. It records genuine201 fixture export, two rc39 migration-only passes with preservation, the exact candidate PID/hash/database/listener check, and owned process cleanup. It does **not** establish continuation/delivery/reopen.

`cutover/runtime-candidate-first.stdout.txt` records the actual `/chat` rejection: `Model 'claude-sonnet-4-5' has no declared output-token maximum`, HTTP400. The fixture selected a model absent from RC39's built-in model declarations. `cutover/runtime-provider.jsonl` separately records an unexpected GET501 at inference step 0. That historical record lacks the path; exact RC39 source shows startup listing refresh derives GET `/v1/models` from the configured `/v1/messages` endpoint. It does not justify accepting arbitrary GETs. Both are harness defects; neither proves a candidate product failure or runner/admission failure.

The corrected controller selects RC39's built-in Anthropic `claude-sonnet-4-6` (declared 128000 output maximum), supports only the exact deterministic listing response, separates validated discovery logs from the required inference triplet, and retains bounded chat error bodies. Local tests and independent review are not a hosted component pass.

## Retention

All **84 original** `receipts.sha256` entries verify unchanged. `archive-members.json` inventories all **107** original ZIP members. `host-source/source.tar.gz` decompresses to the exact original source archive, checked equal to `git archive a5497c3a8bae79b86a9deb105473e9383f8283c3 docs/qa/systemd-prefix65-to201 docs/qa/systemd-prefix65-to202 scripts/systemd_deploy_helper.py`. The complete ZIP remains at `/tmp/rc39-a549.zip` on the diagnostic host; large executable/nested fixture archives are not duplicated in Git. Hosted retention is finite.

`cutover/runtime-failed-evidence.tar.gz` retains the original serial frame's decoded bytes, SHA256-verified with bounded compressed/expanded sizes, regular/directory-only members, unique safe paths and member count. It is retained without filesystem extraction. Selected candidate/provider/component text members are copied unchanged alongside it for inspection. `retention.sha256` covers retained files except itself, including these additions; the original receipt checksum list does not claim to cover added metadata or this README.

Full qualification remains blocked on exact assistant/tool-origin replay, runtime foreign/scope/archive refusal, and in-flight restart settlement. No modified candidate, user data, on-host/restored production admission, merge, deployment, live service or Homelab operation is represented here.
