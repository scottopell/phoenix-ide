# Architecture Decision Records

This is Phoenix's shared project-level ADR chain. Each ADR records one design or
methodology decision, frozen at the moment it was made. ADRs explain why a path
was chosen; they are authoritative history, not a live behavioral contract.

The live behavioral contract remains `requirements.md` plus `.allium` where an
Allium spec exists. Status and verification coverage live in `executive.md`.

The local Coordinator home decision is [ADR-101](101_coordinator-instance-owned-nonproject-home.md), affecting REQ-GR-006/007/013/016–018.

The departing-document delivery evidence decision is [ADR-122](122_pagehide-delivery-uses-collector-and-export-evidence.md), affecting REQ-CVT-004/005/006.

Complete exported span capacity is governed by [ADR-118](118_preserve-complete-span-schemas-with-bounded-capacity.md), affecting REQ-CVT-005/006/007.

Controlled-functional build isolation is governed by [ADR-119](119_separate-controlled-functional-telemetry-build.md), affecting REQ-CVT-001/005/006.

Creation terminal evidence and image delivery lifetime are governed by [ADR-207](207_creation-receipt-evidence-and-image-payload-lifetime.md), affecting REQ-CCR-013–015.

Federated native create and rename extend the shared-action decision in [ADR-191](191_native-create-and-rename-use-shared-application-actions.md): [ADR-243](243_federated-native-create-and-rename-use-destination-actions.md), affecting REQ-FED-021–024, REQ-GR-024, REQ-CCR-013, and REQ-CID-007.

Historical native locator qualification is governed by [ADR-245](245_historical-native-locators-preserve-bytes-without-fabricating-trust.md), qualifying only ADR-243's historical backfill and retained-provenance assumptions; ADR-243 remains accepted for live actions. Affects REQ-FED-021 and REQ-FED-023.

Canonical migration 158-to-156 reconciliation is governed by [ADR-246](246_admit-exact-canonical-158-before-156-ledger.md), qualifying only ADR-187's post-129 registered-predecessor continuity rule for the exact supported registry transition. Affects REQ-COMP-002, REQ-COMP-020, and REQ-COMP-022.

Codex reset-credit visibility and manual redemption, including resuming the stopped conversation after a redemption from its quota error, are governed by [ADR-208](208_codex-reset-credits-are-manual-and-resume-the-stopped-conversation.md), affecting REQ-CRR-001–010.

Strict local-only selection of Kache v1.2.2 on macOS arm64 and Linux x86_64 is governed by [ADR-225](225_kache-v1-2-2-strict-local-only-selection.md) and [ADR-289](289_extend-kache-v1-2-2-local-only-qualification-to-linux-x86-64.md), superseding only ADR-224's selection conclusion; ADR-223 and ADR-224 retain their historical v1.0.0 evidence. Remote caching remains deferred.

[ADR-293](293_native-close-requires-positive-external-writer-evidence.md) narrows only the external process-inspection blocker for admitted native physical Close; ADR-241's exact-run evidence and ADR-286's remaining safeguards still apply.

A Coordinator reads and decides a conversation's pending plan, and answers a watched question on a saved peer, through guarded typed actions bound to the exact occurrence, attributed to the Coordinator, with durable retry claims: [373](373_coordinators-review-task-proposals-through-guarded-inspect-and-decide-actions.md), implementing REQ-TAT-001–007, REQ-BW-001–005 and REQ-FED-031.

Ember's exact, operator-pinned reference to a native-user HTTP OAuth MCP
connection and its metadata-only same-host grant inspection are governed by
[ADR-385](385_ember-may-reference-a-pinned-native-user-oauth-mcp.md), qualifying
ADR-377's blanket exclusion of native OAuth from the Coordinator surface, not
the restriction on extension-defined OAuth servers. Named Coordinators receive
the same reference contract under their own `named_native_http_oauth` spelling,
with per-identity activation and per-runtime selection scoping, in
[ADR-386](386_named-coordinators-pin-native-user-oauth-mcp-references.md). The
broker contract in ADR-383 remains unchanged.

[ADR-388](388_replace-a-ready-legacy-mcp-login-after-private-validation.md)
lets the owner sign in again to a ready legacy MCP slot without retiring the
serving transport before the replacement grant is committed. It does not change
the Coordinator or broker pinning contracts.

## Numbering and validation

ADRs use unique three-digit numeric IDs in `NNN_<slug>.md` filenames. The
shared chain includes ADR-000; gaps between IDs are allowed so independent
decisions do not depend on unrelated publication order. Duplicate numeric IDs
are invalid even when their slugs differ. Coordinator evidence-origin labels,
introduced as ADR-285 by #1182 (commit `2c267e571`), retain canonical ADR-285.
The Kache Linux x86_64 qualification was also originally published as ADR-285
by #1183 (commit `59021bdad`); it is now ADR-289 solely to resolve that collision.
Its decision and evidence are retained, and historical citations qualified by
that #1183 commit refer to this ADR under its original number. Keep accepted
decision history unchanged; do not add placeholders or renumber records to fill
gaps except to correct an actual collision.

Every ADR must retain its status, date, affected scope, required sections, and
matching index link. Index links must resolve to the matching numbered record.
Allowing gaps does not approve an ID allocation, decision, or publication.

## Quick reference

