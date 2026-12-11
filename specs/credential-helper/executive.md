# Credential Helper -- Executive Summary

## Overview

Interactive credential helper support for `LLM_API_KEY_HELPER` and for access
plans with `auth = { kind = "helper" }`. When a helper requires user action
(OIDC device flow, SSO), Phoenix streams its stdout to the browser so the user
can complete auth without leaving the UI. Plans with an identical command and
TTL share one helper instance.

When the provider rejects a helper credential, Phoenix refreshes it once
through awaiting-recovery; a refreshed credential that is rejected again ends
in a terminal auth error. Every helper run is bounded by a 15-minute deadline.
On a plan with a connectivity probe, a helper failure while the plan is
unreachable is reported as a connectivity problem.

## Status

| Requirement | Title | Status | Evidence |
|---|---|---|---|
| REQ-CREDHELPER-001 | Last-Line Credential Extraction | ✅ Complete | `CredentialHelper` in `crates/phoenix-llm/src/credential_helper.rs`; `successful_run_streams_complete_and_caches_last_line`, `non_final_stdout_lines_become_line_events`, `blank_lines_are_skipped` |
| REQ-CREDHELPER-002 | Credential Status in Models Response | ✅ Complete | `CredentialStatusApi`, `credential_status_api`; per-plan `credential_status` on access plans in `/api/models` |
| REQ-CREDHELPER-003 | Auth Execution Endpoint | ✅ Complete | `run_credential_helper` (`GET /api/credential-helper/run[?plan=]`), `select_credential_helper`; `credential_helper_run_selects_the_plan_helper` |
| REQ-CREDHELPER-004 | Single Concurrent Execution | ✅ Complete | One run per helper instance; `second_subscriber_joins_running_helper_and_replays_buffer`, `rejection_while_running_joins_the_run` |
| REQ-CREDHELPER-005 | Failure Surfacing | ✅ Complete | `settle_failed`; `nonzero_exit_streams_error_and_sets_failed`, `stdout_token_with_nonzero_exit_is_a_failure` |
| REQ-CREDHELPER-006 | TTL-Based Caching | ✅ Complete | `CredentialHelper::credential_status` (expiry observed lazily); `ttl_zero_expires_valid_to_idle`, `rejecting_refreshed_token_after_it_expired_is_still_terminal` |
| REQ-CREDHELPER-007 | Bounded Refresh After a Rejected Credential | ✅ Complete | `CredentialSource::on_rejected` → `RejectionRecovery` / `RejectionTerminal` (`registry.rs`), `CredentialOrigin`; `rejecting_ordinary_valid_token_starts_refresh_after_rejection`, `rejecting_refreshed_token_fails_terminally_without_another_run`, `stale_rejection_keeps_newer_token`, `rejection_while_idle_starts_refresh_after_rejection`, `rejection_of_expired_valid_token_counts_as_idle`, `rejection_while_failed_is_terminal`, `ordinary_run_after_loop_bound_allows_one_more_refresh`; service: `helper_stream_401_awaits_refresh_then_refreshed_rejection_is_terminal`, `helper_complete_401_awaits_refresh_without_resending`, `static_key_401_is_returned_unchanged`; executor: `helper_stream_rejection_recovers_through_awaiting_recovery`, `awaiting_recovery_with_newer_cached_token_resumes_without_waiting` |
| REQ-CREDHELPER-008 | UI Auth Panel | ✅ Complete | `CredentialHelperPanel.tsx`; `AUTH ✓ / ... / ✗` indicator in `ConversationListPage.tsx`; `CredentialHelperPanel.test.tsx` |
| REQ-CREDHELPER-009 | Helper Run Deadline | ✅ Complete | `HELPER_RUN_DEADLINE` (15 minutes); `hung_helper_is_killed_at_run_deadline_and_settles_failed`, `run_deadline_does_not_wait_for_grandchild_holding_stderr` |
| REQ-CREDHELPER-010 | Connectivity Message on Helper Failure | ✅ Complete | Executor `credential_failure_event` → `CredentialFailureCause::ConnectivityUnavailable` (`credential_helper_failure_with_unreachable_probe_is_connectivity_error`); `credential_helper_event_json` adds `connectivity_message` (`credential_helper_error_names_unreachable_plan_probe`); panel: `shows the connectivity message and does not rerun the helper automatically`, `still reruns the helper automatically for an ordinary failure` |
| REQ-CREDHELPER-011 | Explicit Sign-In Requirement | ✅ Complete | `CredentialSource::sign_in_required` (default `false`; `CredentialHelper` keeps it), `LlmError::sign_in_required` / `requires_sign_in`, `LlmAuth::resolve`, Codex typed `LastFailure` from `CodexAuthError::requires_sign_in`; `explicit_sign_in_is_typed_and_never_waits`, `a_missing_or_recovering_credential_is_not_a_sign_in_request`, `only_failures_that_need_a_human_request_sign_in`, `missing_auth_file_reports_sign_in_required_through_the_source` |

## Scope

**In:** Interactive helpers emitting OIDC device codes; streaming stdout to
the browser; per-plan helpers shared by identical command and TTL; credential
status in the models API; auth panel and error-banner sign-in; one automatic
refresh after a rejected credential; a fixed run deadline; connectivity-aware
failure messages.

**Out:** OAuth refresh tokens; storing credentials to disk; a configurable
run deadline; refreshing a credential automatically on TTL expiry (the next
request starts an ordinary run instead).

## Allium Spec

Behavioral specification: `specs/credential-helper/credential-helper.allium`

Defines one `CredentialHelper` instance's lifecycle (idle → running → valid /
failed) with the `origin` of each run, the rejection rules
(`RejectedCredentialRefreshes`, `RefreshedCredentialRejected`,
`StaleRejectionKeepsNewer`), `HelperRunDeadlineElapsed`,
`HelperFailureReportsConnectivity`, and invariants (one run per helper
instance, no credential when failed).

Design rationale: ADR-367.