| ADR | Title | Status | Affects |
| --- | --- | --- | --- |
| [403](403_simple-client-verifies-local-tls.md) | The simple client verifies local TLS | Accepted | REQ-CLI-006, REQ-CLI-013 |
| [390](390_constrain-gmail-desktop-ancestor-acls-and-consent.md) | Constrain Gmail Desktop ancestor ACLs and consent | Accepted; amends ADR-389 | REQ-MCP-023 |
| [389](389_opt-in-gmail-desktop-oauth-for-native-mcp.md) | Opt in to Gmail Desktop OAuth for native MCP | Accepted for disabled-by-default implementation | REQ-MCP-010/011/012/020/023 |
| [388](388_replace-a-ready-legacy-mcp-login-after-private-validation.md) | Replace a ready legacy MCP login after private validation | Accepted | REQ-MCP-005, REQ-MCP-007, REQ-MCP-011–014, REQ-MCP-022 |
| [386](386_named-coordinators-pin-native-user-oauth-mcp-references.md) | Named Coordinators pin native-user OAuth MCP references under their own spelling | Accepted; extends ADR-385's reference contract to named identities | REQ-CEXT-010, REQ-CEXT-009, REQ-NCO-003, REQ-MCP-013, REQ-MCP-014 |
| [385](385_ember-may-reference-a-pinned-native-user-oauth-mcp.md) | Ember may reference a pinned native-user OAuth MCP connection | Accepted; qualifies ADR-377's Coordinator-surface exclusion | REQ-CEXT-007/010, REQ-MCP-013 |
| [413](413_named-coordinators-use-exact-user-overrides.md) | Named Coordinators use exact user overrides | Accepted | REQ-NCO-001, REQ-NCO-003 |
| [412](412_named-coordinators-can-follow-the-user-mcp-catalog.md) | Opt-in live user MCP catalog for named Coordinators | Accepted | REQ-CEXT-011, REQ-NCO-003 |
| [405](405_named-observations-use-owner-turns-and-verified-archive-revisions.md) | Named observations are grounded in owner turns and verified archive revisions | Accepted | REQ-NCO-003, REQ-CEXT-009, REQ-NOBS-001–004 |
| [381](381_named-coordinators-use-owner-chat-and-product-bound-tools.md) | Named Coordinators use owner chat and product-bound tools | Accepted | REQ-NCO-001–004, REQ-API-001/004/030/036/037, REQ-AUTH-001/004/005, REQ-BED-020/021, REQ-CEXT-003/006/008/009, REQ-GR-006/012/016–018, REQ-FED-005, REQ-MCP-014 |
| [379](379_native-launchd-restart-command-in-the-installed-executable.md) | Restart the launchd production service from a native command of the installed executable | Accepted; supersedes the helper location in ADR-050 | REQ-LDD-004, REQ-LDD-014 through REQ-LDD-016, REQ-LDD-036; `RestartTransaction` |
| [378](378_qualify-astra-lineage-for-parallel-work.md) | Qualify the GPT Astra lineage for parallel Work | Accepted; partially supersedes ADR-060 and ADR-365 | REQ-LLM-003, REQ-SA-001, REQ-PROJ-008 |
| [373](373_coordinators-review-task-proposals-through-guarded-inspect-and-decide-actions.md) | Coordinators review task proposals through guarded inspect and decide actions | Accepted; supersedes 287 | REQ-TAT-001–007, REQ-BW-001–005, REQ-FED-031 |
| [293](293_native-close-requires-positive-external-writer-evidence.md) | Require positive external writer evidence to block admitted native physical Close on a process | Accepted | REQ-WL-002e |
| [294](294_defer-browser-tools-with-a-discoverable-names-hint.md) | Defer browser tools, and name deferred tools where the model cannot see them | Accepted | REQ-LLM-004n, REQ-LLM-004o, REQ-AUQ-008 |
| [295](295_unpadded-read-file-line-numbers.md) | Number read_file lines without padding | Accepted | read_file output |
| [316](316_testflight-builds-sign-after-building-with-their-own-key.md) | TestFlight builds sign after building, with their own key | Accepted | REQ-IOS-027 |
| [298](298_preserve-worktrees-during-reconciliation.md) | Preserve worktrees during reconciliation | Accepted | REQ-PROJ-015 |
| [317](317_ios-advances-the-read-cursor-only-for-what-is-shown.md) | iOS advances the read cursor only for what is shown | Accepted | REQ-IOS-023, REQ-CONV-027 |
| [299](299_keep-disk-worktree-inventory-read-only.md) | Keep Disk worktree inventory read-only | Accepted | REQ-DEPLOY-001, REQ-DEPLOY-004, REQ-DEPLOY-008 |
| [300](300_close-is-a-rerunnable-inspect-then-retire-loop.md) | Close is a re-runnable inspect-then-retire loop | Proposed; would supersede ADR-286, branch-local ADR-288's retained-operation idempotence, and ADR-241 | REQ-WL-001–004, REQ-PROJ-028a; REQ-BED-029 |
| [301](301_deliver-direct-google-tool-images-in-a-user-message.md) | Deliver direct Google tool-result images in a user message | Accepted; amends ADR-277 | REQ-LLM-004, REQ-BT-003, REQ-BT-006 |
| [302](302_machine-generated-inputs-are-not-navigation-stops.md) | Machine-generated inputs are not navigation stops | Accepted | REQ-CONV-022, REQ-CONV-023, REQ-CONV-023a, REQ-TRACK-005, REQ-GR-014, REQ-BED-020, REQ-SA-001 |
| [303](303_compact-system-input-summary-may-wrap.md) | A collapsed system input's summary may wrap to two lines on narrow screens | Accepted; amends ADR-302 | REQ-CONV-023a |
| [304](304_three-slot-desktop-conversation-layout.md) | Three-slot desktop conversation layout | Accepted; partially superseded by 311 and 349 | REQ-PF-019, REQ-CONV-007, REQ-CONV-014, REQ-CONV-023, REQ-CVT-002 |
| [305](305_compact-annotations-use-a-chip-and-sheet.md) | Compact annotations use a chip and sheet | Accepted; partially supersedes 255; partially superseded by 311 | REQ-PF-019 |
| [306](306_question-resolutions-are-a-persisted-relation.md) | Question resolutions are a persisted relation | Accepted | REQ-AUQ-014, REQ-CONV-023, REQ-CONV-026, REQ-CONV-007; `question_resolutions`, `AwaitingUserResponse` |
| [308](308_browser-launches-are-bound-to-their-owner.md) | Browser launches are bound to their owner | Accepted | REQ-BROWSER-000–001 |
| [331](331_opening-history-does-not-read-all-of-it.md) | Opening history does not read all of it | Accepted | REQ-API-030/034, REQ-CONV-023 |
| [340](340_fork-proposals-are-retired.md) | Fork proposals are retired | Accepted | REQ-PROJ-033/036, REQ-CLI-010 |
| [342](342_only-close-removes-worktrees.md) | Only Close removes an existing conversation's worktree | Accepted | REQ-BED-032 |
| [343](343_permanent-delete-is-removed.md) | Permanent delete is removed | Accepted | REQ-BED-031B, REQ-BED-032, REQ-API-006 |
| [347](347_a-run-marks-itself-until-it-stops.md) | A run marks itself until it stops, and a panic keeps its addresses | Proposed | REQ-DEPLOY-006B, REQ-DEPLOY-006C |
| [348](348_new-conversations-have-one-shape.md) | New conversations have one shape | Accepted | REQ-SEED-002, REQ-TASKS-UI-005, REQ-PROJ-002 |
| [349](349_the-composer-spans-the-conversation-pane.md) | The composer spans the conversation pane | Accepted; partially supersedes 304 | REQ-CONV-014 |
| [350](350_macos-symbols-come-from-the-shipped-link.md) | macOS symbols come from the shipped link | Accepted | REQ-DESKTOP-REL-002 |
| [351](351_ios-queue-latch-stays-view-state.md) | The iOS queue latch stays view state, outside the follow state | Accepted | REQ-IOS-028 |
| [352](352_federation-threat-model-hardening.md) | Federation requires an owner password, bundles define the peer, and peer-facing output is narrowed | Accepted; partially supersedes 092 | REQ-AUTH-001/009/010, REQ-RQD-002/004/006/011, REQ-FED-028 |
| [353](353_child-transcripts-can-hold-several-bounded-runs.md) | Child transcripts can hold several bounded runs | Accepted | REQ-SA-003/004/010/012, REQ-BED-008/026 |
| [354](354_retire-terminal-command-suggestion.md) | Retire terminal command suggestion | Accepted | REQ-CSUG-001–008, REQ-API-013, REQ-AUTH-006/009/011, REQ-TERM-002, REQ-TPANEL-009/010, REQ-TMUX-015 |
| [355](355_the-wake-badge-follows-reminder-acceptance.md) | The wake badge follows reminder acceptance | Accepted | REQ-REM-008, REQ-CONV-007 |
| [356](356_ember-keeps-one-compact-status-row.md) | Ember keeps one compact status row | Accepted; partially supersedes ADR-355 | REQ-REM-008, REQ-CONV-007 |
| [357](357_compact-status-labels-use-a-width-budget.md) | Compact status labels use a width budget | Accepted | REQ-CONV-007, REQ-WPV-003/005/007, REQ-REM-008 |
| [358](358_list-stream-sends-the-list-first.md) | The list stream sends the list first | Accepted | REQ-API-035, REQ-IOS-005, REQ-CONV-001 |
| [359](359_list-writes-go-through-one-path.md) | List writes go through one path | Accepted | REQ-API-035, REQ-IOS-005, REQ-CONV-001 |
| [360](360_list-rows-name-what-they-wait-for.md) | List rows name what they wait for | Accepted | REQ-API-035, REQ-CONV-001 |
| [361](361_enforce-owner-browser-origin.md) | Enforce the owner browser origin at admission | Accepted | REQ-AUTH-012 |
| [407](407_pin-exact-model-routes-for-named-coordinators.md) | Exact named model routes refuse substitutions | Accepted; narrow opt-in exception to ADR-362 | REQ-NCO-001, REQ-NCO-005 |
| [362](362_model-access-plans-separate-catalog-access-and-routing.md) | Model access plans separate catalog, access, and routing | Accepted | REQ-LLM-015, REQ-LLM-016, REQ-LLM-017, REQ-LLM-018, REQ-AG-012 |
| [364](364_child-access-follows-the-delegating-conversation.md) | Child access follows the delegating conversation | Accepted | REQ-SA-012, REQ-BED-030, REQ-PROJ-WS-001, REQ-GR-007 |
| [365](365_prune-superseded-built-ins-and-qualify-gpt-62-sol.md) | Prune superseded built-in models and qualify GPT-6.2 Sol for parallel Work | Accepted | REQ-LLM-003, REQ-SA-001, REQ-PROJ-008 |
| [366](366_federated-watch-wait-events-use-a-negotiated-event-profile.md) | Federated watch wait events use a per-subscription event profile | Accepted | REQ-FED-009, REQ-FED-029, REQ-FED-030 |
| [367](367_helper-plans-refresh-rejected-credentials-once-and-probes-diagnose-unreachable-plans.md) | Helper plans refresh a rejected credential once; connectivity probes diagnose unreachable plans | Accepted | REQ-CREDHELPER-004/007/009/010, REQ-LLM-006/015/018/019, REQ-BED-006 |
| [368](368_silent-stalls-skip-automatic-retry-and-children-push-live-activity.md) | Silent LLM stalls skip automatic retry; children push live activity to their parent | Accepted | REQ-LRV-004/009/010, REQ-LLM-006, REQ-BED-006, REQ-SA-004, REQ-SA-013 |
| [315](315_task-approval-does-not-require-git.md) | Task approval does not require Git | Accepted | REQ-PROJ-003/004/006/012/018/033/036, REQ-BED-027/028, REQ-TAT-003, REQ-SG-012 |
| [314](314_task-approval-offers-continue-or-compact-and-continue.md) | Task approval offers Continue or Compact and continue | Accepted | REQ-PROJ-004/006, REQ-BED-020/021/028, REQ-TAT-003 |
| [345](345_ios-creates-through-product-creation.md) | iOS creates conversations through product creation | Accepted | REQ-IOS-009 |
| [338](338_retire-retained-close-attempt-records.md) | Retire retained Close attempt records | Accepted | REQ-GR-015, REQ-WL-002c, REQ-BED-031B, REQ-BED-032, REQ-DWF-CHAT-015, REQ-CR-018 |
| [344](344_linux-symbols-come-from-the-shipped-link.md) | Linux symbols come from the shipped link | Accepted | REQ-DESKTOP-REL-002 |
| [332](332_releases-support-only-apple-silicon-macs.md) | Releases support only Apple Silicon Macs | Accepted | REQ-DESKTOP-REL-002/004/005/010–014, REQ-PD-017 |
| [335](335_accepting-a-submission-answers-its-call.md) | Accepting a submission answers its call | Accepted | REQ-SA-003 |
| [337](337_startup-repairs-newest-rounds.md) | Startup repairs newest rounds | Accepted | REQ-BED-007, REQ-SA-003 |
| [313](313_task-approval-performs-no-git-operations.md) | Task approval performs no Git operations | Accepted; supersedes approval-time Git in 023 | REQ-PROJ-004/006, REQ-BED-028/046, REQ-TAT-003/006 |
| [334](334_closed-conversations-are-never-unread.md) | Closed conversations are never unread | Accepted | REQ-CONV-027, REQ-API-001 |
| [333](333_closed-conversations-load-when-shown.md) | Closed conversations load when a surface shows them | Proposed | REQ-API-001, REQ-CONV-001, REQ-CONV-011 |
| [330](330_pool-flight-record-is-independent-of-the-database-and-runtime.md) | The pool flight record is independent of the database and the runtime | Proposed | REQ-DEPLOY-007a, REQ-DEPLOY-007b, REQ-DEPLOY-007e |
| [336](336_a-settlement-may-wait-again-for-a-connection.md) | A settlement may wait again for a connection it never got | Proposed | REQ-DWF-043 |
| [311](311_desktop-annotations-sit-in-the-conversation-margin.md) | Desktop annotations sit in the conversation margin | Accepted; partially supersedes 255, 304 and 305 | REQ-PF-019, REQ-CONV-014, REQ-CONV-023 |
| [310](310_bash-and-mcp-children-get-an-explicit-environment.md) | Bash and stdio MCP children get an explicit environment, with a named Coordinator credential grant | Proposed | REQ-BASH-019, REQ-MCP-021 |
| [309](309_ios-feedback-starts-from-durable-transcript-annotations.md) | iOS feedback starts from durable transcript annotations | Accepted | REQ-IOS-010, REQ-IOS-011, REQ-IOS-024–026 |
| [406](406_ios-tap-only-read-only-document-sheet-and-web-route-handoff.md) | iOS tap-only read-only document sheet and explicit web-route handoff | Accepted; extends ADR-309 | REQ-IOS-010 |
| [339](339_native-markdown-shows-unreferenced-footnotes.md) | Native Markdown shows footnotes that nothing refers to | Accepted; amends ADR-312 | REQ-IOS-010, REQ-IOS-025 |
| [341](341_startup-reconcile-compares-pages.md) | The startup reconcile compares pages | Proposed | REQ-RET-003 |
| [312](312_native-markdown-is-parsed-in-rust.md) | Native conversation Markdown is parsed in Rust | Accepted; amended by 339 | REQ-IOS-010, REQ-IOS-025 |
| [290](290_compact-model-visible-tool-output.md) | Compact model-visible tool output, separate from typed displays | Accepted | REQ-BASH-002, REQ-BASH-004, REQ-BASH-017, REQ-RQD-010 |
| [291](291_clearable-previews-in-state-changing-results.md) | Clearable previews inside state-changing tool results | Accepted | REQ-STR-002, REQ-STR-004, REQ-STR-013, REQ-PATCH-007 |
| [292](292_caller-relative-cleared-result-locator.md) | Cleared-result markers name their source relative to the caller | Accepted | REQ-STR-004, REQ-STR-012 |
| [288](288_unified-close-idempotence-and-bounded-completion-retry.md) | Unified Close is idempotent with one bounded completion-only retry | Proposed; branch-local proposal; automatic completion policy superseded by ADR-286 | REQ-WL-002f; REQ-BED-029; `close_conversation`, retained Close operation and run identity |
| [287](287_native-task-approval-source-snapshot-and-receipt.md) | Bind native task approval to canonical source, snapshot and receipt | Superseded by 373 | REQ-TAT-001–008; REQ-PROJ-003; REQ-BED-028/046; REQ-COMP-001/002; REQ-DWF-043 |
| [286](286_close-uses-exact-blockers-and-explicit-retry-only.md) | Close uses exact blockers and explicit retry only | Accepted; supersedes branch-local ADR-288's automatic completion policy and ADR-088's in-Close discard/disposable alternative | REQ-WL-002/002a/002b/002c/002d/002e/002f/004; REQ-BED-029 |
| [285](285_share-coordinator-evidence-origin-labels.md) | Share Coordinator evidence origin labels | Accepted; canonical ADR-285 from #1182 | REQ-SCAN-004, REQ-TRACK-005 |
| [289](289_extend-kache-v1-2-2-local-only-qualification-to-linux-x86-64.md) | Extend Kache v1.2.2 strict local-only qualification to Linux x86_64 | Accepted; originally published as duplicate ADR-285 in #1183, renumbered solely to resolve collision | development methodology; REQ-COMP-001, REQ-COMP-008 |
| [282](282_cap-quoted-review-lines-at-a-character-boundary.md) | Cap quoted review lines at 200 UTF-16 units on a character boundary | Accepted | REQ-PF-009, REQ-PF-016 |
| [274](274_remove-at-file-inclusion.md) | Remove `@file` content inclusion and leave `@` literal | Accepted | REQ-IR-001, REQ-IR-004, REQ-IR-006, REQ-IR-007, REQ-IR-010, REQ-FE-011 |
| [273](273_fixed-rc9-preparation-without-publication-authority.md) | Fixed RC9 preparation without publication authority | Accepted | REQ-DESKTOP-REL-014 |
| [307](307_clone-the-stopped-database-before-macos-migration.md) | Clone the stopped database before macOS migration | Accepted; supersedes ADR-272 and part of ADR-263 | REQ-LDD-002, REQ-LDD-029–031, REQ-LDD-034, REQ-COMP-021/023, REQ-PD-010 |
| [272](272_bound-exhaustive-backup-verification-to-fifteen-minutes.md) | Bound exhaustive backup verification to fifteen minutes | Superseded by ADR-307 | REQ-LDD-029, REQ-LDD-031 |
| [271](271_gate-ordinary-publication-on-exact-source-ci.md) | Gate ordinary publication on exact merged-source CI | Accepted | REQ-DESKTOP-REL-015 |
| [270](270_publish-fixed-rc8-through-rebuilt-release-path.md) | Publish fixed RC8 through the rebuilt release path | Accepted | REQ-DESKTOP-REL-002/010/014 |
| [280](280_enforce-requested-reserve-at-launchd-candidate-boundary.md) | Enforce requested reserve at the launchd candidate boundary | Accepted | REQ-LDD-002, REQ-LDD-004, REQ-LDD-029, REQ-LDD-033, REQ-COMP-021 |
| [279](279_qualify-codex-namespaced-native-search-calls.md) | Qualify Codex's namespaced native search calls | Accepted | REQ-LLM-004n, REQ-LLM-005 |
| [278](278_native-openai-and-shared-local-tool-discovery.md) | Use native OpenAI discovery with a shared local selector | Accepted | REQ-LLM-004i/004j/004m/004n, REQ-LLM-005 |
| [277](277_preserve-gemini-tool-result-images.md) | Preserve Gemini tool-result images | Accepted | REQ-LLM-004, REQ-BT-003, REQ-BT-006 |
| [276](276_preserve-gemini-tool-signatures-through-chat-completions.md) | Preserve Gemini tool signatures through Chat Completions | Accepted | REQ-LLM-002–005, REQ-LLM-007 |
| [275](275_prefer-sol-6-2-for-new-conversations.md) | Prefer Sol 6.2 for new conversations | Accepted | REQ-LLM-003 |
| [269](269_external-models-in-user-toml.md) | Load external model definitions from user TOML at startup | Accepted | REQ-LLM-003c, REQ-AG-010 |
| [283](283_run-ordinary-foreground-tool-batches-with-a-bounded-barrier.md) | Run ordinary foreground tool batches with a bounded barrier | Accepted | REQ-BED-003–007, REQ-PERM-004, REQ-SA-005 |
| [284](284_raise-ordinary-foreground-window-to-eight.md) | Raise the ordinary foreground window to eight | Accepted | REQ-BED-004, REQ-SA-005 |
| [285](285_share-coordinator-evidence-origin-labels.md) | Share Coordinator evidence origin labels | Accepted | REQ-SCAN-004, REQ-TRACK-005 |

| [264](264_scan-only-coordinator-history-with-host-owned-batches.md) | Scan only Coordinator history through bounded host-owned batches | Accepted | REQ-SCAN-001–008, REQ-TRACK-004–007 |
| [263](263_verify-native-backup-and-bound-predecessor-recovery-for-macos-deploy.md) | Verify a native backup and bound predecessor recovery for macOS deploy | Accepted; qualifies ADR-230; verified backup superseded by ADR-307 | REQ-LDD-002/004/009/029–031, REQ-PD-010, REQ-COMP-021 |
| [265](265_publish-recovered-launchd-plist-before-canonical-bootstrap.md) | Preserve SQLite path and recovered launchd plist identity | Accepted; qualifies ADR-263 | REQ-LDD-029–030 |
| [267](267_publish-exact-frozen-rc7-candidate.md) | Publish the exact frozen RC7 candidate | Accepted | REQ-DESKTOP-REL-002 |
| [268](268_personal-slack-channel-submissions.md) | Accept personal Slack channel submissions | Accepted | REQ-SG-002/005/007/009/011/016/017/020 |
| [266](266_preserve-settled-text-blocks-with-content-witness.md) | Preserve settled text-block starts with an ephemeral content witness | Accepted | REQ-VT-001, REQ-VT-004, REQ-VT-010, REQ-VT-014 |
| [262](262_retire-delivery-roadmap-with-preserved-history.md) | Retire the delivery roadmap while preserving historical evidence | Accepted | REQ-ROADMAP-001–014 |
| [261](261_completion-events-capture-occurrence-bound-ending-evidence.md) | Completion events capture occurrence-bound ending evidence | Accepted | REQ-CEVT-006–009, REQ-RET-012 |
| [260](260_coordinator-tracking-retains-intent-at-the-transcript-tail.md) | Retain Coordinator intent independently of continuations | Accepted | REQ-TRACK-001–007, REQ-GR-011 |
| [259](259_bounded-resource-recorder-reuses-shared-observations.md) | A bounded resource recorder reuses shared observations | Accepted | REQ-DEPLOY-007a–007d |
| [258](258_search-hidden-visibility-trusts-fts-index.md) | Ranked search trusts indexed text for hidden-message eligibility | Accepted | REQ-RET-003, REQ-RET-007 |
| [257](257_watch-list-requests-separate-local-and-remote-shapes.md) | Watch listing separates local and remote request shapes | Accepted | REQ-FED-009 |
| [256](256_new-conversations-default-to-automatic-context-continuation.md) | New conversations default to automatic context continuation | Accepted; partially supersedes 054 | REQ-BED-021, REQ-API-029, REQ-CONV-024 |
| [255](255_compact-annotation-stack-with-modal-editing.md) | Compact annotation stack with modal editing | Accepted; partially superseded by 305 (compact layout) and 311 (desktop) | REQ-PF-019–020 |
| [254](254_editable-annotation-cards-own-pending-source-highlights.md) | Editable annotation cards own pending source highlights | Superseded by ADR-255 | REQ-PF-018–020 |
| [253](253_reaction-pill-grows-with-wrapped-text.md) | Reaction pills grow with wrapped text | Accepted | REQ-PF-018–020, REQ-KB-004 |
| [252](252_server-side-read-cursor-per-product-conversation.md) | Server-side read cursor per ProductConversation | Accepted | REQ-CONV-027 |
| [251](251_explicit-loopback-oauth-callback-urls.md) | Explicit loopback OAuth callback URLs reuse the fixed-port listener | Accepted | REQ-MCP-020 |
| [250](250_saved-messages-create-private-any-age-captures.md) | Saved messages create private captures of any age | Accepted | REQ-SG-001/003–007/017/019 |
| [249](249_slack-uses-one-configurable-trigger-emoji.md) | Slack uses one configurable trigger emoji | Accepted | REQ-SG-002/004/005/018 |
| [248](248_slack-emoji-aliases-share-discovery-and-reinitialize-baselines.md) | Slack emoji aliases share discovery and reinitialize baselines | Superseded by ADR-249 | REQ-SG-002/004/005/018 |
| [247](247_trusted-inline-research-inherits-saved-peer-query-selection.md) | Trusted Coordinator inline research can select saved peers for read-only SQL | Accepted | REQ-RQD-001/010, REQ-FED-001, REQ-GR-007 |
| [246](246_admit-exact-canonical-158-before-156-ledger.md) | Admit the exact canonical 158-before-156 ledger | Accepted; qualifies ADR-187 post-129 registered-predecessor continuity only | REQ-COMP-002; REQ-COMP-020; REQ-COMP-022 |
| [245](245_historical-native-locators-preserve-bytes-without-fabricating-trust.md) | Historical native locators preserve bytes without fabricating trust | Accepted; qualifies ADR-243 historical assumptions only | REQ-FED-021; REQ-FED-023 |
| [243](243_federated-native-create-and-rename-use-destination-actions.md) | Federated native create and rename use destination actions | Accepted | REQ-FED-021–024; REQ-GR-024; REQ-CCR-013; REQ-CID-007 |
| [242](242_execution-bound-own-goal-creation-and-enable.md) | Execution-bound own Goal creation and explicit continuation enable | Accepted | REQ-SGT-001–008; REQ-GOAL-AC-001–004 |
| [230](230_simplify-macos-deployment-to-candidate-migration-and-manual-recovery.md) | Simplify macOS deployment to candidate migration and manual recovery | Accepted | REQ-LDD-001–032, REQ-PD-031, REQ-COMP-021, REQ-SDC-001–023, REQ-RU-008 |
| [208](208_codex-reset-credits-are-manual-and-resume-the-stopped-conversation.md) | Codex reset credits are redeemed manually through a Phoenix proxy, and a redemption from the quota error resumes that conversation | Accepted | REQ-CRR-001–010 |
| [207](207_creation-receipt-evidence-and-image-payload-lifetime.md) | Retain creation evidence and replay identity, retire delivery images at product deletion | Accepted | REQ-CCR-013, REQ-CCR-014, REQ-CCR-015 |
| [000](000_adopt-spears-v2.md) | Phoenix adopts spEARS v2 for new specification work | Accepted | methodology-level |
| [001](001_bash-first-class-handles.md) | Bash handles are first-class process-local entities with wait windows | Accepted | REQ-BASH-001, REQ-BASH-002, REQ-BASH-003, REQ-BASH-005, REQ-BASH-009, REQ-BASH-014, REQ-BASH-WS-001, REQ-BASH-WS-002 |
| [002](002_bash-watch-backed-handle-state.md) | Bash handle state uses watch-backed exit notifications and snapshot shaping | Accepted | REQ-BASH-001, REQ-BASH-003, REQ-BASH-004, REQ-BASH-005, REQ-BASH-006, REQ-BASH-014, REQ-BASH-WS-002 |
| [003](003_bash-process-cleanup-uses-subreaper-kill-tree.md) | Bash process cleanup uses subreaper plus shutdown kill-tree | Accepted | REQ-BASH-003, REQ-BASH-006, REQ-BASH-007 |
| [004](004_inline-terminal-shared-history-per-command.md) | Inline terminal records user commands as per-command bash rounds in shared history | Accepted | REQ-IT-003, REQ-IT-004, REQ-IT-005, REQ-IT-007 |
| [005](005_user-tool-invocation-self-service-scope.md) | User tool invocation is limited to self-service tools; director tools deferred | Accepted | REQ-UTI-003, REQ-UTI-006, REQ-IT-002 |
| [006](006_wake-contracts-are-persisted-conversation-scoped-terminal-waits.md) | Wake contracts are persisted conversation-scoped terminal waits | Superseded by ADR-011 | REQ-WAKE-001, REQ-WAKE-002, REQ-WAKE-003, REQ-WAKE-004, REQ-WAKE-005, REQ-WAKE-006, REQ-WAKE-009, REQ-WAKE-010, REQ-WAKE-012, REQ-WAKE-013, REQ-WAKE-016, REQ-WAKE-017, REQ-WAKE-018 |
| [007](007_conversation-creation-uses-fenced-reconciliation.md) | Conversation creation uses fenced reconciliation | Accepted | REQ-CCR-002, REQ-CCR-003, REQ-CCR-004, REQ-CCR-005, REQ-CCR-007, REQ-CCR-008, REQ-CCR-010 |
| [008](008_multi-pr-selection-uses-durable-branch-observations.md) | Multi-PR selection uses durable settled-branch observations plus explicit active-PR targeting | Accepted | REQ-PRA-000, REQ-PRA-000a, REQ-PRA-000b, REQ-PRA-000c, REQ-BASH-010a, REQ-BASH-010b, REQ-BASH-010c |
| [009](009_shared-demand-driven-resource-observations.md) | Native process metrics use shared demand-driven observation generations | Accepted | REQ-DEPLOY-007a, REQ-PINSP-004, REQ-PINSP-008, REQ-WSUI-006, REQ-WSUI-010 |
| [010](010_launchd-deployment-uses-independent-transaction-helper.md) | launchd deployment uses an independent transaction helper | Accepted | REQ-LDD-001 through REQ-LDD-010 |
| [011](011_wake-plane-core-uses-registration-receipts-and-durable-runtime-observations.md) | Wake-plane core uses registration receipts and durable runtime observations | Superseded by ADR-098 | REQ-WAKE-001, REQ-WAKE-002, REQ-WAKE-003, REQ-WAKE-004, REQ-WAKE-006, REQ-WAKE-008, REQ-WAKE-009, REQ-WAKE-012, REQ-WAKE-013, REQ-WAKE-016, REQ-WAKE-017, REQ-WAKE-018 |
| [012](012_wake-resume-scheduling-uses-a-durable-acceptance-outbox.md) | Wake-resume scheduling uses a durable acceptance outbox | Superseded by ADR-098 | REQ-WAKE-004, REQ-WAKE-005, REQ-WAKE-008, REQ-WAKE-012 |
| [013](013_durable-workflows-use-normalized-core-and-typed-profiles.md) | Durable workflows use an engine-owned normalized core and typed profiles | Accepted | REQ-DWF-001–003, REQ-DWF-013, REQ-DWF-015–016, wake and creation profiles |
| [014](014_workflow-cas-and-leased-effect-authority.md) | Workflow transitions use CAS and every claimed effect uses leased authority | Accepted | REQ-DWF-004–012, REQ-DWF-018 |
| [015](015_observation-receipt-and-runtime-acceptance-are-distinct.md) | Observation, receipt, and runtime acceptance are distinct durable facts | Accepted | REQ-DWF-001–002, REQ-DWF-007, REQ-DWF-012, REQ-DWF-017, profile acceptance |
| [016](016_durable-workflow-boundaries-include-clients-and-adoption.md) | Durable-workflow boundaries include client acceptance and profile adoption | Accepted | REQ-DWF-013, REQ-DWF-019, REQ-DWF-022, REQ-DWF-029–032, creation acceptance, wake delivery |
| [017](017_production-deployment-shares-preparation-not-activation-ownership.md) | Production deployment shares preparation but keeps backend-owned activation | Accepted | REQ-PD-001 through REQ-PD-017 |
| [018](018_release-updates-use-published-release-previews-and-approval-bound-installations.md) | Release updates use published release previews and approval-bound installations | Accepted | REQ-RU-001 through REQ-RU-010 |
| [019](019_runtime-ownership-requires-positive-evidence.md) | Runtime ownership requires positive evidence | Accepted | REQ-DEPLOY-002A, REQ-RU-004A |
| [020](020_durable-workflow-core-matches-one-scheduler-and-durable-acknowledgement.md) | Durable-workflow core matches one scheduler authority and durable acknowledgement | Accepted | REQ-DWF-002, REQ-DWF-006, REQ-DWF-014, REQ-DWF-017, REQ-DWF-029–042, wake and creation profile reshaping |
| [021](021_coordinator-surface-is-chat-only.md) | The Coordinator surface is chat-only | Accepted | REQ-GR-001, REQ-GR-004, REQ-GR-005, REQ-GR-010, REQ-GR-011 |
| [022](022_coordinator-uses-relational-evidence.md) | The Coordinator uses bounded relational evidence | Partially superseded by ADR-027 and ADR-066 | REQ-GR-001–005, REQ-GR-007–011A |
| [023](023_projects-accept-taskmd-and-plain-markdown-briefs.md) | Projects accept taskmd files by default and plain markdown briefs through one task-source seam | Accepted | REQ-PROJ-003, REQ-PROJ-004, REQ-PROJ-006, REQ-PROJ-012, REQ-PROJ-033, REQ-PROJ-034, REQ-PROJ-037 |
| [024](024_direct-turn-authority-is-partitioned-by-semantic-fact.md) | Direct-turn authority is partitioned by semantic fact | Accepted | REQ-DWF-CHAT-001 through REQ-DWF-CHAT-014 |
| [025](025_continuation-compaction-is-an-idempotent-durable-operation.md) | Continuation compaction is an idempotent durable operation | Accepted | REQ-BED-020 |
| [026](026_workscope-owned-lifecycle-unifies-conversation-handoffs.md) | Product conversation lifecycle is separate from WorkScope resource ownership | Partially superseded by ADR-088 | REQ-BED-019, REQ-BED-028, REQ-BED-029, REQ-BED-030, REQ-PROJ-004, REQ-PROJ-015, REQ-PROJ-WS-001, REQ-WL-001, REQ-WL-002, REQ-PRA-000, REQ-CHN-008, REQ-GR-001 |
| [027](027_write-capable-product-conversations-use-global-evidence.md) | Write-capable ProductConversations use bounded global evidence | Partially superseded by ADR-066 | REQ-GR-004, REQ-GR-007, REQ-GR-012 |
| [028](028_ios-companion-includes-read-only-project-context-and-prose-review.md) | The iOS companion includes read-only project context and prose review | Superseded by ADR-029 | REQ-IOS-019, REQ-IOS-020, REQ-IOS-021 |
| [029](029_ios-companion-uses-session-scoped-prose-feedback.md) | The iOS companion uses session-scoped prose feedback | Superseded by ADR-030 | REQ-IOS-019, REQ-IOS-020, REQ-IOS-021 |
| [030](030_ios-prose-review-authority-survives-composer-handoff.md) | iOS prose-review authority survives the composer handoff | Accepted | REQ-IOS-002, REQ-IOS-003, REQ-IOS-021; `ProseReviewAuthority` |
| [031](031_productconversation-persistence-uses-staged-single-authority.md) | ProductConversation persistence uses staged single authority | Accepted | REQ-BED-029, REQ-BED-030, REQ-BED-030A, REQ-BED-031B, REQ-CHN-002/003/005/007/008/009/010, REQ-GR-001/002/005/009/011, REQ-PROJ-014/015/019, REQ-PROJ-WS-001, REQ-WL-001/002; `ProductConversation`, `Conversation`, `CloseObligation`, `CloseAttemptMember`, `AttachedWorkScope` |
| [032](032_gitrepository-is-hidden-infrastructure-project-is-retired.md) | GitRepository is hidden infrastructure; Project is retired | Accepted | REQ-GITREP-001–008, REQ-PROJ-015/020/021/024/025/028a, REQ-WL-002b; `GitRepository`, `WorkScope.repository`, `RestartRepairEvidence`, `RetirementAbsenceEvidence` |
| [033](033_offline-database-rollback-and-foundation-storage.md) | Database rollback is offline and Foundation observations use relational scalar storage | Accepted | REQ-GITREP-001–004; `RepositoryLocatorObservation`, `DefaultBranchObservation` |
| [034](034_compatibility-guarantees-are-explicit-and-data-aware.md) | Compatibility guarantees are explicit and data-aware | Accepted | REQ-COMP-001–005 |
| [035](035_repository-authority-activation-is-consumer-triggered-and-offline.md) | Repository authority activation is consumer-triggered and offline | Accepted | REQ-GITREP-004/009; `GitRepository`, `WorkScope.repository`, repository authority generation |
| [036](036_local-sqlite-authority-loss-fails-stop.md) | Local SQLite authority loss fails stop | Accepted | REQ-DWF-043, REQ-DWF-CHAT-013, REQ-BED-033 |
| [037](037_legacy-direct-turn-terminal-ambiguity-is-retired.md) | Legacy direct-turn terminal ambiguity is retired as failure | Accepted | REQ-DWF-CHAT-013, REQ-DWF-CHAT-014, REQ-COMP-004 |
| [038](038_commission-review-is-retired-with-forward-history-recovery.md) | Commission review is retired with forward history recovery | Accepted | REQ-CR-001–018, REQ-COMP-001–005, REQ-VS-006/016 |
| [039](039_durable-runtime-resource-identity-fails-closed.md) | Durable runtime resource identity fails closed outside proven containment | Accepted | REQ-WL-002b, REQ-WL-002d, REQ-COMP-001 |
| [040](040_close-uses-scope-gates-and-tmux-only-durable-identity.md) | Close uses WorkScope gates and tmux-only durable identity | Partially superseded by ADR-088 | REQ-WL-002b, REQ-WL-002d, REQ-PROJ-WS-001 |
| [041](041_minimal-history-finalization.md) | Minimal History finalization | Partially superseded by ADR-088 | REQ-WL-002b, REQ-CONV-001 |
| [042](042_close-directory-retirement-trusts-private-namespace.md) | Close directory retirement trusts its private namespace | Partially superseded by ADR-088 | REQ-WL-002b |
| [043](043_creation-staging-uses-a-private-locked-namespace.md) | Creation staging uses a private locked namespace | Accepted | REQ-CCR-005; product-creation worktree ownership and cleanup |
| [044](044_creation-publication-uses-request-bound-identity-and-immutable-pins.md) | Creation publication uses request-bound identity and immutable starting pins | Accepted | REQ-CCR-001/002/003/005/005A/006A, REQ-DWF-CREATE-001/002/003/004, REQ-PROJ-017/022, REQ-GITREP-003 |
| [045](045_provider-prompts-use-persisted-generation-fenced-projections.md) | Provider prompts use persisted generation-fenced projections | Accepted | REQ-BED-018A, REQ-BED-020, REQ-BED-030A |
| [046](046_productconversation-owns-aggregate-presentation.md) | ProductConversation owns aggregate presentation without duplicating transcript authority | Accepted | REQ-BED-030A; `ProductConversation`, transcript members |
| [047](047_global-coordinator-unsandboxed-bash.md) | Global Coordinator uses explicitly targeted unsandboxed Bash | Accepted | REQ-BASH-012/013, REQ-GR-007; singleton Coordinator, explicit active WorkScope target |
| [048](048_absolute-llm-provider-attempt-deadline.md) | LLM provider attempts use one absolute service deadline | Accepted | REQ-LLM-011–013; request liveness, timeout metrics, durable retry/terminalization |
| [049](049_compaction-protects-accepted-handoffs-and-coordinator-context.md) | Compaction protects accepted handoffs and Coordinator context | Accepted | REQ-BED-020, REQ-GR-011, REQ-GR-013 |
| [050](050_launchd-restart-preserves-installed-state.md) | launchd restart preserves installed state through an independent helper | Accepted; helper location superseded by ADR-379 | REQ-LDD-014 through REQ-LDD-016; `RestartTransaction` |
| [051](051_predecessor-recall-is-bound-to-the-executing-transcript.md) | Predecessor recall is bound to the executing transcript | Accepted | REQ-RET-009, REQ-GR-007 |
| [052](052_workers-and-tiers-resolve-usable-model-routes.md) | Workers and tiers resolve usable model routes | Accepted | REQ-AG-001–012, REQ-SA-007, REQ-SA-011 |
| [053](053_invalid-continuation-intents-retire-without-fabricated-identity.md) | Invalid continuation intents retire without fabricated identity | Accepted | REQ-BED-021, REQ-COMP-001, REQ-COMP-002 |
| [054](054_automatic-continuation-admission-binds-consent-and-context-authority.md) | Automatic continuation admission binds consent and context authority | Accepted | REQ-BED-021, REQ-API-029, REQ-CONV-024 |
| [055](055_invalid-request-errors-allow-manual-recovery.md) | Invalid-request errors allow manual recovery | Accepted | REQ-LLM-006; provider and persisted-error recovery |
| [056](056_inline-reactions-append-without-taking-selection-focus.md) | Inline reactions append without taking selection focus | Accepted | REQ-PF-018–021, REQ-KB-001, REQ-KB-004 |
| [057](057_single-line-reaction-pill-with-explicit-keyboard-entry.md) | Single-line reaction pill with explicit keyboard entry | Accepted | REQ-PF-018–020, REQ-KB-004 |
| [058](058_svg-presentation-uses-atomic-conversation-snapshots.md) | SVG presentation uses atomic conversation snapshots | Accepted | REQ-SVG-001–007 |
| [059](059_anthropic-private-replay-uses-active-opaque-state.md) | Anthropic private replay uses active opaque state | Accepted | REQ-LLM-004, REQ-LLM-005, REQ-LLM-006 |
| [060](060_model-qualified-parallel-work-admission.md) | Parallel Work admission is explicitly model-qualified | Accepted | REQ-SA-001/003–005, REQ-PROJ-008, REQ-BED-008/018, REQ-LLM-003 |
| [061](061_gpt-6-sol-is-manually-qualified-for-parallel-work.md) | GPT-6 Sol is manually qualified for parallel Work | Accepted | REQ-SA-001, REQ-PROJ-008 |
| [062](062_codex-catalog-discovery-is-advisory-for-builtins.md) | Codex catalog discovery is advisory for supported built-ins | Superseded by ADR-085 | REQ-LLM-003, REQ-LLM-004h |
| [063](063_direct-distribution-uses-protected-signing-and-private-drafts.md) | Direct distribution uses protected signing and private draft publication | Proposed | REQ-DESKTOP-REL-003/005/007; `ArchitecturePair`, `ReleasePublication` |
| [064](064_modern-build-identity-is-full-length-and-legacy-rollback-is-role-bound.md) | Modern build identity is full-length and legacy rollback is role-bound | Accepted | REQ-DEPLOY-002; REQ-PD-002/009/010/014; REQ-LDD-007/008/011/016; `RuntimeIdentity`, `DeployTransaction` |
| [065](065_release-candidates-share-the-stable-artifact-path.md) | Release candidates share the stable artifact path | Accepted | REQ-DESKTOP-REL-001/003/005/007/008/009; `ReleaseIdentity`, `ReleasePublication` |
| [066](066_coordinator-activity-is-queried-on-demand.md) | Coordinator activity is queried on demand | Accepted | REQ-GR-010/011/013 |
| [067](067_workscope-authority-projects-one-runtime-capability.md) | WorkScope authority projects one runtime capability | Accepted | REQ-BED-028, REQ-BED-046, REQ-BASH-013a, REQ-PROJ-008; runtime tool and sub-agent authority |
| [068](068_work-children-share-parent-development-trust.md) | Work children share parent development trust | Accepted | REQ-PROJ-008, REQ-BED-018; unsandboxed Work children and parent lifecycle ownership |
| [069](069_roadmap-records-are-typed-facts-projected-milestone-first.md) | Roadmap records are typed facts projected milestone-first | Superseded by ADR-262 | REQ-ROADMAP-001, REQ-ROADMAP-002, REQ-ROADMAP-003, REQ-ROADMAP-004, REQ-ROADMAP-005, REQ-ROADMAP-006, REQ-ROADMAP-007, REQ-ROADMAP-008, REQ-ROADMAP-009, REQ-ROADMAP-010, REQ-ROADMAP-011, REQ-ROADMAP-012, REQ-ROADMAP-013, REQ-ROADMAP-014 |
| [070](070_trusted-input-provenance-and-global-watches.md) | Trusted input provenance and explicit Global conversation watches | Accepted | REQ-GR-007, REQ-GR-014, REQ-GR-015 |
| [071](071_historical-input-retries-retain-unknown-provenance.md) | Historical input retries retain unknown provenance | Accepted | REQ-GR-014, REQ-DWF-039, REQ-COMP-001 |

| [072](072_source-input-links-pin-originating-tool-invocations.md) | Source input links pin originating tool invocations | Accepted | REQ-GR-014, REQ-COMP-001 |

| [073](073_preserve-prelocator-prepared-turn-fingerprints.md) | Preserve prelocator prepared-turn fingerprints | Accepted | REQ-COMP-007 |
| [074](074_active-direct-turn-is-the-restart-baton.md) | Active direct turn is the restart baton | Accepted | REQ-BED-007, REQ-DWF-CHAT-014, REQ-DWF-CHAT-016 |
| [075](075_gpt-61-sol-is-the-ordinary-product-default.md) | GPT-6.1 Sol is the ordinary product default | Accepted | REQ-LLM-003, REQ-CCR-011, REQ-AG-005/010/011 |
| [076](076_prepared-artifact-paired-launchd-upgrade-fails-closed.md) | Prepared artifacts pair a clean controller with private SQLite proof and fail-closed rollback | Accepted | REQ-LDD-017, REQ-PD-018, REQ-COMP-003, REQ-DESKTOP-REL-010 |
| [077](077_committed-paired-finalization-is-publication-only.md) | Committed paired finalization is publication-only; recovered startup checkpoints forbid snapshot replay | Accepted | REQ-LDD-017, REQ-LDD-018, REQ-PD-018, REQ-PD-020, REQ-COMP-003 |
| [078](078_kache-first-automatic-compiler-cache.md) | Automatic compiler caching prefers released Kache | Superseded by ADR-079 | development methodology; REQ-COMP-001 |
| [079](079_kache-explicit-pending-debug-fidelity.md) | Kache remains explicit pending restored debug fidelity | Accepted | development methodology; REQ-COMP-001, REQ-COMP-008 |
| [080](080_close-stops-bound-fsmonitor-daemons.md) | Close stops bound fsmonitor daemons instead of reconfiguring Git | Partially superseded by ADR-088 | REQ-WL-002b; Close retirement quarantine and descriptor scan |
| [081](081_global-coordinator-borrows-workscope-svg-source-authority.md) | Global Coordinator borrows WorkScope SVG source authority | Accepted | REQ-SVG-001, REQ-GR-007 |
| [082](082_legacy-auq-waits-retain-identity-absence.md) | Legacy AUQ waits retain identity absence | Accepted | REQ-AUQ-009, REQ-COMP-001; `QuestionRequestId`, `AwaitingUserResponse` |
| [083](083_federation-instance-identity-and-known-credential-query-exclusions.md) | Federation establishes stable instance identity and excludes known credentials from agent SQL | Accepted | REQ-GR-011A; federation instance identity |
| [084](084_tool-policy-is-independent-of-provider-history.md) | Tool policy is independent of provider history | Accepted | REQ-LLM-004i, REQ-LLM-005; provider continuation |
| [085](085_codex-continuation-requires-an-identified-account.md) | Codex continuation requires an identified account | Accepted | REQ-LLM-004h, REQ-LLM-004i; account-bound route admission |
| [086](086_mcp-credential-removal-has-durable-intent.md) | MCP credential removal has durable intent | Accepted | REQ-MCP-012; credential-removal recovery |
| [087](087_tmux-effects-go-through-a-backend-seam.md) | Tmux effects go through a backend seam, and tests use an in-memory fake | Accepted | tmux registry and `tmux_run`; Close retirement of tmux servers |
| [088](088_close-stops-on-failure-and-separates-cleanup-from-lifecycle.md) | Close stops on failure and separates cleanup from lifecycle | Accepted; partially supersedes 026/040/041/042/080 | REQ-BED-029/030A, REQ-WL-002/002a/002b/002c/002d/004, REQ-PROJ-028a, REQ-WAB-007; Close run ordinals and mandatory Global failure delivery |
| [089](089_canonical-short-product-navigation.md) | Canonical short ProductConversation navigation with exact evidence selectors | Accepted | REQ-GR-009 |
| [090](090_bounded-selected-model-overload-retry.md) | Selected-model overload uses a durable bounded retry window | Accepted | REQ-LLM-006/006b, REQ-LRV-002/005/008, REQ-BED-006/007 |
| [091](091_touch-reactions-dock-away-from-native-selection.md) | Touch reactions dock away from native selection | Accepted | REQ-PF-018, REQ-PF-020 |
| [092](092_federation-pins-imported-private-ca-trust-per-peer.md) | Federation pins imported private-CA trust per peer | Accepted | REQ-RQD-003, REQ-RQD-004; federation enrollment transfer and caller-side peer persistence |
| [093](093_federation-validates-ca-capability-and-types-ipv6-persistence.md) | Federation validates CA capability and types IPv6 persistence | Accepted | REQ-RQD-003, REQ-RQD-004; peer origin and private-CA admission |
| [094](094_owner-and-peer-credential-domains-are-disjoint.md) | Owner and peer credential domains are structurally disjoint | Accepted | REQ-AUTH-002, REQ-AUTH-009; `OwnerPassword`, `PeerBearerCredential` |
| [095](095_workscope-cpu-history-and-demand-memory.md) | WorkScope CPU history with demand-driven memory | Accepted | REQ-WSLOAD-001–005, REQ-DEPLOY-007a |
| [096](096_sampled-live-job-resource-visibility.md) | Sampled live-job visibility, not exhaustive accounting | Accepted | REQ-WSLOAD-001/002/005 |
| [097](097_bounded-retrieval-reconciliation.md) | Bounded orphan pruning and terminal retrieval readiness | Accepted | REQ-RET-003 |
| [098](098_retire-wake-execution-and-preserve-history.md) | Retire wake execution and preserve history | Accepted; supersedes wake execution obligations | REQ-WAKE-RETIRE-001–005; retired REQ-WAKE-001–018, REQ-DWF-WAKE-001–005, REQ-SA-009 |
| [099](099_bounded-markdown-disclosures.md) | Recognize bounded Markdown disclosures within native parsing contexts | Accepted | REQ-CONV-025; REQ-CONV-002/019 |
| [100](100_canonical-model-id-is-separate-from-request-addressing.md) | Canonical model ID is separate from request addressing | Accepted | REQ-LLM-014; `ModelSpec`, `RequestModelName`, `PHOENIX_LLM_REQUEST_MODELS` |
| [101](101_coordinator-instance-owned-nonproject-home.md) | Coordinator owns a local non-project home through explicit WorkScope targeting | Accepted | REQ-GR-006, REQ-GR-007, REQ-GR-013, REQ-GR-016–018 |
| [102](102_current-schema-prepared-activation-commits-at-database-write.md) | Current-schema prepared activation commits at the database-write boundary | Accepted; interval superseded by 105; protected-source restriction partially superseded by 115 | REQ-COMP-012, REQ-LDD-019–022, REQ-PD-021 |
| [103](103_ordinary-forward-launch-is-the-downgrade-boundary.md) | Ordinary forward candidate launch is the downgrade boundary | Accepted; interval superseded by 105 | REQ-COMP-013, REQ-LDD-023, REQ-PD-022 |
| [104](104_product-creation-stages-backfill-from-durable-evidence.md) | Product creation stages backfill from durable evidence | Accepted | REQ-CCR-002, REQ-CCR-003, REQ-CCR-012, REQ-COMP-001/002/005 |
| [105](105_qualify-migration-128-for-bounded-current-schema-activation.md) | Qualify migration 128 for bounded current-schema activation | Accepted; supersedes interval portions of 102/103; source restriction partially superseded by ADR-114/115 | REQ-COMP-012/013, REQ-LDD-019–023, REQ-PD-021–022, REQ-CCR-012 |
| [106](106_pre-stop-capacity-cleanup-is-cleanup-only-recovery.md) | Pre-stop capacity cleanup is a cleanup-only recovery boundary | Accepted | REQ-LDD-024 |
| [107](107_standalone-browser-uses-session-daemon.md) | Standalone browser commands share a local session daemon | Accepted | REQ-BCLI-001–012 |
| [108](108_snapshot-input-and-collection-boundaries.md) | Snapshot interactions enforce identity at native input dispatch | Accepted | REQ-BT-008, REQ-BT-009, REQ-BT-025 |
| [109](109_console-capture-uses-ordered-context-identities.md) | Navigation console capture uses ordered context identities | Superseded by ADR-110 | REQ-BT-004, REQ-BCLI-007 |
| [110](110_console-capture-tracks-document-incarnations.md) | Navigation console capture tracks document incarnations | Accepted | REQ-BT-004, REQ-BCLI-007 |
| [111](111_console-capture-attaches-isolated-frame-targets.md) | Console capture attaches isolated frame targets | Accepted | REQ-BT-004, REQ-BCLI-007 |
| [112](112_browser-cli-shares-verified-release-publication.md) | Browser CLI shares verified release publication | Accepted | REQ-DESKTOP-REL-005/009/010/011 |
| [113](113_coordinator-api-recipes-are-non-exhaustive.md) | Coordinator API recipes are non-exhaustive | Accepted; partially superseded by ADR-397 | REQ-GR-007, REQ-AUQ-009; Phoenix API guidance |
| [397](397_coordinator-question-decisions-keep-their-origin.md) | Coordinator question decisions keep their origin | Accepted; partially supersedes ADR-113 | REQ-GR-007, REQ-BW-003 |
| [114](114_admit-exact-target-ledger-for-prepared-current-schema-activation.md) | Admit the exact target ledger for prepared current-schema activation | Accepted; partially supersedes ADR-105's prepared-source restriction | REQ-COMP-012, REQ-LDD-019–022, REQ-PD-021 |
| [115](115_protect-exact-114-to-128-published-release-activation.md) | Protect exact 114-to-128 published-release activation with an independently pinned controller | Accepted; partially supersedes ADR-102/105's protected-source restriction | REQ-COMP-012/013, REQ-LDD-004/011/019–024, REQ-PD-010/012/021–022 |
| [116](116_protect-exact-65-to-128-systemd-published-release-activation.md) | Protect exact 65-to-128 systemd published-release activation | Accepted | REQ-COMP-014, REQ-PD-003/010/012/019, REQ-PD-023–027 |
| [117](117_recover-interrupted-pre-marker-systemd-activation.md) | Recover interrupted pre-marker systemd activation | Accepted | REQ-COMP-014, REQ-PD-023–026 |
| [129](129_qualify-exact-prepared-linux-systemd-candidate.md) | Qualify exact prepared Linux systemd candidate | Accepted | REQ-COMP-016, REQ-PD-002/003/012/021/024/025/029 |
| [130](130_commission-exact-237100-linux-artifact-preparation.md) | Commission the exact 237100 Linux artifact operation | Accepted | REQ-DESKTOP-REL-013; REQ-DESKTOP-REL-012 and REQ-COMP-015 boundaries unchanged |
| [131](131_single-conversation-name-and-allocated-slug.md) | One conversation name with an allocated route projection | Accepted | REQ-CID-001–006, REQ-CHN-007, REQ-COMP-001/002 |
| [132](132_retire-duplicate-naming-mutations.md) | Retire duplicate naming mutations after caller migration | Accepted | REQ-CID-001/005, REQ-CHN-007, REQ-COMP-001/002 |
| [128](128_repair-failure-stopped-truth-includes-persistence.md) | Repair failure stopped truth includes persistent auto-start absence | Accepted | REQ-LDD-025 |
| [133](133_standalone-controller-owns-durability-and-supervision.md) | The standalone deployment controller owns durability and child supervision | Accepted | REQ-SDC-001, REQ-SDC-003–012; `DeploymentAttempt`, `AttemptStore`, `SupervisedChild` |
| [134](134_controller-loss-detaches-and-fences-surviving-guardian.md) | Controller loss detaches and fences the surviving guardian | Accepted | REQ-SDC-008, REQ-SDC-012; `GuardianBinding`, `SurvivingGuardianBoundary` |
| [135](135_native-guardian-ipc-and-runner-are-same-build-pre-adoption.md) | Native guardian IPC and runner are same-build pre-adoption surfaces | Accepted | REQ-SDC-011–020; `DisposableNativeGuardianRunner` and native IPC, admission, persistence, reconnect, and qualification contracts |
| [136](136_retained-native-results-use-application-only-recovery.md) | Retained native results use application-only recovery | Accepted | REQ-SDC-013, REQ-SDC-015, REQ-SDC-017–020; completed-but-unapplied native sampling recovery |
| [137](137_owned-root-child-enumeration-is-distinct-native-authority.md) | Owned-root child enumeration is distinct native authority | Accepted | REQ-SDC-011, REQ-SDC-013, REQ-SDC-015, REQ-SDC-017–021; native `ListChildren`, schema v6, protocol v6 |
| [138](138_exact-root-identity-observation-is-distinct-native-authority.md) | Exact-root identity observation is distinct native authority | Accepted | REQ-SDC-011, REQ-SDC-013, REQ-SDC-015, REQ-SDC-017–022; native `ObserveIdentity`, schema v7, protocol v8 |
| [139](139_retained-exact-root-identity-results-use-application-only-recovery.md) | Retained exact-root identity results use application-only recovery | Accepted | REQ-SDC-018, REQ-SDC-022; completed-before-application native `ObserveIdentity`, schema v7, protocol v9 |
| [140](140_already-durable-native-sampling-failures-use-explicit-custody-settlement.md) | Already-durable native sampling failures use explicit custody settlement | Accepted | REQ-SDC-018–020; native sampling failure custody, schema v8, protocol v10 |
| [141](141_disposable-launchd-validation-precedes-installer-adoption.md) | Disposable launchd validation precedes installer adoption | Accepted | REQ-SDC-023; exact PreparedSource114 handoff validation without activation authority |
| [127](127_bound-exact-arm-packaging-controller.md) | Bound the exact ARM packaging repair to a separate controller | Accepted | REQ-DESKTOP-REL-004/010/012, REQ-COMP-015 boundary unchanged |
| [126](126_seal-exact-current-schema-forward-replacement.md) | Seal one exact current-schema forward replacement | Accepted | REQ-COMP-015, REQ-PD-028, REQ-LDD-025 |
| [125](125_qualify-exact-prepared-source114-candidate.md) | Qualify one exact prepared source114 candidate | Accepted | REQ-COMP-012, REQ-PD-021, REQ-LDD-019–024 |
| [124](124_public-literal-chat-uses-known-receiver-verification.md) | Public literal chat uses known-receiver verification | Accepted | REQ-API-031; built-in API guidance |
| [118](118_preserve-complete-span-schemas-with-bounded-capacity.md) | Preserve complete span schemas with bounded provider capacity | Accepted | REQ-CVT-005, REQ-CVT-006, REQ-CVT-007 |
| [119](119_separate-controlled-functional-telemetry-build.md) | Separate controlled-functional telemetry build | Accepted | REQ-CVT-001, REQ-CVT-005, REQ-CVT-006 |
| [120](120_successful-position-settles-geometric-anchor.md) | Successful positioning settles geometry without retaining command capability | Accepted | REQ-VT-003, REQ-VT-006, REQ-VT-007 |
| [121](121_web-history-selects-original-boundary-messages.md) | Web history selects original boundary messages without duplicating the default handoff projection | Accepted | REQ-API-030, REQ-CONV-023/026, REQ-COMP-001 |
| [122](122_pagehide-delivery-uses-collector-and-export-evidence.md) | Departing-document delivery uses collector acceptance and export evidence | Accepted | REQ-CVT-004, REQ-CVT-005, REQ-CVT-006 |
| [123](123_retain-pre-session-browser-authority.md) | Retain pre-session browser authority and distinguish CLI profile lifetimes | Accepted | REQ-BCLI-006a, REQ-BROWSER-WS-001 |
| [142](142_ordinary-skill-catalog-is-executor-turn-local.md) | Ordinary skill catalog advertisement is executor-turn-local | Accepted | REQ-SK-007, REQ-SK-008, REQ-SK-009 |
| [143](143_bounded-owned-child-settlement-after-launch.md) | Bound owned-child settlement after Bash launch | Proposed | REQ-BASH-017 |
| [144](144_output-budget-is-declared-model-maximum-and-exhaustion-is-terminal.md) | Output budget is the declared model maximum, and output exhaustion is a distinct terminal error | Accepted | REQ-LLM-003, REQ-LLM-004f, REQ-LLM-006c |
| [190](190_generic-ordinary-forward-proof-begins-after-quiescence.md) | Generic ordinary forward proof begins after quiescence | Accepted | REQ-COMP-013/019, REQ-LDD-023/028 |
| [191](191_native-create-and-rename-use-shared-application-actions.md) | Native create and rename use shared application actions | Accepted | REQ-GR-007, REQ-CCR-013, REQ-CID-007 |
| [211](211_native-continue-reuses-generated-handoff-admission.md) | Native Continue reuses generated handoff admission | Accepted | REQ-GR-007/019, REQ-BED-020/021/020b/030 |
| [209](209_native-automatic-continuation-is-preference-only.md) | Native automatic continuation is preference-only | Accepted | REQ-GR-007/020, REQ-BED-020, REQ-API-029 |
| [192](192_goal-admission-requires-explicit-auto-continue.md) | Goal admission requires explicit automatic continuation | Accepted | REQ-GOAL-AC-001–004 |
| [149](149_selective-coordinator-checkins.md) | Selective coordinator check-ins and attention-first briefings | Accepted | REQ-GR-011 |
| [150](150_concrete-coordinator-reporting-and-blocker-recovery.md) | Concrete Coordinator reporting and blocked-work recovery | Accepted | REQ-GR-011 |
| [148](148_qualify-exact-ordinary-launchd-source129-to-target131.md) | Qualify exact ordinary launchd source 129 to target 131 | Accepted | REQ-COMP-019, REQ-LDD-023/028 |
| [147](147_readable-generated-handoffs-retain-source-authority.md) | Readable generated handoffs retain explicit source authority | Accepted; partially supersedes 054 | REQ-BED-020b/021/030, REQ-LLM-004m |
| [146](146_context-capacity-preserves-output-and-semantic-continuity.md) | Shared capacity planning preserves output headroom and semantic continuity | Accepted | REQ-LLM-004f/004j–004m, REQ-BED-020a, REQ-STR-012, REQ-AN-011 |
| [145](145_coordinator-check-in-drives-scoped-work.md) | Coordinator check-ins drive scoped work and report outcomes | Accepted | REQ-GR-010, REQ-GR-011, REQ-GR-013 |
| [189](189_slack-owner-gestures-bind-intentional-returns.md) | Owner gestures bind intentional Slack returns | Accepted | REQ-SG-001–007/009–014/016 |
| [151](151_bound-discovery-and-refresh-new-explicit-requests.md) | Bound discovery and refresh new explicit requests | Accepted | REQ-SG-003/017 |
| [152](152_private-notifications-use-an-owner-command.md) | Private notifications use an owner command | Superseded by ADR-155 | REQ-SG-015 |
| [153](153_slack-gateway-uses-native-conversation-services.md) | Slack ingress uses native conversation services | Accepted | REQ-SG-004/008/009, REQ-CCR-001 |
| [154](154_slack-clarifications-hand-off-to-phoenix.md) | Slack clarifications hand off to Phoenix | Question-text publication superseded by ADR-155 | REQ-SG-012/013 |
| [155](155_slack-signals-are-best-effort-and-questions-stay-native.md) | Slack signals are best effort and questions stay native | Prototype compatibility superseded by ADR-188 | REQ-SG-005/006/012/013/014/015/016/017 |
| [188](188_slack-gateway-supports-only-its-final-public-schema.md) | Slack gateway supports only its final public schema | Accepted | REQ-SG-005/011/012/015/017; REQ-COMP-002/020 |
| [210](210_original-target-touch-routing-follows-contact-ownership.md) | Original-target touch routing follows contact ownership | Accepted | REQ-MLRU-014, REQ-MLRU-017 |
| [212](212_outcome-delegation-with-owner-method-autonomy.md) | Outcome delegation with owner method autonomy | Proposed | REQ-GR-011 |
| [213](213_macos-bash-launch-qualification-is-the-only-hosted-launch-ci.md) | macOS Bash launch qualification is the only separate hosted launch CI | Accepted | REQ-BASH-017 |
| [214](214_coordinator-speaks-as-ember.md) | The Coordinator speaks as Ember, the phoenix on the user's shoulder | Accepted | REQ-GR-021, REQ-GR-011 |
| [215](215_tool-round-identities-are-validated-before-dispatch-and-reset.md) | Tool-round identities are validated before dispatch and reset | Accepted | REQ-BED-004, REQ-BED-007 |
| [216](216_explicit-local-tool-selector-reuses-local-admission.md) | Explicit local tool selection reuses local admission | Accepted; remote-SQL public tool shape partially superseded by 222 | REQ-FED-001, REQ-FED-002, REQ-FED-019 |
| [217](217_reminders-submit-through-standard-input-admission.md) | Reminders submit through standard input admission | Accepted | REQ-REM-001–009 |
| [218](218_reminder-occurrence-identities-are-reserved.md) | Reminder occurrence identities are reserved at fresh input admission | Accepted | REQ-REM-005/008, REQ-API-033 |
| [219](219_reminder-reservations-cover-canonical-aliases-and-fresh-openings.md) | Reminder reservations cover canonical aliases and fresh openings | Accepted | REQ-API-033, REQ-REM-005 |
| [220](220_reminder-management-errors-use-existing-fail-stop.md) | Reminder management errors use existing fail-stop authority | Accepted | REQ-REM-006, REQ-DWF-043, REQ-BED-033 |
| [221](221_coordinator-authority-uses-conversational-approval-and-direct-tools.md) | Coordinator Authority uses conversational approval and direct tools | Accepted | REQ-AUTH-001–006, REQ-GR-007/013/022 |
| [222](222_unified-local-and-federated-database-query.md) | One authority-shaped database query surface selects local or federated execution | Accepted | REQ-FED-001–003, REQ-RQD-001/005/009/010 |
| [223](223_kache-v1-restores-automatic-selection.md) | Qualified Kache v1 restores automatic compiler-cache selection | Superseded by ADR-224 (selection); v1.0.0 debugger evidence remains historical | development methodology; REQ-COMP-001, REQ-COMP-008 |
| [224](224_kache-default-waits-for-identifiable-isolation-fix.md) | Kache default waits for an identifiable isolation fix | Selection conclusion superseded by ADR-225; historical v1.0.0 evidence retained | development methodology; REQ-COMP-001, REQ-COMP-008 |
| [225](225_kache-v1-2-2-strict-local-only-selection.md) | Select Kache v1.2.2 only behind a Phoenix-owned local-only boundary | Accepted (extended to Linux x86_64 by ADR-289) | development methodology; REQ-COMP-001, REQ-COMP-008 |
| [226](226_coordinator-research-uses-explicit-file-targets.md) | Coordinator research agents use explicit file targets | Superseded by 227 | REQ-GR-007, REQ-SA-001, REQ-SA-002, REQ-SA-007 |
| [227](227_coordinator-inline-agents-reuse-targeted-bash.md) | Coordinator inline agents reuse targeted Bash | Accepted | REQ-GR-007, REQ-SA-002, REQ-SA-007, REQ-BASH-012, REQ-BASH-013 |
| [229](229_ember-conversation-list-entry.md) | Name and pin Ember in conversation navigation | Accepted | REQ-GR-023, REQ-IOS-022 |
| [228](228_coordinator-inline-child-bash-controller-retirement.md) | Coordinator inline children retire their Bash controllers before parent acceptance | Accepted | REQ-GR-007, REQ-BASH-017, REQ-BASH-018, REQ-SA-003, REQ-SA-004, REQ-SA-005 |
| [240](240_http-connection-recovery-retries-under-existing-ownership.md) | HTTP connection recovery retries under existing ownership | Accepted | REQ-MCP-003/005/007/012/013/018; REQ-SG-017 |

| [241](241_close-writer-authority-is-immutable-run-evidence.md) | Close writer authority is immutable run evidence | Accepted | REQ-WL-002b, REQ-WL-002c, REQ-WL-002e |

## For agents: which decisions bind your task

Consult the relevant ADRs before starting work of each kind.

| Task type | Relevant ADRs |
| --- | --- |
| Changing reminder occurrence identity, time eligibility, management or ordinary input acceptance | 217, 218, 219, 220 |
| Changing navigation console attribution or CDP context ownership | 110/111, superseding 109, with 107/108 |
| Changing conversation Markdown disclosures, their source ranges, streaming selection, or find interpretation | 099 |
| Changing Codex model discovery, availability, or account-bound routing | 062, then 052 and 034 |
| Changing Codex reset-credit listing, redemption, or post-redemption resume | 208, then 062 and 085 |
| Configuring named workers, tiers, or sub-agent model routes | 052, within 034's compatibility scope |
| Selecting or qualifying development compiler-cache defaults | 289, 225, then 224/223/079/078 and 034 |
| Changing pending-question identity compatibility or legacy tokenless settlement | 082, then 034 |
| Specifying parallel Work-child qualification, admission, shared WorkScope collaboration, cancellation/start, or parent-result delivery | 059, then 052 and 026 |
| Implementing federation instance identity or bounded known-credential SQL exclusions | 083, within 034's compatibility scope |
| Changing the public local/federated database-query surface or selector authority | 222, then 216, 083, and 034 |
| Implementing federation peer TLS trust, enrollment transfer, or peer origins | 352, then 093, 092, 083, and 034 |
| Changing owner-password or federation peer-credential domains | 094, then 083 and 034 |
| Changing federated watch event classes, subscription event profiles, or subscription endpoint versions | 366, then 257 and 034 |
| Changing Codex route admission or private continuation account identity | 085, preserving 062's advisory discovery policy |
| Changing MCP credential removal or restart recovery | 086, within 034's compatibility scope |
| Changing automatic HTTP connection recovery or Slack connection-health reporting | 240, within 034 and 086's recovery scope |
| Specifying native Close, exact blockers, failure, startup observation, History cleanup attention, mandatory Global failure delivery, or explicit safe retry | 286 supersedes branch-local 288's automatic completion-only policy and 088's in-Close discard/disposable alternative; retain 088's bounded execution/lifecycle policy, 241's writer evidence, and the identity/ownership safeguards of 026/040/041/042/080 |
| Creating or restructuring Phoenix spec artifacts | 000 |
| Deciding whether to create a new `design.md` | 000 |
| Migrating legacy `specs/*/design.md` content | 000, 001, 002, 003, 004, 005, 006 |
| Specifying bash command execution / wait-window semantics | 001 |
| Specifying Global Coordinator Bash authorization or sandbox policy | 047, then 027 and 001 |
| Specifying filesystem-free Coordinator inline-child Bash ownership, launch admission, terminal cleanup, or parent acceptance | 228 for controller retirement, preserving 227's explicitly targeted write capability |
| Specifying bash handle state observation or response shaping | 002 |
| Specifying bash process cleanup, shutdown cleanup, or kill escalation policy | 003 |
| Specifying inline-terminal history commit, per-command rounds, or user-origin attribution | 004 |
| Deciding which tools a user may invoke directly (user tool invocation eligibility) | 005 |
| Retiring wake execution and preserving wake history | 098, within 034's compatibility scope; 006/011/012 are historical only |
| Specifying durable conversation creation, worker claims, retries, or provisioning cleanup | 007 |
| Migrating product creation provisioning stages or changing checkpoint progression | 104, then 044, 043, 034, and 007 |
| Specifying request-bound creation identity, immutable creation pins, atomic creation publication, or staging cleanup ownership | 043 for the private staging boundary, then 044, 007, and 031 |
| Specifying multi-PR branch observation, active PR targeting, or bash terminal-edge reconciliation | 008 |
| Specifying native process resource sampling, Work Scope health, or resource-observation freshness | 009 |
| Specifying native macOS self-deployment, activation, rollback, or installed-state-preserving restart | 379 for where restart runs, then 050 and 010 |
| Specifying protected prepared artifacts or paired launchd ProductConversation database recovery | 076, 077, within 034; then 050 and 017 |
| Qualifying prepared current-schema admission from exact migration 123 or the exact migration-128 target | 114 partially supersedes the prepared-source restriction in 105; retain the exact target from 105 and the activation/recovery boundaries from 102, then 034 |
| Qualifying protected exact migration-114 to exact migration-128 published-release activation with separate controller pinning | 115 partially supersedes the protected-source restriction in 102/105; retain 105's exact target, 102's lifecycle, and 114's prepared admissions, then 034 |
| Qualifying the migration-123 to exact migration-128 ordinary activation interval | 105 supersedes the interval portion of 103; retain its activation/recovery boundary, then 104 and 034 |
| Modifying pre-stop capacity reservation cleanup, cleanup-only recovery, or reservation-evidence ownership | 106, then 010, 034, 102, and 076 |
| Specifying authoritative build identity, candidate verification, legacy predecessor rollback, or bare-supervisor replacement | 064, then 017 and 010 |
| Reviewing historical wake registration, observation, or resume records | 098 governs retirement; 006, 011, 012 record former behavior without execution authority |
| Specifying the shared durable workflow engine, profiles, migration, or drain | 013, 014, 015, 016, 019, 020, 024 |
| Specifying product conversation lifecycle versus WorkScope resource ownership, continuation topology, or worktree lifecycle across continuations | 026 |
| Specifying Work-subagent trust, sandboxing, or inherited worktree ownership | 068, then 067 |
| Specifying approval-time or restart-time runtime capability projection from WorkScope authority | 067, then 049, 026, and 039 |
| Specifying ProductConversation persistence identity, aggregate presentation, transcript-member authority, Close-attempt ownership, or staged lifecycle/attachment authority cutover | 031 and 026, refined by 046 |
| Specifying hidden GitRepository identity, mutable repository locator/default-branch observations, database replacement/rollback, retained restart-repair evidence, repository authority activation, or repository survival beyond one deleted conversation | 035 for activation, then 033, 032, 031, and 026 |
| Specifying workflow CAS, effect claims, leases, ambiguity, or compensation | 014, 019 |
| Specifying local SQLite authority classification, persistence-health fail-stop, or restart reconstruction | 036, then 024, 020, 014 |
| Specifying post-tool direct-turn restart recovery or bounded owed-baton settlement | 074, then 024, 020, 014 |
| Specifying observations, receipts, reducer delivery, or runtime acceptance | 015, 019 |
| Specifying cross-platform production deployment, Linux activation, or shared candidate preparation | 017, 010 for launchd refinements |
| Repairing protected packaging for the exact ARM forward-replacement candidate | 127; fixed candidate, separate controller, no generic selection or compatibility expansion |
| Specifying the exact commissioned 237100 Linux artifact operation | 130; fixed candidate/target, closed two-file evidence, no generic Linux or deployment authority |
| Replacing a committed/pending exact current-schema candidate without losing its fence | 126; sealed deterministic child, original claim, no predecessor or snapshot replay |
| Qualifying the exact prepared source114 launchd candidate | 125, then 114, 115, 105 and 034; no generic prepared114 |
| Specifying standalone controller durability, surviving guardian custody, native runner IPC, owned-root child enumeration, exact-root identity observation, retained-result application recovery, failed-result custody settlement, or disposable installer validation | 125, 133, 134, 135, 136, 137, 138, 139, 140, 141; 034 for compatibility limits |
| Protecting the exact systemd prefix65-to-RC4-target128 published-release activation | 116 and 117, then 034 and 017; bounded pre-marker interruption recovery, no launchd impact or generic interval support |
| Qualifying the exact prepared237100 Linux systemd prefix65-to-target128 activation | 129, then 116/117, 034 and 017; keep published protocol 2 and prepared protocol 3 as distinct exact source authorities |
| Adding compatibility, downgrade, rollback, database-replacement, or internal SQLite timestamp guarantees | 034, then the owning feature ADRs (033 for GitRepository Foundation) |
| Migrating invalid historical continuation dispatch intents | 053, then 034 and 026 |
| Retiring commission-review execution, pending approval state, or specialized history/viewer authority | 038, then 034 |
| Specifying in-app published release discovery, approval-bound self-update, or post-reconnect release-update status hydration | 018, 017 |
| Evaluating proposed signed macOS direct-distribution authentication or draft publication mechanisms | Proposed ADR-063 (non-binding), then 034, 018, and 017 |
| Specifying modern build identity or role-bound legacy predecessor rollback | 064, then 034, 017, and 010 |
| Working on stable/RC release version parsing, Apple bundle mapping, or prerelease publication classification | 065, then proposed 063 and 018 |
| Specifying the Coordinator surface, current-activity orientation, or database read boundary | 066 for on-demand activity, 027 for tool eligibility, then 022 and 021 for Coordinator-specific evidence and UI history |
| Specifying standing Coordinator Authority, conversational approval or read/set tools | 221, with 066 for stable prompt context and 070 for input provenance |
| Specifying task-approval side effects, placement choices, task-file status, or Git use during approval | 313, 314 and 315, then 287 |
| Changing how a Coordinator reads, decides or answers a conversation's blocking plan review or question, locally or on a saved peer | 373, then 366 and 287 |
| Specifying projects task-file shapes, proposal classification, or managed approval behavior across taskmd and plain markdown briefs | 023 |
| Specifying continuation summary retry, restart recovery, or exactly-once commit | 025 |
| Specifying provider prompt persistence authority, bounded transcript projection, or continuation prompt freezing | 045, then 025 and 031 |
| Specifying automatic continuation defaults, consent, admission, or generated-context authority | 256 for new-aggregate defaults; 054, then 025, 031, 045, and 046 for admission and authority |
| Specifying iOS grounding, server-backed file browsing, prose reading, or anchored comments | 030, then 029, 028, and 026 for draft authority, reader sessions, the companion boundary, ProductConversation, and WorkScope ownership |
| Specifying ordinary-parent predecessor recall, planning-parent recall eligibility, or continuation recall orientation | 051, then 027, 031, and 045 |

## Decision dependencies

```text
ADR-000 (adopt spEARS v2 for new work)
   └── establishes the shared ADR chain and incremental legacy-spec migration path
      ├── ADR-001 (Bash handles are first-class process-local entities with wait windows)
      │  ├── ADR-002 (Bash handle state uses watch-backed exit notifications and snapshot shaping)
      │  └── ADR-003 (Bash process cleanup uses subreaper plus shutdown kill-tree)
      ├── ADR-005 (User tool invocation is limited to self-service tools)
      │  └── ADR-004 (Inline terminal records per-command bash rounds in shared history — the bash specialization)
      ├── ADR-006 (Wake contracts are persisted conversation-scoped terminal waits)
      ├── ADR-007 (Conversation creation uses fenced reconciliation)
      ├── ADR-008 (Multi-PR selection uses durable settled-branch observations plus explicit active-PR targeting)
      ├── ADR-009 (Native process metrics use shared demand-driven observation generations)
      ├── ADR-083 (Federation establishes stable instance identity and excludes known credentials from agent SQL)
      │   └── ADR-092 (Federation pins imported private-CA trust per peer)
      │       ├── ADR-093 (Federation validates CA capability and types IPv6 persistence)
      │       └── ADR-352 (Federation requires an owner password, bundles define the peer, and peer-facing output is narrowed)
      ├── ADR-034 (Compatibility guarantees are explicit and data-aware)
      │   ├── ADR-116 (Protect exact 65-to-128 systemd published-release activation; independent exact-release exception)
      │   │   └── ADR-117 (Recover interrupted pre-marker systemd activation; retained predecessor only, no launchd impact)
      │   │       └── ADR-129 (Qualify exact prepared237100 Linux candidate; retain protected lifecycle and published route)
      │   ├── ADR-038 (Commission review is retired with forward history recovery)
      │   ├── ADR-102 (Current-schema prepared activation commits at the database-write boundary)
      │   │   └── ADR-103 (Ordinary forward candidate launch is the downgrade boundary)
      │   │       └── ADR-105 (Qualify migration 128 for bounded current-schema activation; supersedes interval portions of 102/103 and applies ADR-104)
      │   │           └── ADR-114 (Admit exact target ledger as a prepared source; retain 105 target and 102 boundary)
      │   │               └── ADR-115 (Protect exact 114-to-128 published release; independent controller, same lifecycle; retain 114 prepared admissions)
      │   ├── ADR-053 (Invalid continuation intents retire without fabricated identity)
      │   ├── ADR-082 (Legacy AUQ waits retain identity absence)
      │   └── ADR-060 (Parallel Work admission is explicitly model-qualified)
      ├── ADR-036 (Local SQLite authority loss fails stop)
      │   └── applies ADR-014, ADR-020, ADR-024, and ADR-034 at the local persistence-health boundary
      ├── ADR-037 (Legacy direct-turn terminal ambiguity is retired as failure)
      │   └── applies ADR-024 and ADR-034 to pre-obligation materialized direct turns
      ├── ADR-010 (launchd deployment uses an independent transaction helper)
      │   ├── ADR-106 (Pre-stop capacity cleanup is a cleanup-only recovery boundary)
      │   ├── ADR-017 (production deployment shares preparation but keeps backend-owned activation)
      │   │   └── ADR-018 (release updates use published release previews and approval-bound installations)
      │   │       └── ADR-063 [Proposed] (direct distribution uses protected signing and private draft publication)
      │   │           └── ADR-065 (Release candidates share the stable artifact path)
      │   │   └── ADR-064 (Modern build identity is full-length and legacy rollback is role-bound)
      │   └── ADR-050 (launchd restart preserves installed state through an independent helper)
      │   └── ADR-133 (Standalone controller owns durability and child supervision)
      │       └── ADR-134 (Controller loss detaches and fences the surviving guardian)
      │           └── ADR-135 (Same-build pre-adoption native guardian IPC and runner)
      │               ├── ADR-136 (Retained native results use application-only recovery)
      │               │   ├── ADR-137 (Owned-root child enumeration is distinct native authority)
      │               │   │   └── ADR-138 (Exact-root identity observation is distinct native authority)
      │               │   │       └── ADR-139 (Retained exact-root identity results use application-only recovery)
      │               │   └── ADR-140 (Already-durable native sampling failures use explicit custody settlement)
      │               └── ADR-141 (Disposable validation; also extends exact PreparedSource114 ADR-125)
      ├── ADR-011 (Wake-plane core uses registration receipts and durable runtime observations)
      │   └── ADR-012 (Wake-resume scheduling uses a durable acceptance outbox)
      └── ADR-013 (Durable workflows use normalized core and typed profiles)
          ├── ADR-014 (Workflow CAS and leased effect authority)
          ├── ADR-015 (Observation, receipt, and runtime acceptance are distinct)
          ├── ADR-016 (Durable-workflow boundaries include client acceptance and adoption)
          ├── ADR-019 (Runtime ownership requires positive evidence)
          └── ADR-020 (Durable-workflow core matches one scheduler authority and durable acknowledgement)
              └── ADR-024 (Direct-turn authority is partitioned by semantic fact)
      ├── ADR-025 (Continuation compaction is an idempotent durable operation)
      │   └── ADR-045 (Provider prompts use persisted generation-fenced projections)
      │       └── ADR-054 (Automatic continuation admission binds consent and context authority)
      ├── ADR-021 (The Coordinator surface is chat-only)
      │   └── ADR-022 (The Coordinator uses bounded relational evidence)
      │       └── ADR-027 (Write-capable ProductConversations use bounded global evidence)
      │           └── ADR-051 (Predecessor recall is bound to the executing transcript)
      ├── ADR-023 (Projects accept taskmd files by default and plain markdown briefs through one task-source seam)
      ├── ADR-024 (Direct-turn authority is partitioned by semantic fact)
      └── ADR-026 (Product conversation lifecycle is separate from WorkScope resource ownership)
          ├── ADR-067 (WorkScope authority projects one runtime capability)
          ├── ADR-028 (iOS companion adds read-only project context and prose review)
          │   └── ADR-029 (iOS companion uses session-scoped prose feedback)
          │       └── ADR-030 (iOS prose-review authority survives the composer handoff)
          └── ADR-031 (ProductConversation persistence uses staged single authority)
              ├── ADR-046 (ProductConversation owns aggregate presentation without duplicating transcript authority)
              ├── ADR-043 (Creation staging uses a private locked namespace)
              ├── ADR-044 (Creation publication uses request-bound identity and immutable starting pins)
              │   └── ADR-104 (Product creation stages backfill from durable evidence)
              └── ADR-032 (GitRepository is hidden infrastructure; Project is retired)
                  ├── ADR-033 (Database rollback is offline and Foundation observations use relational scalar storage)
                  └── ADR-035 (Repository authority activation is consumer-triggered and offline)
```

## Conventions

- **Numbering** is sequential across the whole project: `000`, `001`, … Copy
  [`_TEMPLATE.md`](_TEMPLATE.md) to `NNN_<slug>.md` and fill every section.
- **Scope** is declared in each ADR's `Affects:` line, not by directory — every
  ADR shares this one folder.
- **Superseding:** create a new ADR, set the old one's Status to “Superseded by
  ADR-NNN”, and cite the old decision in the new ADR's *Options considered*.
  Never edit an accepted decision to match later reality.
- **After adding an ADR,** add its row here and update the task-routing table if
  the decision should be consulted for a common kind of work.

Capacity planning across ordinary requests, handoffs and model switches is governed by [ADR-146](146_context-capacity-preserves-output-and-semantic-continuity.md), affecting REQ-LLM-004f/004j–004m, REQ-BED-020a, REQ-STR-012 and REQ-AN-011.

Generated handoff readability and explicit source authority are governed by [ADR-147](147_readable-generated-handoffs-retain-source-authority.md); automatic initiation remains governed by ADR-054.

Goals schema extraction and refusal of unsupported migration lineages are governed by [187](187_goal-main-migration-identity-reconciliation.md), implementing REQ-COMP-020 without extending deployment compatibility. [ADR-246](246_admit-exact-canonical-158-before-156-ledger.md) qualifies only its predecessor-continuity rule for the exact canonical 158-high ledger whose sole missing embedded predecessor in the post-129 registered tail is migration 156.

Goal admission requires explicit automatic continuation without locking existing Goal management or the OFF gesture: [192](192_goal-admission-requires-explicit-auto-continue.md), implementing REQ-GOAL-AC-001–004.

Exact installed predecessor retention with same-transaction verified database recovery evidence is governed by [281](281_retain-exact-installed-predecessor-for-manual-recovery.md), implementing REQ-LDD-034 and REQ-COMP-023.

iOS does not delete local data on a not-found response: [346](346_ios-does-not-delete-on-a-not-found-response.md), implementing REQ-IOS-005.

The product-conversation list stream sends the list as its first event, after subscribing: [358](358_list-stream-sends-the-list-first.md), implementing REQ-API-035, REQ-IOS-005 and REQ-CONV-001.

Every write to a table the product-conversation list is read from runs through `phoenix_db::list_write`, enforced by an ast-grep rule, so the list stream re-sends the list when it changes: [359](359_list-writes-go-through-one-path.md), implementing REQ-API-035.

Each product-conversation list row names what its latest transcript row waits on the user for, so a switch between kinds of waiting changes the list: [360](360_list-rows-name-what-they-wait-for.md), implementing REQ-API-035.

A model's catalog entry, the access plans that reach it, and the routing order between them are separate layers; each conversation pins one access plan, legacy `[llm]` setups synthesize byte-identical plans, and listings filter what is offered but never what a pinned route executes: [362](362_model-access-plans-separate-catalog-access-and-routing.md), implementing REQ-LLM-015 through REQ-LLM-018.

The instance-owned Coordinator home supplies one bounded live workflow playbook, independent of saved Authority and historical files: [363](363_coordinator-home-playbook-is-live-workflow-guidance.md), implementing REQ-GR-017.

Built-in model identifiers are typed, twelve superseded built-ins retire to explicit replacements, and GPT-6.2 Sol qualifies individually for parallel Work: [365](365_prune-superseded-built-ins-and-qualify-gpt-62-sol.md). Built-in Astra parents qualify by lineage under [378](378_qualify-astra-lineage-for-parallel-work.md). Both address REQ-LLM-003, REQ-SA-001, and REQ-PROJ-008.

Federated watches forward question and task-approval wait entry only on subscriptions created with the `terminal_and_waits_v2` event profile, while terminal-fact v1 endpoints and shapes stay unchanged for mixed-version peers: [366](366_federated-watch-wait-events-use-a-negotiated-event-profile.md), implementing REQ-FED-009, REQ-FED-029, and REQ-FED-030.

A helper plan refreshes a rejected credential once through awaiting-recovery, bounds every helper run by 15 minutes, and an optional per-plan connectivity probe, run only after a failure, reports an unreachable plan as user-resumable `connectivity_unavailable` that the error banner re-checks and resumes: [367](367_helper-plans-refresh-rejected-credentials-once-and-probes-diagnose-unreachable-plans.md), implementing REQ-CREDHELPER-004/007/009/010, REQ-LLM-006/015/018/019, and REQ-BED-006.

A streaming LLM attempt that fails with no provider events for at least 120 seconds is never retried automatically, retry-ended failure text carries attempt telemetry, every retryable attempt failure logs one executor WARN, and pending sub-agents push their live phase and retry to the parent's stream: [368](368_silent-stalls-skip-automatic-retry-and-children-push-live-activity.md), implementing REQ-LRV-004/009/010, REQ-LLM-006, REQ-BED-006, REQ-SA-004, and REQ-SA-013.

Streaming built-in Gemini requests on non-Google Chat endpoints send `extra_body.google.thinking_config` with `include_thoughts` instead of `reasoning_effort`, and flagged thought deltas count only as progress, never as content or replay: [369](369_stream-gemini-thought-summaries-as-progress-only.md), implementing REQ-LLM-009b and affecting REQ-LLM-004e/005/009/011.

The iOS transcript moves from SwiftUI's lazy stack to a UIKit collection view with one owner of its offset, behind a flag in three slices; cells host rows in child hosting controllers, heights are measured once per key and cached, and an accessibility query builds cells for the rows in view only: [370](370_ios-transcript-on-a-collection-view.md), implementing REQ-IOS-031 and affecting REQ-IOS-028 and REQ-IOS-010.

The Rust runtime uses a shared time boundary, and provider attempts include host suspend in their elapsed-time deadline. See [371](371_phoenix-owns-time-and-provider-deadlines-include-suspend.md), implementing REQ-LLM-011 and amending ADR-048.

A configured MCP loopback callback can be used for dynamic client registration. See [372](372_register-mcp-clients-with-explicit-loopback-callbacks.md), amending ADR-251 and affecting REQ-MCP-010 and REQ-MCP-020.

Sub-agents wait for a recovering credential in `AwaitingRecovery`, resume only their pending request, and fail distinctly on helper failure, a 10-minute bound and cancellation; a typed `sign_in_required` source signal, never a helper failure, produces the sign-in message: [374](374_sub-agents-wait-for-credential-recovery-and-resume-only-the-pending-request.md), implementing REQ-SA-014 and REQ-CREDHELPER-011 and affecting REQ-SA-013 and REQ-BED-006.

The native Phoenix user config can define MCP servers with the same fields as the legacy JSON sources. See [375](375_load-mcp-servers-from-native-user-config.md), implementing REQ-MCP-001 and REQ-MCP-015.

A conversation created in a Git checkout works in a Phoenix-managed worktree by default; an explicit per-request `workspace` of `use_this_checkout` instead works in the selected checkout, which Phoenix does not own, with the choice frozen in the durable creation intent and sent to saved peers only when chosen: [376](376_sharing-a-checkout-is-a-per-request-workspace-choice.md), affecting REQ-PROJ-001, REQ-PROJ-002, REQ-PROJ-029, REQ-CCR-001, REQ-CCR-013, REQ-FED-022, REQ-FED-024, and REQ-WL-002b.

Global Coordinator extensions come only from operator-owned system and user roots behind a trusted-path check, stay inert until a same-scope activation names them for the Coordinator's product conversation id, and are gated by one effective policy for both advertisement and dispatch: [377](377_coordinator-extensions-are-operator-activated-and-source-bound.md), implementing REQ-CEXT-001–008 and affecting REQ-MCP-001/014 and REQ-SK-006/008.

macOS production restart is a command of the installed `phoenix_ide` executable whose independent one-shot helper runs that same executable, with machine-readable restart, status and inspection output and no dependency on a checkout, Python or `uv`: [379](379_native-launchd-restart-command-in-the-installed-executable.md), superseding the helper location in ADR-050 and implementing REQ-LDD-014 through REQ-LDD-016 and REQ-LDD-036.

The Coordinator's decision tool puts feedback only in a closed request-changes branch and decodes valid earlier calls to the same guarded action: [380](380_close-the-model-facing-task-proposal-decision-shape.md), extending ADR-373 and affecting REQ-TAT-003.

Ember’s opt-in recap uses a separate disposable topic index, exact cited evidence and durable source-bound feedback without changing chat or tracking: [382](382_ember-recap-is-a-separate-opt-in-index.md), implementing REQ-ETR-001–006.

The opt-in local MCP broker pins a saved OAuth grant per client and exposes only approved read tools through a separate Unix socket: [383](383_bind-local-mcp-capabilities-to-saved-grants.md), implementing REQ-MCPB-001–007 and affecting REQ-MCP-012/013.

Local MCP broker operators may approve reviewed read tools on a mixed-scope saved grant, and consumers can check local approval of a cached source without upstream I/O: [387](387_gate-broker-reads-and-cached-sources-by-reviewed-grant.md), replacing only ADR-383’s read-only-scope rule and affecting REQ-MCPB-001 and REQ-MCPB-003–008.

Global Ember earns one reconciliation opportunity after successful genuine work, retains it while ordinary inputs or viable sources cover it, and spends it only with a direct system input commit: [384](384_bound-global-ember-reconciliation-to-one-opportunity.md), implementing REQ-GR-025–028 and affecting REQ-GR-007.


Gmail Desktop OAuth uses an explicit native MCP opt-in, a protected fixed sibling client file, exact Google endpoints and a config/file-revision-bound grant excluded from broker eligibility; ADR-394 qualifies its exact-scope Ember eligibility: [389](389_opt-in-gmail-desktop-oauth-for-native-mcp.md), under REQ-MCP-023; live activation is separate.

Ember may reference a Gmail Desktop native grant only through its generic exact pin and only for the exact Gmail messages/labels readonly scope set; the owner callback receipt is gated, nonsecret and non-retroactive: [394](394_ember-can-pin-a-gmail-desktop-native-oauth-grant.md), qualifying ADR-389 under REQ-CEXT-010 and REQ-MCP-023.

Standalone managed workspaces use external, identity-bound locations without changing Close recovery: [391](391_external-standalone-workspace-placement.md), affecting REQ-PROJ-005 and REQ-CCR-005.

Managed creation binds new pins to durable source identity and preserves unresolved legacy pins for manual investigation: [392](392_bind-creation-pins-to-source-identity.md), affecting REQ-CCR-005A.

Explicit broker acquisition can renew an expired approved grant through the existing OAuth manager using its recorded target; `check` and owner inspection remain passive: [393](393_renew-expired-approved-broker-grants-in-the-oauth-manager.md), qualifying ADR-383 for credential renewal and affecting REQ-MCPB-004–009 and REQ-MCP-012.

Project input custody records an acceptance-time root count and retains unknown legacy captures without guessing: [395](395_capture-project-root-count-at-acceptance.md), affecting REQ-CCR-005B.

Configured compaction thresholds are absolute token counts that only lower the default: [398](398_configured-compaction-thresholds-are-absolute-and-only-lower.md), affecting REQ-LLM-020, REQ-BED-019, REQ-BED-023, REQ-BED-024 and REQ-STR-001.

Ready owner sign-in can replace an exact expired legacy OAuth predecessor without keeping its bearer installed: [396](396_keep-expired-legacy-native-login-for-owner-replacement.md), extending ADR-388 and affecting REQ-MCP-022.

A direct credential-verified local owner can explicitly replace a bound native MCP login without removing the slot. The exact-save receipt is not account continuity or transferable approval: [399](399_explicit-owner-replacement-of-a-bound-native-mcp-login.md), extending ADR-388 and affecting REQ-MCP-022/023 and REQ-CEXT-010.

An explicitly shared native OAuth slot uses Ember's trusted exact grant pin as the only tool selection: [401](401_share-embers-native-oauth-tool-selection.md), affecting REQ-MCP-024 and REQ-CEXT-010.

An iOS note's passage may run from one text block of an agent message to another, with one selection over the views that draw them: [402](402_ios-notes-span-the-text-blocks-of-a-message.md), extending ADR-309 and affecting REQ-IOS-010 and REQ-IOS-025.

Ordinary Explore and Work sub-agents discover their own cwd's conversation skills without gaining extra authority: [404](404_ordinary-subagents-discover-their-own-skills.md), extending ADR-142 and affecting REQ-SK-007/009 and REQ-SA-002/010.

Connected-host dictation and explicit audio release: [408](408_connected-host-dictation.md), affecting REQ-VOICE-001–011.

[409](409_recoverable-segmented-dictation.md) — recoverable foreground recording, bounded local previews and explicit upload.

[410](410_use-signed-phoenix-sidecar-for-gguf-dictation.md) — a recording-scoped GGUF worker in the signed Phoenix binary.

[411](411_safe-dictation-controls.md) — one-tap dictation, non-destructive Escape and deliberate discard.
