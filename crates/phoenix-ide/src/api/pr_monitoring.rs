use super::types::{
    PrAutoFixContextResponse, PrCheckDetail, PrCheckLogSnippet, PrCheckLogSource, PrCheckState,
    PrCheckSummary, PrDisplayState, PrFeedbackCoverage, PrFeedbackCoverageHealth,
    PrFeedbackCoverageStatus, PrFeedbackCoverageSurface, PrFeedbackFreshness, PrFeedbackItem,
    PrFeedbackSource, PrFeedbackStatus, PrFeedbackSummary, PrIdentity, PrRefreshMetadata,
    PrRefreshState, PrStatusResponse, PrUnavailableReason,
};
use crate::db::{
    WorkScopePrAssociation, WorkScopePrFeedbackBaseline, WorkScopePrFeedbackBaselineInput,
    WorkScopePrObservation,
};
use crate::git_ops::run_git;
use phoenix_time::{Duration, Instant};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const ARTIFACT_VERSION: u32 = 1;
const LOG_SNIPPET_LIMIT: usize = 16 * 1024;

#[derive(Debug)]
pub(crate) enum PrMonitorError {
    BadRequest(String),
    BadRequestWithObservations {
        message: String,
        observations: Vec<WorkScopePrObservation>,
    },
    Internal(String),
}

impl std::fmt::Display for PrMonitorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(message)
            | Self::BadRequestWithObservations { message, .. }
            | Self::Internal(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for PrMonitorError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GhFailureKind {
    GhMissing,
    NotAuthenticated,
    CommandFailed,
}

impl GhFailureKind {
    fn unavailable_reason(&self) -> PrUnavailableReason {
        match self {
            Self::GhMissing => PrUnavailableReason::GhMissing,
            Self::NotAuthenticated => PrUnavailableReason::NotAuthenticated,
            Self::CommandFailed => PrUnavailableReason::CommandFailed,
        }
    }

    fn coverage_status(&self) -> PrFeedbackCoverageStatus {
        match self {
            Self::NotAuthenticated => PrFeedbackCoverageStatus::AuthFailed,
            Self::GhMissing | Self::CommandFailed => PrFeedbackCoverageStatus::Unavailable,
        }
    }
}

#[derive(Debug, Clone)]
struct GhFailure {
    kind: GhFailureKind,
    message: String,
}

trait GhClient {
    fn pr_list_for_head(&self, branch: &str) -> Result<Vec<GhPrListItem>, GhFailure>;
    fn pr_list_for_head_in_repo(
        &self,
        repository_identity: &str,
        branch: &str,
    ) -> Result<Vec<GhPrListItem>, GhFailure>;
    fn pr_view(&self, target: &GhPrTarget) -> Result<GhPrListItem, GhFailure>;
    fn pr_checks(&self, target: &GhPrTarget) -> Result<Vec<GhPrCheck>, GhFailure>;
    fn repo_view(&self) -> Result<GhRepoView, GhFailure>;
    fn issue_comments(
        &self,
        repo: &GhRepoView,
        number: u64,
    ) -> Result<Vec<GhIssueComment>, GhFailure>;
    fn review_comments(
        &self,
        repo: &GhRepoView,
        number: u64,
    ) -> Result<Vec<GhReviewComment>, GhFailure>;
    fn review_summaries(
        &self,
        repo: &GhRepoView,
        number: u64,
    ) -> Result<Vec<GhReviewSummary>, GhFailure>;
    fn review_threads(
        &self,
        repo: &GhRepoView,
        number: u64,
    ) -> Result<Vec<GhReviewThread>, GhFailure>;
    fn reaction_status(
        &self,
        repo: &GhRepoView,
        number: u64,
    ) -> Result<PrFeedbackStatus, GhFailure>;
    fn failed_log_snippet(
        &self,
        target: &GhPrTarget,
        check: &GhPrCheck,
    ) -> Result<Option<PrCheckLogSnippet>, GhFailure>;
}

struct ShellGhClient<'a> {
    cwd: &'a Path,
    deadline: Option<Instant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GhPrTarget {
    repo_owner: String,
    repo_name: String,
    pr_number: u64,
}

impl GhPrTarget {
    fn repo_arg(&self) -> String {
        format!("{}/{}", self.repo_owner, self.repo_name)
    }
}

impl<'a> ShellGhClient<'a> {
    fn new(cwd: &'a Path) -> Self {
        Self {
            cwd,
            deadline: None,
        }
    }

    fn run_json<T: for<'de> Deserialize<'de>>(
        &self,
        args: &[&str],
        label: &str,
    ) -> Result<T, GhFailure> {
        let raw = run_gh_with_deadline(self.cwd, args, self.deadline)?;
        serde_json::from_str(&raw).map_err(|e| GhFailure {
            kind: GhFailureKind::CommandFailed,
            message: format!("failed to parse {label}: {e}"),
        })
    }

    fn run_json_owned<T: for<'de> Deserialize<'de>>(
        &self,
        args: &[String],
        label: &str,
    ) -> Result<T, GhFailure> {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run_json(&refs, label)
    }

    fn graphql_args(repo: &GhRepoView, number: u64, query: &str) -> Vec<String> {
        vec![
            "api".to_string(),
            "graphql".to_string(),
            "-f".to_string(),
            format!("query={query}"),
            "-F".to_string(),
            format!("owner={}", repo.owner.login),
            "-F".to_string(),
            format!("name={}", repo.name),
            "-F".to_string(),
            format!("number={number}"),
        ]
    }
    fn rest_paginated_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        label: &str,
    ) -> Result<Vec<T>, GhFailure> {
        let mut all = Vec::new();
        let mut page = 1u32;
        loop {
            let page_arg = page.to_string();
            let mut items: Vec<T> = self.run_json(
                &[
                    "api",
                    path,
                    "--paginate",
                    "-H",
                    "Accept: application/vnd.github+json",
                    "-f",
                    "per_page=100",
                    "-f",
                    &format!("page={page_arg}"),
                ],
                label,
            )?;
            if items.is_empty() {
                break;
            }
            let count = items.len();
            all.append(&mut items);
            if count < 100 {
                break;
            }
            page = page.saturating_add(1);
        }
        Ok(all)
    }
}

impl GhClient for ShellGhClient<'_> {
    fn pr_list_for_head(&self, branch: &str) -> Result<Vec<GhPrListItem>, GhFailure> {
        self.run_json(
            &[
                "pr",
                "list",
                "--head",
                branch,
                "--state",
                "all",
                "--limit",
                "20",
                "--json",
                "number,title,url,state,isDraft,baseRefName,headRefName,updatedAt",
            ],
            "PR list",
        )
    }

    fn pr_list_for_head_in_repo(
        &self,
        repository_identity: &str,
        branch: &str,
    ) -> Result<Vec<GhPrListItem>, GhFailure> {
        self.run_json(
            &[
                "pr",
                "list",
                "--repo",
                repository_identity,
                "--head",
                branch,
                "--state",
                "all",
                "--limit",
                "20",
                "--json",
                "number,title,url,state,isDraft,baseRefName,headRefName,updatedAt",
            ],
            "repository-qualified PR list",
        )
    }

    fn pr_view(&self, target: &GhPrTarget) -> Result<GhPrListItem, GhFailure> {
        let number = target.pr_number.to_string();
        let repo = target.repo_arg();
        self.run_json(
            &[
                "pr",
                "view",
                &number,
                "--repo",
                &repo,
                "--json",
                "number,title,url,state,isDraft,baseRefName,headRefName,updatedAt",
            ],
            "PR view",
        )
    }

    fn pr_checks(&self, target: &GhPrTarget) -> Result<Vec<GhPrCheck>, GhFailure> {
        let number = target.pr_number.to_string();
        let repo = target.repo_arg();
        let out = run_gh_raw_with_deadline(
            self.cwd,
            &[
                "pr",
                "checks",
                &number,
                "--repo",
                &repo,
                "--json",
                "name,state,bucket,link,description,workflow,startedAt,completedAt",
                "--watch=false",
            ],
            self.deadline,
        )?;
        if out.stdout.trim().is_empty() {
            return Err(GhFailure {
                kind: GhFailureKind::CommandFailed,
                message: format!("gh pr checks produced no output: {}", out.stderr),
            });
        }
        serde_json::from_str(&out.stdout).map_err(|e| GhFailure {
            kind: GhFailureKind::CommandFailed,
            message: format!("failed to parse PR checks: {e}"),
        })
    }

    fn repo_view(&self) -> Result<GhRepoView, GhFailure> {
        self.run_json(&["repo", "view", "--json", "owner,name"], "repo view")
    }

    fn issue_comments(
        &self,
        repo: &GhRepoView,
        number: u64,
    ) -> Result<Vec<GhIssueComment>, GhFailure> {
        self.rest_paginated_json(
            &format!(
                "repos/{}/{}/issues/{number}/comments",
                repo.owner.login, repo.name
            ),
            "issue comments",
        )
    }

    fn review_comments(
        &self,
        repo: &GhRepoView,
        number: u64,
    ) -> Result<Vec<GhReviewComment>, GhFailure> {
        self.rest_paginated_json(
            &format!(
                "repos/{}/{}/pulls/{number}/comments",
                repo.owner.login, repo.name
            ),
            "review comments",
        )
    }

    fn review_summaries(
        &self,
        repo: &GhRepoView,
        number: u64,
    ) -> Result<Vec<GhReviewSummary>, GhFailure> {
        self.rest_paginated_json(
            &format!(
                "repos/{}/{}/pulls/{number}/reviews",
                repo.owner.login, repo.name
            ),
            "review summaries",
        )
    }

    fn review_threads(
        &self,
        repo: &GhRepoView,
        number: u64,
    ) -> Result<Vec<GhReviewThread>, GhFailure> {
        let mut threads = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let query = r"query($owner:String!, $name:String!, $number:Int!, $after:String) {
              repository(owner:$owner, name:$name) {
                pullRequest(number:$number) {
                  reviewThreads(first:100, after:$after) {
                    pageInfo { hasNextPage endCursor }
                    nodes { id isResolved path comments(first:100) { nodes { id body url createdAt author { login } } } }
                  }
                }
              }
            }";
            let mut args = Self::graphql_args(repo, number, query);
            if let Some(cursor) = &after {
                args.push("-F".to_string());
                args.push(format!("after={cursor}"));
            }
            let parsed: serde_json::Value = self.run_json_owned(&args, "review threads")?;
            if let Some(nodes) = parsed.pointer("/data/repository/pullRequest/reviewThreads/nodes")
            {
                let page: Vec<GhReviewThread> =
                    serde_json::from_value(nodes.clone()).map_err(|e| GhFailure {
                        kind: GhFailureKind::CommandFailed,
                        message: format!("failed to parse review thread page: {e}"),
                    })?;
                threads.extend(page);
            }
            let Some(cursor) =
                next_page_cursor(&parsed, "/data/repository/pullRequest/reviewThreads")
            else {
                break;
            };
            after = Some(cursor);
        }
        Ok(threads)
    }

    fn reaction_status(
        &self,
        repo: &GhRepoView,
        number: u64,
    ) -> Result<PrFeedbackStatus, GhFailure> {
        let query = r"query($owner:String!, $name:String!, $number:Int!) {
            repository(owner:$owner, name:$name) {
                pullRequest(number:$number) {
                    reactionGroups { content reactors { totalCount } }
                }
            }
        }";
        let args = vec![
            "api".to_string(),
            "graphql".to_string(),
            "-f".to_string(),
            format!("query={query}"),
            "-F".to_string(),
            format!("owner={}", repo.owner.login),
            "-F".to_string(),
            format!("name={}", repo.name),
            "-F".to_string(),
            format!("number={number}"),
        ];
        let parsed: GhRootReactionResponse =
            serde_json::from_value(self.run_json_owned(&args, "root pull request reactions")?)
                .map_err(|e| GhFailure {
                    kind: GhFailureKind::CommandFailed,
                    message: format!("failed to parse root pull request reactions: {e}"),
                })?;
        let groups = parsed
            .data
            .and_then(|data| data.repository)
            .and_then(|repository| repository.pull_request)
            .map(|pull_request| pull_request.reaction_groups)
            .unwrap_or_default();
        Ok(status_from_reaction_groups(&groups))
    }

    fn failed_log_snippet(
        &self,
        target: &GhPrTarget,
        check: &GhPrCheck,
    ) -> Result<Option<PrCheckLogSnippet>, GhFailure> {
        if classify_check(check) != CheckBucket::Failing {
            return Ok(None);
        }
        let Some(url) = check.link.clone() else {
            return Ok(None);
        };
        let check_name = check
            .name
            .clone()
            .unwrap_or_else(|| "unnamed check".to_string());

        // Only GitHub Actions job URLs expose extractable failed-step logs.
        let Some((run_id, job_id)) = parse_actions_job_url(&url) else {
            return Ok(Some(url_only_snippet(
                check_name,
                url,
                "This check is not a GitHub Actions job, so Phoenix cannot extract its logs. Open the URL for full logs.",
            )));
        };

        // Per-job budget: bound each fetch independently of the client deadline
        // so one slow log download cannot starve the others.
        let job_deadline =
            earliest_deadline(self.deadline, Instant::now() + LOG_FETCH_PER_JOB_TIMEOUT);
        // A single check's log fetch failing (timeout, empty, non-zero exit)
        // must not fail the whole capture — fall back to the URL. But always
        // record *why* at debug, so a logless bundle is diagnosable (bad job id,
        // permissions, expired logs) rather than silently indistinguishable from
        // an intentional URL-only provider.
        let repo = target.repo_arg();
        match run_gh_raw_with_deadline(
            self.cwd,
            &[
                "run",
                "view",
                &run_id,
                "--repo",
                &repo,
                "--job",
                &job_id,
                "--log-failed",
            ],
            Some(job_deadline),
        ) {
            Ok(out) if out.status.success() && !out.stdout.trim().is_empty() => {
                Ok(Some(tail_log_snippet(check_name, url, &out.stdout)))
            }
            Ok(out) => {
                tracing::debug!(
                    check = %check_name,
                    code = out.status.code(),
                    stderr = %out.stderr,
                    "gh run view --log-failed produced no usable output"
                );
                Ok(Some(url_only_snippet(check_name, url, GH_LOG_FALLBACK_MSG)))
            }
            Err(e) => {
                tracing::debug!(check = %check_name, error = %e.message, "gh run view --log-failed failed");
                Ok(Some(url_only_snippet(check_name, url, GH_LOG_FALLBACK_MSG)))
            }
        }
    }
}

const GH_LOG_FALLBACK_MSG: &str = "Phoenix could not extract logs for this failing check (gh returned no failed-step output). Open the URL for full logs.";

/// Per-failing-check budget for `gh run view --log-failed`. Backstopped by the
/// hard per-command cap in [`run_gh_raw_with_deadline`].
const LOG_FETCH_PER_JOB_TIMEOUT: Duration = Duration::from_secs(6);

/// Cap on how many failing checks we fetch logs for in a single capture, so a
/// fully-red matrix cannot multiply the per-job budget without bound. Failing
/// checks beyond the cap are logged and skipped (no silent truncation).
const MAX_LOG_SNIPPET_FETCHES: usize = 6;

fn earliest_deadline(client: Option<Instant>, job: Instant) -> Instant {
    match client {
        Some(client) if client < job => client,
        _ => job,
    }
}

/// Parse a GitHub Actions job URL into `(run_id, job_id)`. Accepts the shapes
/// GitHub uses for job links — `.../actions/runs/<run>/job/<job>` and the
/// documented `.../runs/<run>/jobs/<job>` (both `job`/`jobs`, with or without
/// the `/actions` prefix). Returns `None` for any other URL (a non-Actions
/// check provider).
fn parse_actions_job_url(url: &str) -> Option<(String, String)> {
    let after_runs = url
        .split_once("/actions/runs/")
        .or_else(|| url.split_once("/runs/"))
        .map(|(_, rest)| rest)?;
    let mut segments = after_runs.split('/');
    let run_id = segments.next()?;
    if !matches!(segments.next()?, "job" | "jobs") {
        return None;
    }
    let job_id = segments
        .next()?
        .split(['?', '#'])
        .next()
        .unwrap_or_default();
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if all_digits(run_id) && all_digits(job_id) {
        Some((run_id.to_string(), job_id.to_string()))
    } else {
        None
    }
}

fn url_only_snippet(check_name: String, url: String, reason: &str) -> PrCheckLogSnippet {
    PrCheckLogSnippet {
        check_name,
        source: PrCheckLogSource::CheckUrl,
        url: Some(url),
        snippet: reason.to_string(),
        truncated: false,
    }
}

/// Keep the tail of a captured log — CI failures surface at the end — bounded to
/// [`LOG_SNIPPET_LIMIT`] on a UTF-8 char boundary.
fn tail_log_snippet(check_name: String, url: String, log: &str) -> PrCheckLogSnippet {
    let trimmed = log.trim();
    let (snippet, truncated) = if trimmed.len() > LOG_SNIPPET_LIMIT {
        let mut start = trimmed.len() - LOG_SNIPPET_LIMIT;
        while start < trimmed.len() && !trimmed.is_char_boundary(start) {
            start += 1;
        }
        (trimmed.get(start..).unwrap_or_default().to_string(), true)
    } else {
        (trimmed.to_string(), false)
    };
    PrCheckLogSnippet {
        check_name,
        source: PrCheckLogSource::GhActionsLog,
        url: Some(url),
        snippet,
        truncated,
    }
}

pub(crate) struct PrStatusRefresh {
    pub response: PrStatusResponse,
    pub observations: Vec<WorkScopePrObservation>,
}

pub(crate) fn get_pr_status_for_branch(cwd: &Path, branch_name: &str) -> PrStatusRefresh {
    if run_git(cwd, &["rev-parse", "--is-inside-work-tree"]).is_err() {
        return PrStatusRefresh {
            response: PrStatusResponse::unavailable(PrUnavailableReason::NotGitRepo),
            observations: Vec::new(),
        };
    }
    get_pr_status_with_client(&ShellGhClient::new(cwd), branch_name)
}
pub(crate) fn get_pr_status_for_repo_branch(
    cwd: &Path,
    repository_identity: &str,
    branch_name: &str,
) -> PrStatusRefresh {
    get_pr_status_for_repo_branch_with_client(
        &ShellGhClient::new(cwd),
        repository_identity,
        branch_name,
    )
}

fn get_pr_status_for_repo_branch_with_client(
    client: &dyn GhClient,
    repository_identity: &str,
    branch_name: &str,
) -> PrStatusRefresh {
    let attempted_at = phoenix_time::utc_now().to_rfc3339();
    let prs = match client.pr_list_for_head_in_repo(repository_identity, branch_name) {
        Ok(prs) => prs,
        Err(error) => {
            return PrStatusRefresh {
                response: unavailable_at(error.kind.unavailable_reason(), attempted_at),
                observations: Vec::new(),
            };
        }
    };
    let requested_repo = GhRepoView {
        owner: GhRepoOwner {
            login: repository_identity
                .split_once('/')
                .map_or("", |(owner, _)| owner)
                .to_string(),
        },
        name: repository_identity
            .split_once('/')
            .map_or("", |(_, repo)| repo)
            .to_string(),
    };
    let canonical_repo = client.repo_view().unwrap_or(requested_repo);
    status_refresh_from_prs(client, prs, &canonical_repo, attempted_at)
}

pub(crate) fn get_pr_status_for_pr(
    cwd: &Path,
    repo_owner: &str,
    repo_name: &str,
    pr_number: u64,
) -> PrStatusRefresh {
    if run_git(cwd, &["rev-parse", "--is-inside-work-tree"]).is_err() {
        return PrStatusRefresh {
            response: PrStatusResponse::unavailable(PrUnavailableReason::NotGitRepo),
            observations: Vec::new(),
        };
    }
    get_pr_status_for_target_with_client(
        &ShellGhClient::new(cwd),
        &GhPrTarget {
            repo_owner: repo_owner.to_string(),
            repo_name: repo_name.to_string(),
            pr_number,
        },
    )
}

fn get_pr_status_for_target_with_client(
    client: &dyn GhClient,
    target: &GhPrTarget,
) -> PrStatusRefresh {
    let attempted_at = phoenix_time::utc_now().to_rfc3339();
    let pr = match client.pr_view(target) {
        Ok(pr) => pr,
        Err(e) => {
            tracing::debug!(repo = %target.repo_arg(), pr = target.pr_number, error = %e.message, "gh pr view failed");
            return PrStatusRefresh {
                response: unavailable_at(e.kind.unavailable_reason(), attempted_at),
                observations: Vec::new(),
            };
        }
    };
    let display_state = normalize_pr_display_state(&pr.state, pr.is_draft);
    let checks = if matches!(display_state, PrDisplayState::Open) {
        match client.pr_checks(target) {
            Ok(checks) => capture_checks(&checks, capture_log_snippets(client, target, &checks)),
            Err(e) => {
                tracing::debug!(pr = target.pr_number, error = %e.message, "gh pr checks could not run");
                unknown_checks()
            }
        }
    } else {
        unknown_checks()
    };
    let observations = vec![WorkScopePrObservation {
        repo_owner: target.repo_owner.clone(),
        repo_name: target.repo_name.clone(),
        pr_number: pr.number,
        title: pr.title.clone(),
        url: pr.url.clone(),
        state: pr.state.clone(),
        draft: pr.is_draft,
        display_state,
        base: pr.base_ref_name.clone(),
        head: pr.head_ref_name.clone(),
        github_updated_at: pr.updated_at.clone(),
    }];
    PrStatusRefresh {
        response: fresh_response(gh_pr_to_identity(&pr), checks, attempted_at),
        observations,
    }
}

fn status_refresh_from_prs(
    client: &dyn GhClient,
    prs: Vec<GhPrListItem>,
    repo: &GhRepoView,
    attempted_at: String,
) -> PrStatusRefresh {
    let Some(pr) = choose_pr(prs.clone()) else {
        return PrStatusRefresh {
            response: not_found_at(attempted_at),
            observations: Vec::new(),
        };
    };
    let display_state = normalize_pr_display_state(&pr.state, pr.is_draft);
    let checks = if matches!(display_state, PrDisplayState::Open) {
        match client.pr_checks(&gh_pr_target(repo, pr.number)) {
            Ok(checks) => capture_checks(&checks, Vec::new()),
            Err(error) => {
                tracing::debug!(pr = pr.number, error = %error.message, "gh pr checks could not run");
                unknown_checks()
            }
        }
    } else {
        unknown_checks()
    };
    let observations = prs
        .into_iter()
        .map(|pr| gh_pr_to_observation(repo, pr))
        .collect();
    PrStatusRefresh {
        response: fresh_response(gh_pr_to_identity(&pr), checks, attempted_at),
        observations,
    }
}

fn get_pr_status_with_client(client: &dyn GhClient, branch_name: &str) -> PrStatusRefresh {
    let attempted_at = phoenix_time::utc_now().to_rfc3339();
    let prs = match client.pr_list_for_head(branch_name) {
        Ok(prs) => prs,
        Err(e) => {
            tracing::debug!(branch = %branch_name, error = %e.message, "gh pr list failed");
            return PrStatusRefresh {
                response: unavailable_at(e.kind.unavailable_reason(), attempted_at),
                observations: Vec::new(),
            };
        }
    };

    let Some(pr) = choose_pr(prs.clone()) else {
        return PrStatusRefresh {
            response: not_found_at(attempted_at),
            observations: Vec::new(),
        };
    };
    let repo = client.repo_view();
    let display_state = normalize_pr_display_state(&pr.state, pr.is_draft);
    let checks = if matches!(display_state, PrDisplayState::Open) {
        let checks_result = match repo.as_ref() {
            Ok(repo) => client.pr_checks(&gh_pr_target(repo, pr.number)),
            Err(error) => Err((*error).clone()),
        };
        match checks_result {
            Ok(checks) => capture_checks(&checks, Vec::new()),
            Err(e) => {
                tracing::debug!(pr = pr.number, error = %e.message, "gh pr checks could not run");
                unknown_checks()
            }
        }
    } else {
        unknown_checks()
    };

    let observations: Vec<_> = match repo {
        Ok(repo) => prs
            .iter()
            .cloned()
            .map(|pr| gh_pr_to_observation(&repo, pr))
            .collect(),
        Err(e) => {
            tracing::debug!(branch = %branch_name, error = %e.message, "gh repo view failed; PR status will not persist observations");
            Vec::new()
        }
    };
    let pr_identity = gh_pr_to_identity(&pr);
    PrStatusRefresh {
        response: fresh_response(pr_identity, checks, attempted_at),
        observations,
    }
}

#[derive(Debug)]
pub(crate) struct PrAutoFixCapture {
    pub response: PrAutoFixContextResponse,
    pub observations: Vec<WorkScopePrObservation>,
    pub baseline: WorkScopePrFeedbackBaselineInput,
    pub feedback_status: Option<PrFeedbackStatus>,
}

pub(crate) fn fetch_pr_feedback_for_pr(
    worktree: &Path,
    repo_owner: &str,
    repo_name: &str,
    pr_number: u64,
) -> Result<PrFeedbackSummary, PrMonitorError> {
    if !worktree.is_dir() || run_git(worktree, &["rev-parse", "--is-inside-work-tree"]).is_err() {
        return Err(PrMonitorError::BadRequest(
            "Conversation worktree is not a git repository".to_string(),
        ));
    }
    Ok(fetch_pr_feedback(
        &ShellGhClient::new(worktree),
        &GhPrTarget {
            repo_owner: repo_owner.to_string(),
            repo_name: repo_name.to_string(),
            pr_number,
        },
    ))
}

pub(crate) fn fetch_pr_feedback_status_for_pr(
    worktree: &Path,
    repo_owner: &str,
    repo_name: &str,
    pr_number: u64,
) -> Result<PrFeedbackStatus, PrMonitorError> {
    if !worktree.is_dir() || run_git(worktree, &["rev-parse", "--is-inside-work-tree"]).is_err() {
        return Err(PrMonitorError::BadRequest(
            "Conversation worktree is not a git repository".to_string(),
        ));
    }
    let client = ShellGhClient::new(worktree);
    let repo = GhRepoView {
        owner: GhRepoOwner {
            login: repo_owner.to_string(),
        },
        name: repo_name.to_string(),
    };
    client
        .reaction_status(&repo, pr_number)
        .map_err(|e| PrMonitorError::BadRequest(e.message))
}

pub(crate) fn capture_pr_auto_fix_context_for_pr(
    worktree: &Path,
    repo_owner: &str,
    repo_name: &str,
    pr_number: u64,
    llm_language: phoenix_core::llm_language::LlmLanguage,
) -> Result<PrAutoFixCapture, PrMonitorError> {
    let worktree = canonical_pr_context_worktree(worktree).map_err(|_| {
        PrMonitorError::BadRequest("Conversation worktree is not a git repository".to_string())
    })?;
    if !worktree.is_dir() || run_git(&worktree, &["rev-parse", "--is-inside-work-tree"]).is_err() {
        return Err(PrMonitorError::BadRequest(
            "Conversation worktree is not a git repository".to_string(),
        ));
    }
    let client = ShellGhClient::new(&worktree);
    let repo = GhRepoView {
        owner: GhRepoOwner {
            login: repo_owner.to_string(),
        },
        name: repo_name.to_string(),
    };
    let target = gh_pr_target(&repo, pr_number);
    let pr = client.pr_view(&target).map_err(|e| {
        let reason = e.kind.unavailable_reason();
        PrMonitorError::BadRequest(format!(
            "PR context unavailable: {}",
            unavailable_reason_message(&reason)
        ))
    })?;
    let observation = Some(gh_pr_to_observation(&repo, pr.clone()));
    let CapturedPrAutoFixContext {
        response,
        baseline,
        feedback_status,
    } = match capture_pr_auto_fix_context_for_pr_item(&worktree, &target, pr, &client, llm_language)
    {
        Ok(captured) => captured,
        Err(PrMonitorError::BadRequest(message)) => {
            if let Some(observation) = observation {
                return Err(PrMonitorError::BadRequestWithObservations {
                    message,
                    observations: vec![observation],
                });
            }
            return Err(PrMonitorError::BadRequest(message));
        }
        Err(err) => return Err(err),
    };
    Ok(PrAutoFixCapture {
        response,
        observations: observation.into_iter().collect(),
        baseline,
        feedback_status,
    })
}

#[cfg(test)]
fn capture_pr_auto_fix_context_for_branch_with_client(
    worktree: &Path,
    branch_name: &str,
    client: &dyn GhClient,
    llm_language: phoenix_core::llm_language::LlmLanguage,
) -> Result<PrAutoFixCapture, PrMonitorError> {
    let prs = client.pr_list_for_head(branch_name).map_err(|e| {
        let reason = e.kind.unavailable_reason();
        tracing::debug!(branch = %branch_name, reason = ?reason, error = %e.message, "failed to capture PR context");
        PrMonitorError::BadRequest(format!(
            "PR context unavailable: {}",
            unavailable_reason_message(&reason)
        ))
    })?;
    let repo = match client.repo_view() {
        Ok(repo) => Some(repo),
        Err(e) => {
            tracing::debug!(branch = %branch_name, error = %e.message, "gh repo view failed; PR auto-fix will not persist observations");
            None
        }
    };
    let observations: Vec<WorkScopePrObservation> = repo
        .as_ref()
        .map(|repo| {
            prs.iter()
                .cloned()
                .map(|pr| gh_pr_to_observation(repo, pr))
                .collect()
        })
        .unwrap_or_default();
    let pr = choose_pr(prs).ok_or_else(|| {
        PrMonitorError::BadRequest("No pull request found for this branch".to_string())
    })?;
    let target = repo.as_ref().map(|repo| gh_pr_target(repo, pr.number));
    let CapturedPrAutoFixContext {
        response,
        baseline,
        feedback_status,
    } = capture_pr_auto_fix_context_for_pr_item(
        worktree,
        target.as_ref().ok_or_else(|| {
            PrMonitorError::BadRequest(
                "PR context unavailable: repository owner/name discovery failed".to_string(),
            )
        })?,
        pr,
        client,
        llm_language,
    )
    .map_err(|err| {
        if let PrMonitorError::BadRequest(message) = err {
            if !observations.is_empty() {
                return PrMonitorError::BadRequestWithObservations {
                    message,
                    observations: observations.clone(),
                };
            }
            return PrMonitorError::BadRequest(message);
        }
        err
    })?;
    Ok(PrAutoFixCapture {
        response,
        observations,
        baseline,
        feedback_status,
    })
}

struct CapturedPrAutoFixContext {
    response: PrAutoFixContextResponse,
    baseline: WorkScopePrFeedbackBaselineInput,
    feedback_status: Option<PrFeedbackStatus>,
}

fn valid_pr_repository_identity(target: &GhPrTarget) -> bool {
    fn valid_component(value: &str) -> bool {
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            && value != "."
            && value != ".."
    }

    valid_component(&target.repo_owner)
        && valid_component(&target.repo_name)
        && target.pr_number > 0
}

fn capture_pr_auto_fix_context_for_pr_item(
    worktree: &Path,
    target: &GhPrTarget,
    pr: GhPrListItem,
    client: &dyn GhClient,
    llm_language: phoenix_core::llm_language::LlmLanguage,
) -> Result<CapturedPrAutoFixContext, PrMonitorError> {
    if !valid_pr_repository_identity(target) {
        return Err(PrMonitorError::BadRequest(
            "PR context unavailable: repository identity is missing or invalid".to_string(),
        ));
    }
    let display_state = normalize_pr_display_state(&pr.state, pr.is_draft);
    if display_state != PrDisplayState::Open {
        return Err(PrMonitorError::BadRequest(
            "Auto-fix is only available for open, non-draft PRs".to_string(),
        ));
    }
    let pr_updated_at = pr.updated_at.clone();

    let raw_checks = match client.pr_checks(target) {
        Ok(checks) => checks,
        Err(e) => {
            tracing::debug!(pr = pr.number, error = %e.message, "failed to capture PR checks for context");
            Vec::new()
        }
    };
    let snippets = capture_log_snippets(client, target, &raw_checks);
    let checks = capture_checks(&raw_checks, snippets);
    let feedback = fetch_pr_feedback(client, target);
    let feedback_status = feedback.feedback_status;
    let actionable_items: Vec<_> = feedback
        .items
        .into_iter()
        .filter(is_actionable_feedback)
        .collect();
    let actionable_total = u32::try_from(actionable_items.len()).unwrap_or(u32::MAX);
    let fetched_at = phoenix_time::utc_now().to_rfc3339();
    let artifact = PrAutoFixContextArtifact {
        manifest_version: ARTIFACT_VERSION,
        fetched_at: fetched_at.clone(),
        repo_owner: target.repo_owner.clone(),
        repo_name: target.repo_name.clone(),
        pr: PrArtifactMetadata {
            number: pr.number,
            title: pr.title,
            url: pr.url,
            state: pr.state,
            draft: pr.is_draft,
            base: pr.base_ref_name,
            head: pr.head_ref_name,
            updated_at: pr_updated_at.clone(),
        },
        checks: PrArtifactChecks {
            state: checks.state,
            summary: checks.summary,
            details: checks.details,
            log_snippets: checks.log_snippets,
        },
        feedback: PrFeedbackSummary {
            total: actionable_total,
            unresolved: actionable_total,
            feedback_status,
            items: actionable_items,
            coverage: feedback.coverage,
        },
    };

    let safe_ts = fetched_at.replace([':', '.'], "-");
    let repo_slug = pr_context_repo_slug(&target.repo_owner, &target.repo_name);
    let rel_path = format!(
        ".phoenix/pr-context/pr-{repo_slug}-{}-{safe_ts}.json",
        artifact.pr.number
    );
    ensure_pr_context_destination_safe(worktree, &rel_path)?;
    let body = serde_json::to_string_pretty(&artifact)
        .map_err(|e| PrMonitorError::Internal(format!("Failed to encode PR context: {e}")))?;
    create_pr_context_artifact_secure(worktree, &rel_path, body.as_bytes())?;

    let message = phoenix_core::llm_language::pr_auto_fix_instruction(llm_language, &rel_path);
    let baseline = artifact.baseline();
    Ok(CapturedPrAutoFixContext {
        response: PrAutoFixContextResponse {
            artifact_path: rel_path,
            pr_number: artifact.pr.number,
            repo_owner: target.repo_owner.clone(),
            repo_name: target.repo_name.clone(),
            message,
        },
        baseline,
        feedback_status,
    })
}

#[cfg(test)]
mod pr_context_repo_slug_tests {
    use super::pr_context_repo_slug;

    #[test]
    fn slugifies_repository_identity_for_filenames() {
        assert!(pr_context_repo_slug("Scott.Opell", "phoenix_ide")
            .starts_with("scott-opell--phoenix-ide-"));
        assert!(pr_context_repo_slug("", "Repo").starts_with("repo-"));
        assert!(pr_context_repo_slug("", "").starts_with("unknown-repo-"));
        assert_ne!(
            pr_context_repo_slug("a.b", "repo"),
            pr_context_repo_slug("a-b", "repo")
        );
    }
}

use std::hash::{Hash, Hasher};

fn pr_context_repo_slug(repo_owner: &str, repo_name: &str) -> String {
    fn sanitize(part: &str) -> String {
        let mut out = String::with_capacity(part.len());
        let mut last_was_sep = false;
        for ch in part.chars() {
            let safe = if ch.is_ascii_alphanumeric() {
                last_was_sep = false;
                Some(ch.to_ascii_lowercase())
            } else if !last_was_sep {
                last_was_sep = true;
                Some('-')
            } else {
                None
            };
            if let Some(ch) = safe {
                out.push(ch);
            }
        }
        out.trim_matches('-').to_string()
    }

    let owner = sanitize(repo_owner);
    let name = sanitize(repo_name);
    let readable = match (owner.is_empty(), name.is_empty()) {
        (false, false) => format!("{owner}--{name}"),
        (false, true) => owner,
        (true, false) => name,
        (true, true) => "unknown-repo".to_string(),
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    repo_owner.to_ascii_lowercase().hash(&mut hasher);
    "/".hash(&mut hasher);
    repo_name.to_ascii_lowercase().hash(&mut hasher);
    format!("{readable}-{:016x}", hasher.finish())
}

fn canonical_pr_context_worktree(worktree: &Path) -> Result<std::path::PathBuf, PrMonitorError> {
    let canonical = std::fs::canonicalize(worktree).map_err(|error| {
        PrMonitorError::BadRequest(format!("Conversation worktree cannot be resolved: {error}"))
    })?;
    let inside = run_git(&canonical, &["rev-parse", "--is-inside-work-tree"]).map_err(|_| {
        PrMonitorError::BadRequest("Conversation worktree is not a git repository".to_string())
    })?;
    if inside != "true" {
        return Err(PrMonitorError::BadRequest(
            "Conversation worktree is not inside a git worktree".to_string(),
        ));
    }
    Ok(canonical)
}

#[cfg(unix)]
fn create_pr_context_artifact_secure(
    worktree: &Path,
    relative_path: &str,
    body: &[u8],
) -> Result<(), PrMonitorError> {
    create_pr_context_artifact_with_hook(worktree, relative_path, body, |_, _| {})
}

#[cfg(unix)]
fn open_pr_context_directory(
    worktree: &Path,
    relative_path: &str,
    components: &[&std::ffi::OsStr],
) -> Result<std::fs::File, PrMonitorError> {
    use nix::fcntl::{open, openat, OFlag};
    use nix::sys::stat::{mkdirat, Mode};
    use std::fs::File;

    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut directory = File::from(open(worktree, flags, Mode::empty()).map_err(|error| {
        pr_context_path_error(
            relative_path,
            &format!("cannot open worktree directory: {error}"),
        )
    })?);
    for component in &components[..2] {
        match mkdirat(&directory, *component, Mode::S_IRWXU) {
            Ok(()) | Err(nix::errno::Errno::EEXIST) => {}
            Err(error) => {
                return Err(pr_context_path_error(
                    relative_path,
                    &format!("cannot create context directory: {error}"),
                ))
            }
        }
        directory = File::from(
            openat(&directory, *component, flags, Mode::empty()).map_err(|error| {
                pr_context_path_error(
                    relative_path,
                    &format!("context directory is not a real directory: {error}"),
                )
            })?,
        );
    }
    Ok(directory)
}

#[cfg(unix)]
fn create_pr_context_artifact_with_hook(
    worktree: &Path,
    relative_path: &str,
    body: &[u8],
    before_link: impl FnOnce(&Path, &str),
) -> Result<(), PrMonitorError> {
    use nix::fcntl::{openat, AtFlags, OFlag};
    use nix::sys::stat::{fstatat, Mode};
    use nix::unistd::{linkat, unlinkat, UnlinkatFlags};
    use std::fs::File;
    use std::io::Write as _;
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    let worktree = canonical_pr_context_worktree(worktree)?;
    ensure_pr_context_destination_safe(&worktree, relative_path)?;
    let components = pr_context_components(&worktree, relative_path)?;
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(
        "{}-temporary-{}-{id}.json",
        components[2].to_string_lossy(),
        std::process::id()
    );
    let temporary_relative = format!(".phoenix/pr-context/{temp_name}");
    ensure_pr_context_destination_safe(&worktree, &temporary_relative)?;
    let directory = open_pr_context_directory(&worktree, relative_path, &components)?;

    let descriptor = openat(
        &directory,
        temp_name.as_str(),
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::S_IRUSR | Mode::S_IWUSR,
    )
    .map_err(|error| {
        pr_context_path_error(
            relative_path,
            &format!("cannot create private temporary artifact: {error}"),
        )
    })?;
    let mut file = File::from(descriptor);
    let metadata = file.metadata().map_err(|error| {
        pr_context_path_error(
            relative_path,
            &format!("cannot inspect temporary artifact: {error}"),
        )
    })?;
    #[allow(clippy::unnecessary_cast)] // dev_t and ino_t differ by platform.
    let matches_file = |name: &std::ffi::OsStr| {
        fstatat(&directory, name, AtFlags::AT_SYMLINK_NOFOLLOW)
            .map(|stat| {
                (stat.st_mode & libc::S_IFMT) == libc::S_IFREG
                    && stat.st_dev as u64 == metadata.dev()
                    && stat.st_ino as u64 == metadata.ino()
            })
            .unwrap_or(false)
    };
    let remove_our_temporary = || {
        if matches_file(std::ffi::OsStr::new(&temp_name)) {
            if let Err(error) = unlinkat(&directory, temp_name.as_str(), UnlinkatFlags::NoRemoveDir)
            {
                tracing::warn!(temporary = %temp_name, error = %error, "could not remove temporary artifact link");
            }
        }
    };
    if let Err(error) = file.write_all(body).and_then(|()| file.sync_all()) {
        remove_our_temporary();
        return Err(pr_context_path_error(
            relative_path,
            &format!("cannot write temporary artifact: {error}"),
        ));
    }
    before_link(&worktree.join(".phoenix/pr-context"), &temp_name);
    if !matches_file(std::ffi::OsStr::new(&temp_name)) {
        return Err(pr_context_path_error(
            relative_path,
            "temporary artifact identity changed; entry retained",
        ));
    }

    if let Err(error) = linkat(
        &directory,
        temp_name.as_str(),
        &directory,
        components[2],
        AtFlags::empty(),
    ) {
        let explanation = if error == nix::errno::Errno::EEXIST {
            "that timestamped destination already exists; it was left unchanged".to_string()
        } else {
            error.to_string()
        };
        remove_our_temporary();
        return Err(pr_context_path_error(
            relative_path,
            &format!("cannot safely publish artifact: {explanation}"),
        ));
    }
    if !matches_file(components[2]) {
        return Err(pr_context_path_error(
            relative_path,
            "published artifact identity changed; entries retained",
        ));
    }
    remove_our_temporary();
    Ok(())
}

#[cfg(not(unix))]
fn create_pr_context_artifact_secure(
    _worktree: &Path,
    relative_path: &str,
    _body: &[u8],
) -> Result<(), PrMonitorError> {
    Err(pr_context_path_error(
        relative_path,
        "safe descriptor-relative no-follow creation is unavailable on this platform",
    ))
}

fn pr_context_path_error(relative_path: &str, reason: &str) -> PrMonitorError {
    PrMonitorError::Internal(format!(
        "Refusing PR context artifact destination `{relative_path}`: {reason}"
    ))
}

fn pr_context_components<'a>(
    worktree: &Path,
    relative_path: &'a str,
) -> Result<[&'a std::ffi::OsStr; 3], PrMonitorError> {
    let relative = Path::new(relative_path);
    let components: Vec<_> = relative.components().collect();
    if components.len() != 3
        || components[0] != std::path::Component::Normal(std::ffi::OsStr::new(".phoenix"))
        || components[1] != std::path::Component::Normal(std::ffi::OsStr::new("pr-context"))
        || !components[2]
            .as_os_str()
            .to_string_lossy()
            .starts_with("pr-")
        || !components[2]
            .as_os_str()
            .to_string_lossy()
            .ends_with(".json")
    {
        return Err(pr_context_path_error(
            relative_path,
            "the path is not an exact PR-context filename",
        ));
    }
    let parts = [
        components[0].as_os_str(),
        components[1].as_os_str(),
        components[2].as_os_str(),
    ];
    if worktree.as_os_str().is_empty() {
        return Err(pr_context_path_error(relative_path, "empty worktree path"));
    }
    Ok(parts)
}

fn ensure_pr_context_destination_safe(
    worktree: &Path,
    relative_path: &str,
) -> Result<(), PrMonitorError> {
    let worktree = canonical_pr_context_worktree(worktree)?;
    let internal_error = |reason: String| {
        PrMonitorError::Internal(format!(
            "Refusing PR context artifact destination `{relative_path}`: {reason}"
        ))
    };
    let components = pr_context_components(&worktree, relative_path)
        .map_err(|_| internal_error("the path is not an exact PR-context filename".into()))?;

    let mut current = worktree.clone();
    for component in &components {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(internal_error(format!(
                    "path component `{}` is a symbolic link",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(internal_error(format!(
                    "cannot inspect `{}`: {error}",
                    current.display()
                )));
            }
        }
    }

    let path_arg = relative_path;
    let tracked = run_git(&worktree, &["ls-files", "--cached", "--", path_arg])
        .map_err(|error| internal_error(format!("cannot verify index state: {error}")))?;
    if !tracked.trim().is_empty() {
        return Err(internal_error("the destination is tracked by Git".into()));
    }
    run_git(&worktree, &["check-ignore", "--quiet", "--", path_arg]).map_err(|error| {
        internal_error(format!(
            "the destination is not already ignored by Git (add an ignore rule outside Phoenix before retrying): {error}"
        ))
    })?;
    Ok(())
}

fn fresh_response(
    pr: PrIdentity,
    checks: CapturedPrChecks,
    attempted_at: String,
) -> PrStatusResponse {
    let refreshed_at = phoenix_time::utc_now().to_rfc3339();
    PrStatusResponse {
        found: true,
        unavailable_reason: None,
        number: Some(pr.number),
        selection: crate::api::types::AssociatedPrStatusEnvelope {
            associated_prs: Vec::new(),
            active_pr: None,
            latest_observed_branch: None,
        },
        title: Some(pr.title.clone()),
        url: Some(pr.url.clone()),
        state: Some(pr.state.clone()),
        draft: Some(pr.draft),
        base: Some(pr.base.clone()),
        head: Some(pr.head.clone()),
        check_state: matches!(pr.display_state, PrDisplayState::Open).then_some(checks.state),
        check_summary: matches!(pr.display_state, PrDisplayState::Open).then_some(checks.summary),
        feedback_summary: None,
        updated_at: pr.updated_at.clone().or_else(|| Some(refreshed_at.clone())),
        display_state: Some(pr.display_state.clone()),
        feedback_status: None,
        feedback_freshness: None,
        feedback_coverage: None,
        work_change: crate::api::types::WorkChangeSummary::Loading,
        pr: Some(pr),
        refresh: PrRefreshMetadata {
            state: PrRefreshState::Fresh,
            reason: None,
            last_attempted_at: attempted_at,
            last_refreshed_at: Some(refreshed_at),
            stale: false,
        },
    }
}

fn not_found_at(attempted_at: String) -> PrStatusResponse {
    PrStatusResponse {
        refresh: PrRefreshMetadata {
            state: PrRefreshState::NotFound,
            reason: None,
            last_attempted_at: attempted_at.clone(),
            last_refreshed_at: Some(attempted_at),
            stale: false,
        },
        ..PrStatusResponse::not_found()
    }
}

fn unavailable_at(reason: PrUnavailableReason, attempted_at: String) -> PrStatusResponse {
    PrStatusResponse {
        refresh: PrRefreshMetadata {
            state: PrRefreshState::Unavailable,
            reason: Some(reason.clone()),
            last_attempted_at: attempted_at,
            last_refreshed_at: None,
            stale: false,
        },
        unavailable_reason: Some(reason),
        ..PrStatusResponse::not_found()
    }
}

pub(crate) fn stale_response(
    pr: WorkScopePrAssociation,
    reason: PrUnavailableReason,
    attempted_at: String,
) -> PrStatusResponse {
    stale_response_with_refresh_state(
        pr,
        PrRefreshState::Unavailable,
        Some(reason.clone()),
        attempted_at,
        Some(reason),
    )
}

pub(crate) fn stale_response_with_refresh_state(
    pr: WorkScopePrAssociation,
    refresh_state: PrRefreshState,
    refresh_reason: Option<PrUnavailableReason>,
    attempted_at: String,
    legacy_unavailable_reason: Option<PrUnavailableReason>,
) -> PrStatusResponse {
    let identity = association_to_identity(&pr);
    PrStatusResponse {
        found: true,
        unavailable_reason: legacy_unavailable_reason,
        number: Some(identity.number),
        selection: crate::api::types::AssociatedPrStatusEnvelope {
            associated_prs: Vec::new(),
            active_pr: None,
            latest_observed_branch: None,
        },
        title: Some(identity.title.clone()),
        url: Some(identity.url.clone()),
        state: Some(identity.state.clone()),
        draft: Some(identity.draft),
        base: Some(identity.base.clone()),
        head: Some(identity.head.clone()),
        check_state: None,
        check_summary: None,
        feedback_summary: None,
        updated_at: identity.updated_at.clone(),
        display_state: Some(identity.display_state.clone()),
        feedback_status: Some(pr.feedback_status),
        feedback_freshness: None,
        feedback_coverage: None,
        work_change: crate::api::types::WorkChangeSummary::Loading,
        pr: Some(identity),
        refresh: PrRefreshMetadata {
            state: refresh_state,
            reason: refresh_reason,
            last_attempted_at: attempted_at,
            last_refreshed_at: Some(pr.last_seen_at),
            stale: true,
        },
    }
}

#[cfg(test)]
pub(crate) fn stale_primary_response_with_refresh_state(
    pr: &WorkScopePrAssociation,
    refresh_state: PrRefreshState,
    refresh_reason: Option<PrUnavailableReason>,
    attempted_at: String,
) -> PrStatusResponse {
    persisted_primary_response(
        pr,
        PrRefreshMetadata {
            state: refresh_state,
            reason: refresh_reason,
            last_attempted_at: attempted_at,
            last_refreshed_at: Some(pr.last_seen_at.clone()),
            stale: true,
        },
        true,
    )
}

pub(crate) fn persisted_primary_response(
    pr: &WorkScopePrAssociation,
    mut refresh: PrRefreshMetadata,
    stale: bool,
) -> PrStatusResponse {
    let identity = association_to_identity(pr);
    refresh.stale = stale;
    if refresh.last_refreshed_at.is_none() && !stale {
        refresh.last_refreshed_at = Some(pr.last_seen_at.clone());
    }
    PrStatusResponse {
        found: true,
        unavailable_reason: refresh.reason.clone(),
        number: Some(identity.number),
        selection: crate::api::types::AssociatedPrStatusEnvelope {
            associated_prs: Vec::new(),
            active_pr: None,
            latest_observed_branch: None,
        },
        title: Some(identity.title.clone()),
        url: Some(identity.url.clone()),
        state: Some(identity.state.clone()),
        draft: Some(identity.draft),
        base: Some(identity.base.clone()),
        head: Some(identity.head.clone()),
        check_state: None,
        check_summary: None,
        feedback_summary: None,
        updated_at: identity.updated_at.clone(),
        display_state: Some(identity.display_state.clone()),
        feedback_status: Some(pr.feedback_status),
        feedback_freshness: None,
        feedback_coverage: None,
        work_change: crate::api::types::WorkChangeSummary::Loading,
        pr: Some(identity),
        refresh,
    }
}

fn gh_pr_target(repo: &GhRepoView, pr_number: u64) -> GhPrTarget {
    GhPrTarget {
        repo_owner: repo.owner.login.clone(),
        repo_name: repo.name.clone(),
        pr_number,
    }
}

fn gh_pr_to_identity(pr: &GhPrListItem) -> PrIdentity {
    PrIdentity {
        number: pr.number,
        title: pr.title.clone(),
        url: pr.url.clone(),
        state: pr.state.clone(),
        draft: pr.is_draft,
        display_state: normalize_pr_display_state(&pr.state, pr.is_draft),
        base: pr.base_ref_name.clone(),
        head: pr.head_ref_name.clone(),
        updated_at: pr.updated_at.clone(),
    }
}

fn association_to_identity(pr: &WorkScopePrAssociation) -> PrIdentity {
    PrIdentity {
        number: pr.pr_number,
        title: pr.title.clone(),
        url: pr.url.clone(),
        state: pr.state.clone(),
        draft: pr.draft,
        display_state: pr.display_state.clone(),
        base: pr.base.clone(),
        head: pr.head.clone(),
        updated_at: pr.github_updated_at.clone(),
    }
}

fn gh_pr_to_observation(repo: &GhRepoView, pr: GhPrListItem) -> WorkScopePrObservation {
    WorkScopePrObservation {
        repo_owner: repo.owner.login.clone(),
        repo_name: repo.name.clone(),
        pr_number: pr.number,
        title: pr.title,
        url: pr.url,
        state: pr.state.clone(),
        draft: pr.is_draft,
        display_state: normalize_pr_display_state(&pr.state, pr.is_draft),
        base: pr.base_ref_name,
        head: pr.head_ref_name,
        github_updated_at: pr.updated_at,
    }
}

fn unavailable_reason_message(reason: &PrUnavailableReason) -> &'static str {
    match reason {
        PrUnavailableReason::GhMissing => "GitHub CLI is not installed",
        PrUnavailableReason::NotAuthenticated => "GitHub CLI is not authenticated",
        PrUnavailableReason::NotGitRepo => "conversation worktree is not a git repository",
        PrUnavailableReason::CommandFailed => "GitHub CLI command failed",
    }
}

fn capture_log_snippets(
    client: &dyn GhClient,
    target: &GhPrTarget,
    checks: &[GhPrCheck],
) -> Vec<PrCheckLogSnippet> {
    let mut snippets = Vec::new();
    let mut fetches = 0usize;
    for check in checks {
        if classify_check(check) != CheckBucket::Failing {
            continue;
        }
        if fetches >= MAX_LOG_SNIPPET_FETCHES {
            tracing::debug!(
                check = ?check.name,
                cap = MAX_LOG_SNIPPET_FETCHES,
                "skipping log extraction for failing check beyond per-capture cap"
            );
            continue;
        }
        fetches += 1;
        match client.failed_log_snippet(target, check) {
            Ok(Some(snippet)) => snippets.push(limit_log_snippet(snippet)),
            Ok(None) => {}
            Err(e) => {
                tracing::debug!(check = ?check.name, error = %e.message, "failed to capture check log snippet");
            }
        }
    }
    snippets
}

fn limit_log_snippet(mut snippet: PrCheckLogSnippet) -> PrCheckLogSnippet {
    if snippet.snippet.len() > LOG_SNIPPET_LIMIT {
        let boundary = snippet
            .snippet
            .char_indices()
            .map(|(idx, _)| idx)
            .take_while(|idx| *idx <= LOG_SNIPPET_LIMIT)
            .last()
            .unwrap_or(0);
        snippet.snippet.truncate(boundary);
        snippet.truncated = true;
    }
    snippet
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PrAutoFixContextArtifact {
    manifest_version: u32,
    fetched_at: String,
    // owned: legacy artifacts predate repository-qualified PR identity.
    #[serde(default)]
    repo_owner: String,
    #[serde(default)]
    repo_name: String,
    pr: PrArtifactMetadata,
    checks: PrArtifactChecks,
    feedback: PrFeedbackSummary,
}

fn is_actionable_feedback(item: &PrFeedbackItem) -> bool {
    item.resolved != Some(true)
}

fn actionable_feedback_items(items: &[PrFeedbackItem]) -> impl Iterator<Item = &PrFeedbackItem> {
    items.iter().filter(|item| is_actionable_feedback(item))
}

fn next_page_cursor(value: &serde_json::Value, connection_pointer: &str) -> Option<String> {
    let page_info = value.pointer(connection_pointer)?.get("pageInfo")?;
    (page_info
        .get("hasNextPage")
        .and_then(serde_json::Value::as_bool)
        == Some(true))
    .then(|| {
        page_info
            .get("endCursor")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
    })
    .flatten()
}

impl PrAutoFixContextArtifact {
    pub(crate) fn baseline(&self) -> WorkScopePrFeedbackBaselineInput {
        WorkScopePrFeedbackBaselineInput {
            repo_owner: self.repo_owner.clone(),
            repo_name: self.repo_name.clone(),
            pr_number: self.pr.number,
            captured_at: self.fetched_at.clone(),
            github_updated_at: self.pr.updated_at.clone(),
            feedback_identities: actionable_feedback_items(&self.feedback.items)
                .map(feedback_identity)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect(),
            feedback_fingerprints: actionable_feedback_items(&self.feedback.items)
                .map(feedback_fingerprint)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect(),
        }
    }
    pub(crate) fn baseline_for_repository(
        &self,
        repo_owner: &str,
        repo_name: &str,
    ) -> WorkScopePrFeedbackBaselineInput {
        let mut baseline = self.baseline();
        if baseline.repo_owner.is_empty() && baseline.repo_name.is_empty() {
            baseline.repo_owner = repo_owner.to_string();
            baseline.repo_name = repo_name.to_string();
        }
        baseline
    }
}

pub(crate) fn read_pr_auto_fix_context_artifact(
    path: &Path,
) -> Result<PrAutoFixContextArtifact, PrMonitorError> {
    let body = std::fs::read_to_string(path).map_err(|e| {
        PrMonitorError::Internal(format!("Failed to read PR context artifact: {e}"))
    })?;
    let mut value: serde_json::Value = serde_json::from_str(&body).map_err(|e| {
        PrMonitorError::Internal(format!("Failed to parse PR context artifact: {e}"))
    })?;
    remove_legacy_reaction_coverage(&mut value);
    serde_json::from_value(value)
        .map_err(|e| PrMonitorError::Internal(format!("Failed to parse PR context artifact: {e}")))
}

fn remove_legacy_reaction_coverage(value: &mut serde_json::Value) {
    let Some(coverage) = value
        .pointer_mut("/feedback/coverage")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    coverage.retain(|entry| {
        !matches!(
            entry.get("surface").and_then(serde_json::Value::as_str),
            Some(
                "issue_comment_reactions" | "review_comment_reactions" | "review_summary_reactions"
            )
        )
    });
}

#[derive(Debug, Serialize, Deserialize)]
struct PrArtifactMetadata {
    number: u64,
    title: String,
    url: String,
    state: String,
    draft: bool,
    base: String,
    head: String,
    updated_at: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PrArtifactChecks {
    state: PrCheckState,
    summary: PrCheckSummary,
    details: Vec<PrCheckDetail>,
    log_snippets: Vec<PrCheckLogSnippet>,
}

#[derive(Debug, Clone)]
struct CapturedPrChecks {
    state: PrCheckState,
    summary: PrCheckSummary,
    details: Vec<PrCheckDetail>,
    log_snippets: Vec<PrCheckLogSnippet>,
}

fn unknown_checks() -> CapturedPrChecks {
    CapturedPrChecks {
        state: PrCheckState::Unknown,
        summary: PrCheckSummary {
            unknown: 1,
            ..PrCheckSummary::default()
        },
        details: Vec::new(),
        log_snippets: Vec::new(),
    }
}

fn capture_checks(checks: &[GhPrCheck], log_snippets: Vec<PrCheckLogSnippet>) -> CapturedPrChecks {
    let mut summary = PrCheckSummary::default();
    let mut details = Vec::with_capacity(checks.len());
    for check in checks {
        let name = check
            .name
            .clone()
            .unwrap_or_else(|| "unnamed check".to_string());
        match classify_check(check) {
            CheckBucket::Passing => summary.passing += 1,
            CheckBucket::Pending => {
                summary.pending += 1;
                summary.pending_names.push(name.clone());
            }
            CheckBucket::Failing => {
                summary.failing += 1;
                summary.failing_names.push(name.clone());
            }
            CheckBucket::Skipped => summary.skipped += 1,
            CheckBucket::Unknown => summary.unknown += 1,
        }
        details.push(PrCheckDetail {
            name,
            state: check.state.clone().unwrap_or_default(),
            bucket: check.bucket.clone().unwrap_or_default(),
            url: check.link.clone(),
            description: check.description.clone(),
        });
    }
    let state = normalize_check_summary(&summary);
    CapturedPrChecks {
        state,
        summary,
        details,
        log_snippets,
    }
}

#[cfg(test)]
fn normalize_checks(checks: &[GhPrCheck]) -> PrCheckState {
    normalize_check_summary(&capture_checks(checks, Vec::new()).summary)
}

fn normalize_check_summary(summary: &PrCheckSummary) -> PrCheckState {
    if summary.failing > 0 {
        PrCheckState::Failing
    } else if summary.pending > 0 {
        PrCheckState::Pending
    } else if summary.passing > 0 || summary.skipped > 0 {
        PrCheckState::Passing
    } else {
        PrCheckState::Unknown
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CheckBucket {
    Passing,
    Pending,
    Failing,
    Skipped,
    Unknown,
}

fn classify_check(check: &GhPrCheck) -> CheckBucket {
    let state = check
        .state
        .as_deref()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let bucket = check
        .bucket
        .as_deref()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(
        state.as_str(),
        "FAILURE" | "ERROR" | "CANCELLED" | "ACTION_REQUIRED"
    ) || matches!(bucket.as_str(), "FAIL" | "CANCEL" | "ACTION_REQUIRED")
    {
        CheckBucket::Failing
    } else if matches!(state.as_str(), "SKIPPED") || matches!(bucket.as_str(), "SKIP") {
        CheckBucket::Skipped
    } else if matches!(state.as_str(), "SUCCESS" | "PASS") || matches!(bucket.as_str(), "PASS") {
        CheckBucket::Passing
    } else if state.is_empty() && bucket.is_empty() {
        CheckBucket::Unknown
    } else {
        CheckBucket::Pending
    }
}

fn fetch_pr_feedback(client: &dyn GhClient, target: &GhPrTarget) -> PrFeedbackSummary {
    let mut items = Vec::new();
    let mut coverage = Vec::new();
    let repo = GhRepoView {
        owner: GhRepoOwner {
            login: target.repo_owner.clone(),
        },
        name: target.repo_name.clone(),
    };

    match client.issue_comments(&repo, target.pr_number) {
        Ok(comments) => {
            items.extend(comments.into_iter().map(PrFeedbackItem::from));
            push_fetched_coverage(&mut coverage, PrFeedbackCoverageSurface::IssueComments);
        }
        Err(err) => {
            push_failed_coverage(
                &mut coverage,
                PrFeedbackCoverageSurface::IssueComments,
                &err,
            );
        }
    }
    match client.review_comments(&repo, target.pr_number) {
        Ok(comments) => {
            items.extend(comments.into_iter().map(PrFeedbackItem::from));
            push_fetched_coverage(&mut coverage, PrFeedbackCoverageSurface::ReviewComments);
        }
        Err(err) => push_failed_coverage(
            &mut coverage,
            PrFeedbackCoverageSurface::ReviewComments,
            &err,
        ),
    }
    match client.review_summaries(&repo, target.pr_number) {
        Ok(reviews) => {
            items.extend(
                reviews
                    .into_iter()
                    .filter(|r| r.body.as_deref().is_some_and(|b| !b.trim().is_empty()))
                    .map(PrFeedbackItem::from),
            );
            push_fetched_coverage(&mut coverage, PrFeedbackCoverageSurface::ReviewSummaries);
        }
        Err(err) => push_failed_coverage(
            &mut coverage,
            PrFeedbackCoverageSurface::ReviewSummaries,
            &err,
        ),
    }
    extend_feedback(
        &mut items,
        &mut coverage,
        PrFeedbackCoverageSurface::ReviewThreads,
        client
            .review_threads(&repo, target.pr_number)
            .map(review_threads_to_items),
    );

    let items = dedupe_feedback(items);
    let feedback_status = match client.reaction_status(&repo, target.pr_number) {
        Ok(status) => Some(status),
        Err(err) => {
            tracing::debug!(pr = target.pr_number, error = %err.message, "failed to fetch root pull request reactions");
            None
        }
    };
    let unresolved = u32::try_from(actionable_feedback_items(&items).count()).unwrap_or(u32::MAX);
    PrFeedbackSummary {
        total: u32::try_from(items.len()).unwrap_or(u32::MAX),
        unresolved,
        feedback_status,
        items,
        coverage,
    }
}

fn push_fetched_coverage(
    coverage: &mut Vec<PrFeedbackCoverage>,
    surface: PrFeedbackCoverageSurface,
) {
    coverage.push(PrFeedbackCoverage {
        surface,
        status: PrFeedbackCoverageStatus::Fetched,
        detail: None,
    });
}

fn push_failed_coverage(
    coverage: &mut Vec<PrFeedbackCoverage>,
    surface: PrFeedbackCoverageSurface,
    failure: &GhFailure,
) {
    tracing::debug!(surface = ?surface, error = %failure.message, "failed to fetch PR feedback surface");
    coverage.push(PrFeedbackCoverage {
        surface,
        status: failure.kind.coverage_status(),
        detail: Some("surface unavailable from gh".to_string()),
    });
}

fn extend_feedback(
    items: &mut Vec<PrFeedbackItem>,
    coverage: &mut Vec<PrFeedbackCoverage>,
    surface: PrFeedbackCoverageSurface,
    result: Result<Vec<PrFeedbackItem>, GhFailure>,
) {
    match result {
        Ok(mut fetched) => {
            items.append(&mut fetched);
            push_fetched_coverage(coverage, surface);
        }
        Err(e) => push_failed_coverage(coverage, surface, &e),
    }
}

fn review_threads_to_items(threads: Vec<GhReviewThread>) -> Vec<PrFeedbackItem> {
    threads
        .into_iter()
        .flat_map(|thread| {
            thread
                .comments
                .nodes
                .into_iter()
                .map(move |comment| PrFeedbackItem {
                    id: comment.id,
                    thread_id: thread.id.clone(),
                    source: PrFeedbackSource::ReviewThread,
                    author: comment
                        .author
                        .map_or_else(|| "unknown".to_string(), |a| a.login),
                    body: comment.body,
                    path: thread.path.clone(),
                    url: comment.url,
                    created_at: comment.created_at,
                    resolved: Some(thread.is_resolved),
                })
        })
        .collect()
}

fn feedback_identity(item: &PrFeedbackItem) -> String {
    if let Some(id) = &item.id {
        return format!("{:?}:{id}", item.source);
    }
    if let Some(url) = &item.url {
        return format!("{:?}:url:{url}", item.source);
    }
    format!(
        "{:?}:fingerprint:{}:{}:{}:{}",
        item.source,
        item.author,
        item.path.clone().unwrap_or_default(),
        item.created_at.clone().unwrap_or_default(),
        item.body
    )
}

fn feedback_fingerprint(item: &PrFeedbackItem) -> String {
    feedback_content_fingerprint(item)
}

fn feedback_content_fingerprint(item: &PrFeedbackItem) -> String {
    format!(
        "{:?}:{}:{}:{}:{}:{}|{}",
        item.source,
        item.id.clone().unwrap_or_default(),
        item.url.clone().unwrap_or_default(),
        item.author,
        item.path.clone().unwrap_or_default(),
        item.created_at.clone().unwrap_or_default(),
        item.body
    )
}

fn legacy_feedback_fingerprint_with_resolution(item: &PrFeedbackItem) -> String {
    format!(
        "{:?}:{}:{}:{}:{}:{}:{}|{}",
        item.source,
        item.id.clone().unwrap_or_default(),
        item.url.clone().unwrap_or_default(),
        item.author,
        item.path.clone().unwrap_or_default(),
        item.created_at.clone().unwrap_or_default(),
        item.resolved
            .map(|resolved| resolved.to_string())
            .unwrap_or_default(),
        item.body
    )
}

pub(crate) fn pr_updated_after_baseline(
    baseline: &WorkScopePrFeedbackBaseline,
    current_pr_updated_at: &str,
) -> bool {
    let Some(baseline_updated_at) = baseline.github_updated_at.as_deref() else {
        return true;
    };
    match (
        chrono::DateTime::parse_from_rfc3339(current_pr_updated_at),
        chrono::DateTime::parse_from_rfc3339(baseline_updated_at),
    ) {
        (Ok(current), Ok(baseline)) => current > baseline,
        _ => current_pr_updated_at != baseline_updated_at,
    }
}

pub(crate) fn actionable_feedback_freshness_from_baseline(
    baseline: &WorkScopePrFeedbackBaseline,
    current_feedback: Option<&PrFeedbackSummary>,
) -> Option<PrFeedbackFreshness> {
    // No feedback to compare (the fetch failed) is an error condition, not a
    // content change — report no freshness rather than a misleading signal.
    let feedback = current_feedback?;

    let baseline_ids: HashSet<&str> = baseline
        .feedback_identities
        .iter()
        .map(String::as_str)
        .collect();
    let new_count = actionable_feedback_items(&feedback.items)
        .map(feedback_identity)
        .filter(|identity| !baseline_ids.contains(identity.as_str()))
        .count();
    if new_count > 0 {
        return Some(PrFeedbackFreshness::New {
            count: u32::try_from(new_count).unwrap_or(u32::MAX),
        });
    }

    let baseline_fingerprints: HashSet<&str> = baseline
        .feedback_fingerprints
        .iter()
        .map(String::as_str)
        .collect();
    let edited_count = actionable_feedback_items(&feedback.items)
        .filter(|item| {
            let fingerprint = feedback_fingerprint(item);
            let legacy_resolution_fingerprint = legacy_feedback_fingerprint_with_resolution(item);
            !baseline_fingerprints.contains(fingerprint.as_str())
                && !baseline_fingerprints.contains(legacy_resolution_fingerprint.as_str())
        })
        .count();
    if edited_count > 0 {
        return Some(PrFeedbackFreshness::Edited {
            count: u32::try_from(edited_count).unwrap_or(u32::MAX),
        });
    }

    None
}

#[cfg(test)]
fn feedback_freshness_from_baseline(
    baseline: &WorkScopePrFeedbackBaseline,
    current_feedback: Option<&PrFeedbackSummary>,
) -> Option<PrFeedbackFreshness> {
    actionable_feedback_freshness_from_baseline(baseline, current_feedback)
}

/// Coverage health of a feedback fetch, derived from its per-surface coverage.
/// Auth failures take precedence over transient unavailability because only
/// they are user-actionable. Returns `None` when every surface was fetched.
pub(crate) fn coverage_health(feedback: &PrFeedbackSummary) -> Option<PrFeedbackCoverageHealth> {
    let surfaces_with = |target: PrFeedbackCoverageStatus| -> Vec<PrFeedbackCoverageSurface> {
        feedback
            .coverage
            .iter()
            .filter(|coverage| coverage.status == target)
            .map(|coverage| coverage.surface)
            .collect()
    };
    let auth_failed = surfaces_with(PrFeedbackCoverageStatus::AuthFailed);
    if !auth_failed.is_empty() {
        return Some(PrFeedbackCoverageHealth::AuthRequired {
            surfaces: auth_failed,
        });
    }
    let unavailable = surfaces_with(PrFeedbackCoverageStatus::Unavailable);
    if !unavailable.is_empty() {
        return Some(PrFeedbackCoverageHealth::Incomplete {
            surfaces: unavailable,
        });
    }
    None
}

fn dedupe_feedback(items: Vec<PrFeedbackItem>) -> Vec<PrFeedbackItem> {
    let mut seen = HashMap::new();
    let mut deduped: Vec<PrFeedbackItem> = Vec::new();
    for item in items {
        let keys = feedback_dedupe_keys(&item);
        if let Some(index) = keys.iter().find_map(|key| seen.get(key).copied()) {
            merge_duplicate_feedback(&mut deduped[index], item);
            for key in keys {
                seen.entry(key).or_insert(index);
            }
        } else {
            let index = deduped.len();
            for key in keys {
                seen.insert(key, index);
            }
            deduped.push(item);
        }
    }
    deduped
}

fn feedback_dedupe_keys(item: &PrFeedbackItem) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(id) = &item.id {
        keys.push(format!("id:{id}"));
    }
    if let Some(url) = &item.url {
        keys.push(format!("url:{url}"));
    }
    if matches!(
        item.source,
        PrFeedbackSource::ReviewComment | PrFeedbackSource::ReviewThread
    ) {
        keys.push(format!(
            "line:{}|{}|{}|{}",
            item.author,
            item.path.clone().unwrap_or_default(),
            item.created_at.clone().unwrap_or_default(),
            item.body
        ));
    }
    if keys.is_empty() {
        keys.push(format!(
            "fallback:{}|{}|{}|{}",
            item.author,
            item.path.clone().unwrap_or_default(),
            item.created_at.clone().unwrap_or_default(),
            item.body
        ));
    }
    keys
}

fn merge_duplicate_feedback(existing: &mut PrFeedbackItem, duplicate: PrFeedbackItem) {
    if duplicate.thread_id.is_some() {
        existing.thread_id = duplicate.thread_id;
        existing.source = duplicate.source;
    }
    if duplicate.resolved == Some(true) {
        existing.resolved = Some(true);
    } else if existing.resolved.is_none() {
        existing.resolved = duplicate.resolved;
    }
    if existing.url.is_none() {
        existing.url = duplicate.url;
    }
}

fn choose_pr(mut prs: Vec<GhPrListItem>) -> Option<GhPrListItem> {
    prs.sort_by(|a, b| {
        pr_rank(a)
            .cmp(&pr_rank(b))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| b.number.cmp(&a.number))
    });
    prs.into_iter().next()
}

fn pr_rank(pr: &GhPrListItem) -> u8 {
    match normalize_pr_display_state(&pr.state, pr.is_draft) {
        PrDisplayState::Open => 0,
        PrDisplayState::Draft => 1,
        PrDisplayState::Merged => 2,
        PrDisplayState::Closed => 3,
    }
}

fn normalize_pr_display_state(state: &str, draft: bool) -> PrDisplayState {
    if draft {
        return PrDisplayState::Draft;
    }
    match state.to_ascii_uppercase().as_str() {
        "MERGED" => PrDisplayState::Merged,
        "CLOSED" => PrDisplayState::Closed,
        _ => PrDisplayState::Open,
    }
}

#[derive(Debug)]
struct GhOutput {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

fn run_gh_raw_with_deadline(
    cwd: &Path,
    args: &[&str],
    deadline: Option<Instant>,
) -> Result<GhOutput, GhFailure> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut child = Command::new("gh")
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| GhFailure {
            kind: if e.kind() == std::io::ErrorKind::NotFound {
                GhFailureKind::GhMissing
            } else {
                GhFailureKind::CommandFailed
            },
            message: format!("Failed to run gh {}: {e}", args.join(" ")),
        })?;
    let mut stdout_pipe = child.stdout.take().expect("gh stdout is piped");
    let mut stderr_pipe = child.stderr.take().expect("gh stderr is piped");
    let stdout_h = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let stderr_h = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| GhFailure {
            kind: GhFailureKind::CommandFailed,
            message: format!("gh {} wait failed: {e}", args.join(" ")),
        })? {
            break status;
        }
        let command_timed_out = started.elapsed() > Duration::from_secs(8);
        let deadline_expired = deadline.is_some_and(|deadline| Instant::now() >= deadline);
        if command_timed_out || deadline_expired {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_h.join();
            let _ = stderr_h.join();
            return Err(GhFailure {
                kind: GhFailureKind::CommandFailed,
                message: if deadline_expired {
                    format!("gh {} aborted at refresh deadline", args.join(" "))
                } else {
                    format!("gh {} timed out", args.join(" "))
                },
            });
        }
        phoenix_time::sleep_blocking(Duration::from_millis(50));
    };
    Ok(GhOutput {
        status,
        stdout: String::from_utf8_lossy(&stdout_h.join().unwrap_or_default())
            .trim()
            .to_string(),
        stderr: String::from_utf8_lossy(&stderr_h.join().unwrap_or_default())
            .trim()
            .to_string(),
    })
}

fn run_gh_with_deadline(
    cwd: &Path,
    args: &[&str],
    deadline: Option<Instant>,
) -> Result<String, GhFailure> {
    let out = run_gh_raw_with_deadline(cwd, args, deadline)?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let lower = out.stderr.to_lowercase();
    let kind = if lower.contains("not logged")
        || lower.contains("not authenticated")
        || lower.contains("authentication")
        || lower.contains("gh auth login")
    {
        GhFailureKind::NotAuthenticated
    } else {
        GhFailureKind::CommandFailed
    };
    Err(GhFailure {
        kind,
        message: format!("gh {} failed: {}", args.join(" "), out.stderr),
    })
}

#[derive(Debug, Clone, Deserialize)]
struct GhPrListItem {
    number: u64,
    title: String,
    url: String,
    state: String,
    #[serde(rename = "isDraft")]
    is_draft: bool,
    #[serde(rename = "baseRefName")]
    base_ref_name: String,
    #[serde(rename = "headRefName")]
    head_ref_name: String,
    #[serde(rename = "updatedAt", default)]
    updated_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GhPrCheck {
    name: Option<String>,
    state: Option<String>,
    bucket: Option<String>,
    link: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GhRepoView {
    owner: GhRepoOwner,
    name: String,
}
#[derive(Debug, Clone, Deserialize)]
struct GhRepoOwner {
    login: String,
}
#[derive(Debug, Clone, Deserialize)]
struct GhUser {
    login: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GhIssueComment {
    id: Option<u64>,
    user: Option<GhUser>,
    body: Option<String>,
    #[serde(rename = "html_url")]
    html_url: Option<String>,
    #[serde(rename = "created_at")]
    created_at: Option<String>,
}

impl From<GhIssueComment> for PrFeedbackItem {
    fn from(comment: GhIssueComment) -> Self {
        Self {
            id: comment.id.map(|id| id.to_string()),
            thread_id: None,
            source: PrFeedbackSource::IssueComment,
            author: comment
                .user
                .map_or_else(|| "unknown".to_string(), |u| u.login),
            body: comment.body.unwrap_or_default(),
            path: None,
            url: comment.html_url,
            created_at: comment.created_at,
            resolved: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GhReviewComment {
    id: Option<u64>,
    user: Option<GhUser>,
    body: Option<String>,
    path: Option<String>,
    #[serde(rename = "html_url")]
    html_url: Option<String>,
    #[serde(rename = "created_at")]
    created_at: Option<String>,
}

impl From<GhReviewComment> for PrFeedbackItem {
    fn from(comment: GhReviewComment) -> Self {
        Self {
            id: comment.id.map(|id| id.to_string()),
            thread_id: None,
            source: PrFeedbackSource::ReviewComment,
            author: comment
                .user
                .map_or_else(|| "unknown".to_string(), |u| u.login),
            body: comment.body.unwrap_or_default(),
            path: comment.path,
            url: comment.html_url,
            created_at: comment.created_at,
            resolved: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GhReviewSummary {
    id: Option<u64>,
    user: Option<GhUser>,
    body: Option<String>,
    #[serde(rename = "html_url")]
    html_url: Option<String>,
    #[serde(rename = "submitted_at")]
    submitted_at: Option<String>,
}

impl From<GhReviewSummary> for PrFeedbackItem {
    fn from(review: GhReviewSummary) -> Self {
        Self {
            id: review.id.map(|id| id.to_string()),
            thread_id: None,
            source: PrFeedbackSource::ReviewSummary,
            author: review
                .user
                .map_or_else(|| "unknown".to_string(), |u| u.login),
            body: review.body.unwrap_or_default(),
            path: None,
            url: review.html_url,
            created_at: review.submitted_at,
            resolved: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GhReviewThread {
    id: Option<String>,
    #[serde(rename = "isResolved")]
    is_resolved: bool,
    path: Option<String>,
    comments: GhReviewThreadComments,
}
#[derive(Debug, Clone, Deserialize)]
struct GhReviewThreadComments {
    nodes: Vec<GhReviewThreadComment>,
}
#[derive(Debug, Clone, Deserialize)]
struct GhReviewThreadComment {
    id: Option<String>,
    body: String,
    url: Option<String>,
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    author: Option<GhGraphqlAuthor>,
}
#[derive(Debug, Clone, Deserialize)]
struct GhReactionGroup {
    content: String,
    reactors: GhReactionGroupReactors,
}
#[derive(Debug, Clone, Deserialize)]
struct GhReactionGroupReactors {
    #[serde(rename = "totalCount")]
    total_count: u32,
}

fn status_from_reaction_groups(groups: &[GhReactionGroup]) -> PrFeedbackStatus {
    if groups
        .iter()
        .any(|group| group.content == "THUMBS_UP" && group.reactors.total_count > 0)
    {
        PrFeedbackStatus::Approved
    } else if groups
        .iter()
        .any(|group| group.content == "EYES" && group.reactors.total_count > 0)
    {
        PrFeedbackStatus::InProgress
    } else {
        PrFeedbackStatus::Open
    }
}

#[derive(Debug, Deserialize)]
struct GhRootReactionResponse {
    data: Option<GhRootReactionData>,
}
#[derive(Debug, Deserialize)]
struct GhRootReactionData {
    repository: Option<GhRootReactionRepository>,
}
#[derive(Debug, Deserialize)]
struct GhRootReactionRepository {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GhRootReactionPullRequest>,
}
#[derive(Debug, Deserialize)]
struct GhRootReactionPullRequest {
    #[serde(rename = "reactionGroups", default)]
    reaction_groups: Vec<GhReactionGroup>,
}

#[derive(Debug, Clone, Deserialize)]
struct GhGraphqlAuthor {
    login: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    struct FakeGh {
        prs: Result<Vec<GhPrListItem>, GhFailure>,
        checks: Result<Vec<GhPrCheck>, GhFailure>,
        repo: Result<GhRepoView, GhFailure>,
        pr_view_targets: std::sync::Mutex<Vec<GhPrTarget>>,
        pr_check_targets: std::sync::Mutex<Vec<GhPrTarget>>,
        issue_comments: Result<Vec<GhIssueComment>, GhFailure>,
        review_comments: Result<Vec<GhReviewComment>, GhFailure>,
        review_summaries: Result<Vec<GhReviewSummary>, GhFailure>,
        reaction_status: Result<PrFeedbackStatus, GhFailure>,
        review_threads: Result<Vec<GhReviewThread>, GhFailure>,
    }

    impl Default for FakeGh {
        fn default() -> Self {
            Self {
                prs: Ok(Vec::new()),
                checks: Ok(Vec::new()),
                repo: Err(GhFailure::default()),
                pr_view_targets: std::sync::Mutex::new(Vec::new()),
                pr_check_targets: std::sync::Mutex::new(Vec::new()),
                issue_comments: Ok(Vec::new()),
                review_comments: Ok(Vec::new()),
                review_summaries: Ok(Vec::new()),
                reaction_status: Ok(PrFeedbackStatus::Open),
                review_threads: Ok(Vec::new()),
            }
        }
    }

    impl GhClient for FakeGh {
        fn pr_list_for_head(&self, _: &str) -> Result<Vec<GhPrListItem>, GhFailure> {
            self.prs.clone()
        }

        fn pr_list_for_head_in_repo(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Vec<GhPrListItem>, GhFailure> {
            self.prs.clone()
        }
        fn pr_view(&self, target: &GhPrTarget) -> Result<GhPrListItem, GhFailure> {
            self.pr_view_targets
                .lock()
                .expect("pr_view_targets")
                .push(target.clone());
            self.prs
                .clone()?
                .into_iter()
                .find(|pr| pr.number == target.pr_number)
                .ok_or_else(|| GhFailure {
                    kind: GhFailureKind::CommandFailed,
                    message: "not found".to_string(),
                })
        }
        fn pr_checks(&self, target: &GhPrTarget) -> Result<Vec<GhPrCheck>, GhFailure> {
            self.pr_check_targets
                .lock()
                .expect("pr_check_targets")
                .push(target.clone());
            self.checks.clone()
        }
        fn repo_view(&self) -> Result<GhRepoView, GhFailure> {
            self.repo.clone()
        }
        fn issue_comments(&self, _: &GhRepoView, _: u64) -> Result<Vec<GhIssueComment>, GhFailure> {
            self.issue_comments.clone()
        }
        fn review_comments(
            &self,
            _: &GhRepoView,
            _: u64,
        ) -> Result<Vec<GhReviewComment>, GhFailure> {
            self.review_comments.clone()
        }
        fn review_summaries(
            &self,
            _: &GhRepoView,
            _: u64,
        ) -> Result<Vec<GhReviewSummary>, GhFailure> {
            self.review_summaries.clone()
        }
        fn review_threads(&self, _: &GhRepoView, _: u64) -> Result<Vec<GhReviewThread>, GhFailure> {
            self.review_threads.clone()
        }
        fn reaction_status(&self, _: &GhRepoView, _: u64) -> Result<PrFeedbackStatus, GhFailure> {
            self.reaction_status.clone()
        }
        fn failed_log_snippet(
            &self,
            target: &GhPrTarget,
            check: &GhPrCheck,
        ) -> Result<Option<PrCheckLogSnippet>, GhFailure> {
            let _ = target;
            Ok(
                (classify_check(check) == CheckBucket::Failing).then(|| PrCheckLogSnippet {
                    check_name: check.name.clone().unwrap(),
                    source: PrCheckLogSource::CheckUrl,
                    url: check.link.clone(),
                    snippet: "failure log".to_string(),
                    truncated: false,
                }),
            )
        }
    }

    impl Default for GhFailure {
        fn default() -> Self {
            Self {
                kind: GhFailureKind::CommandFailed,
                message: "failed".to_string(),
            }
        }
    }

    fn pr(number: u64, state: &str, draft: bool, updated: &str) -> GhPrListItem {
        GhPrListItem {
            number,
            title: format!("PR {number}"),
            url: format!("https://example.test/{number}"),
            state: state.to_string(),
            is_draft: draft,
            base_ref_name: "main".to_string(),
            head_ref_name: "branch".to_string(),
            updated_at: Some(updated.to_string()),
        }
    }

    fn check(name: &str, state: &str, bucket: &str) -> GhPrCheck {
        GhPrCheck {
            name: Some(name.to_string()),
            state: Some(state.to_string()),
            bucket: Some(bucket.to_string()),
            link: Some(format!("https://checks/{name}")),
            description: None,
        }
    }

    fn repo() -> GhRepoView {
        repo_named("owner", "repo")
    }

    fn repo_named(owner: &str, name: &str) -> GhRepoView {
        GhRepoView {
            owner: GhRepoOwner {
                login: owner.to_string(),
            },
            name: name.to_string(),
        }
    }

    #[test]
    fn choose_pr_prefers_open_over_newer_closed() {
        let chosen = choose_pr(vec![
            pr(1, "CLOSED", false, "2026-01-02"),
            pr(2, "OPEN", false, "2026-01-01"),
        ])
        .unwrap();
        assert_eq!(chosen.number, 2);
    }

    #[test]
    fn normalize_checks_classifies_pass_pending_fail_and_skip() {
        assert_eq!(
            normalize_checks(&[check("ok", "SUCCESS", "pass")]),
            PrCheckState::Passing
        );
        assert_eq!(
            normalize_checks(&[check("wait", "PENDING", "pending")]),
            PrCheckState::Pending
        );
        assert_eq!(
            normalize_checks(&[check("bad", "FAILURE", "fail")]),
            PrCheckState::Failing
        );
        assert_eq!(
            normalize_checks(&[check("skip", "SKIPPED", "skip")]),
            PrCheckState::Passing
        );
    }

    #[test]
    fn stale_primary_response_marks_mismatch_stale_with_primary_timestamp() {
        let primary = WorkScopePrAssociation {
            work_scope_id: crate::work_scope::WorkScopeId::parse("scope-1").unwrap(),
            repo_owner: "owner".to_string(),
            repo_name: "repo".to_string(),
            pr_number: 42,
            title: "cached primary".to_string(),
            url: "https://example.test/42".to_string(),
            state: "OPEN".to_string(),
            draft: false,
            display_state: PrDisplayState::Open,
            base: "main".to_string(),
            head: "old-branch".to_string(),
            github_updated_at: Some("2026-01-01T00:00:00Z".to_string()),
            feedback_status: PrFeedbackStatus::Open,
            first_seen_at: "2026-01-01T00:00:00Z".to_string(),
            last_seen_at: "2026-01-02T00:00:00Z".to_string(),
        };

        let response = stale_primary_response_with_refresh_state(
            &primary,
            PrRefreshState::Fresh,
            None,
            "2026-01-03T00:00:00Z".to_string(),
        );

        assert!(response.found);
        assert_eq!(response.number, Some(42));
        assert_eq!(response.refresh.state, PrRefreshState::Fresh);
        assert!(response.refresh.stale);
        assert_eq!(response.refresh.last_attempted_at, "2026-01-03T00:00:00Z");
        assert_eq!(
            response.refresh.last_refreshed_at,
            Some("2026-01-02T00:00:00Z".to_string())
        );
        assert_eq!(response.unavailable_reason, None);
    }

    #[cfg(unix)]
    #[test]
    fn capture_auto_fix_context_targets_explicit_cross_repo_identity() {
        let gh = FakeGh {
            prs: Ok(vec![pr(7, "OPEN", false, "2026-01-01")]),
            checks: Ok(vec![check("ok", "SUCCESS", "pass")]),
            repo: Ok(repo_named("fork-owner", "fork-repo")),
            ..FakeGh::default()
        };

        let temp = fixture_repo();
        let capture = capture_pr_auto_fix_context_for_branch_with_client(
            temp.path(),
            "branch",
            &gh,
            phoenix_core::llm_language::LlmLanguage::PhoenixNative,
        )
        .expect("capture");

        assert_eq!(capture.observations.len(), 1);
        assert_eq!(capture.observations[0].repo_owner, "fork-owner");
        assert_eq!(capture.observations[0].repo_name, "fork-repo");
        assert_eq!(
            gh.pr_check_targets
                .lock()
                .expect("pr_check_targets")
                .clone(),
            vec![GhPrTarget {
                repo_owner: "fork-owner".to_string(),
                repo_name: "fork-repo".to_string(),
                pr_number: 7,
            }]
        );
        assert!(
            gh.pr_view_targets
                .lock()
                .expect("pr_view_targets")
                .is_empty(),
            "branch capture should not relabel after a default-repo PR refetch"
        );
    }

    #[test]
    fn repo_branch_refresh_persists_canonical_repo_identity() {
        let gh = FakeGh {
            prs: Ok(vec![pr(7, "OPEN", false, "2026-01-01")]),
            repo: Ok(repo_named("CanonicalOwner", "CanonicalRepo")),
            ..FakeGh::default()
        };
        let refresh = get_pr_status_for_repo_branch_with_client(
            &gh,
            "requestedowner/requestedrepo",
            "feature",
        );
        assert_eq!(refresh.observations.len(), 1);
        assert_eq!(refresh.observations[0].repo_owner, "CanonicalOwner");
        assert_eq!(refresh.observations[0].repo_name, "CanonicalRepo");
    }

    #[test]
    fn target_status_persists_observation_under_target_repo_identity() {
        let gh = FakeGh {
            prs: Ok(vec![pr(7, "OPEN", false, "2026-01-01")]),
            checks: Ok(vec![check("ok", "SUCCESS", "pass")]),
            repo: Ok(repo_named("cwd-owner", "cwd-repo")),
            ..FakeGh::default()
        };
        let status = get_pr_status_for_target_with_client(
            &gh,
            &GhPrTarget {
                repo_owner: "target-owner".to_string(),
                repo_name: "target-repo".to_string(),
                pr_number: 7,
            },
        );

        assert_eq!(status.observations.len(), 1);
        assert_eq!(status.observations[0].repo_owner, "target-owner");
        assert_eq!(status.observations[0].repo_name, "target-repo");
    }

    #[test]
    fn status_poll_does_not_fetch_feedback() {
        let gh = FakeGh {
            prs: Ok(vec![pr(7, "OPEN", false, "2026-01-01")]),
            checks: Ok(vec![check("ok", "SUCCESS", "pass")]),
            repo: Ok(repo()),
            ..FakeGh::default()
        };
        let status = get_pr_status_with_client(&gh, "branch");
        assert!(status.response.found);
        assert_eq!(status.response.check_state, Some(PrCheckState::Passing));
        assert!(status.response.feedback_summary.is_none());
    }

    #[test]
    fn feedback_records_typed_coverage_and_dedupes_urls() {
        let gh = FakeGh {
            repo: Ok(repo()),
            issue_comments: Ok(vec![GhIssueComment {
                id: None,
                user: Some(GhUser {
                    login: "u".to_string(),
                }),
                body: Some("same".to_string()),
                html_url: Some("https://c/1".to_string()),
                created_at: Some("t".to_string()),
            }]),
            review_comments: Ok(vec![GhReviewComment {
                id: None,
                user: Some(GhUser {
                    login: "u".to_string(),
                }),
                body: Some("same".to_string()),
                path: Some("src/lib.rs".to_string()),
                html_url: Some("https://c/1".to_string()),
                created_at: Some("t".to_string()),
            }]),
            review_summaries: Ok(vec![]),
            review_threads: Err(GhFailure::default()),
            ..FakeGh::default()
        };
        let feedback = fetch_pr_feedback(&gh, &gh_pr_target(&repo(), 7));
        assert_eq!(feedback.total, 1);
        assert!(feedback
            .coverage
            .iter()
            .any(|c| c.surface == PrFeedbackCoverageSurface::ReviewThreads
                && c.status == PrFeedbackCoverageStatus::Unavailable));
    }

    fn review_thread(
        id: &str,
        comment_id: &str,
        body: &str,
        path: &str,
        is_resolved: bool,
    ) -> GhReviewThread {
        GhReviewThread {
            id: Some(id.to_string()),
            is_resolved,
            path: Some(path.to_string()),
            comments: GhReviewThreadComments {
                nodes: vec![GhReviewThreadComment {
                    id: Some(comment_id.to_string()),
                    body: body.to_string(),
                    url: Some(format!("https://c/{comment_id}")),
                    created_at: Some("t".to_string()),
                    author: Some(GhGraphqlAuthor {
                        login: "u".to_string(),
                    }),
                }],
            },
        }
    }

    #[test]
    fn resolved_review_thread_dedupes_duplicate_rest_review_comment() {
        let gh = FakeGh {
            repo: Ok(repo()),
            issue_comments: Ok(vec![]),
            review_comments: Ok(vec![GhReviewComment {
                id: Some(99),
                user: Some(GhUser {
                    login: "u".to_string(),
                }),
                body: Some("already fixed".to_string()),
                path: Some("src/lib.rs".to_string()),
                html_url: Some("https://c/rest".to_string()),
                created_at: Some("t".to_string()),
            }]),
            review_summaries: Ok(vec![]),
            review_threads: Ok(vec![review_thread(
                "PRRT_resolved",
                "PRRC_graphql",
                "already fixed",
                "src/lib.rs",
                true,
            )]),
            ..FakeGh::default()
        };

        let feedback = fetch_pr_feedback(&gh, &gh_pr_target(&repo(), 7));

        assert_eq!(feedback.total, 1);
        assert_eq!(feedback.unresolved, 0);
        assert_eq!(feedback.items[0].resolved, Some(true));
        assert_eq!(
            feedback.items[0].thread_id,
            Some("PRRT_resolved".to_string())
        );
    }

    fn feedback_item(id: &str, body: &str, resolved: Option<bool>) -> PrFeedbackItem {
        PrFeedbackItem {
            id: Some(id.to_string()),
            thread_id: None,
            source: PrFeedbackSource::IssueComment,
            author: "u".to_string(),
            body: body.to_string(),
            path: None,
            url: None,
            created_at: None,
            resolved,
        }
    }

    fn feedback_summary(items: Vec<PrFeedbackItem>) -> PrFeedbackSummary {
        let unresolved = u32::try_from(actionable_feedback_items(&items).count()).unwrap();
        PrFeedbackSummary {
            total: u32::try_from(items.len()).unwrap(),
            unresolved,
            feedback_status: Some(PrFeedbackStatus::Open),
            coverage: vec![PrFeedbackCoverage {
                surface: PrFeedbackCoverageSurface::IssueComments,
                status: PrFeedbackCoverageStatus::Fetched,
                detail: None,
            }],
            items,
        }
    }

    #[test]
    fn actionable_feedback_helper_keeps_unknown_resolution_actionable() {
        assert!(is_actionable_feedback(&feedback_item("1", "body", None)));
        assert!(is_actionable_feedback(&feedback_item(
            "1",
            "body",
            Some(false)
        )));
        assert!(!is_actionable_feedback(&feedback_item(
            "1",
            "body",
            Some(true)
        )));
    }

    #[test]
    fn root_reaction_groups_define_status_with_approval_precedence() {
        let eyes = GhReactionGroup {
            content: "EYES".to_string(),
            reactors: GhReactionGroupReactors { total_count: 1 },
        };
        let thumbs = GhReactionGroup {
            content: "THUMBS_UP".to_string(),
            reactors: GhReactionGroupReactors { total_count: 1 },
        };

        assert_eq!(
            status_from_reaction_groups(std::slice::from_ref(&eyes)),
            PrFeedbackStatus::InProgress
        );
        assert_eq!(
            status_from_reaction_groups(&[eyes, thumbs]),
            PrFeedbackStatus::Approved
        );
        assert_eq!(status_from_reaction_groups(&[]), PrFeedbackStatus::Open);
    }

    #[test]
    fn feedback_status_comes_from_root_reactions_not_comment_surfaces() {
        let gh = FakeGh {
            repo: Ok(repo()),
            issue_comments: Ok(vec![GhIssueComment {
                id: Some(1),
                user: Some(GhUser {
                    login: "u".to_string(),
                }),
                body: Some("comment remains actionable".to_string()),
                html_url: Some("https://c/1".to_string()),
                created_at: Some("t".to_string()),
            }]),
            review_threads: Ok(vec![review_thread(
                "PRRT_1",
                "PRRC_1",
                "thread remains actionable",
                "src/lib.rs",
                false,
            )]),
            reaction_status: Ok(PrFeedbackStatus::Open),
            ..FakeGh::default()
        };

        let feedback = fetch_pr_feedback(&gh, &gh_pr_target(&repo(), 7));

        assert_eq!(feedback.items.len(), 2);
        assert_eq!(feedback.feedback_status, Some(PrFeedbackStatus::Open));
    }

    #[test]
    fn feedback_freshness_counts_unseen_actionable_identities() {
        let baseline = WorkScopePrFeedbackBaseline {
            work_scope_id: crate::work_scope::WorkScopeId::parse("scope-1").unwrap(),
            repo_owner: "owner".to_string(),
            repo_name: "repo".to_string(),
            pr_number: 7,
            captured_at: "2026-01-01T00:00:00Z".to_string(),
            github_updated_at: Some("2026-01-01T00:00:00Z".to_string()),
            feedback_identities: vec!["IssueComment:1".to_string()],
            feedback_fingerprints: vec!["IssueComment:1::u::|old".to_string()],
        };
        let feedback = feedback_summary(vec![
            feedback_item("1", "old", None),
            feedback_item("2", "new", None),
        ]);

        let freshness = feedback_freshness_from_baseline(&baseline, Some(&feedback)).unwrap();
        assert_eq!(freshness, PrFeedbackFreshness::New { count: 1 });
    }

    #[test]
    fn coverage_degradation_alone_yields_no_content_freshness() {
        let baseline = WorkScopePrFeedbackBaseline {
            work_scope_id: crate::work_scope::WorkScopeId::parse("scope-1").unwrap(),
            repo_owner: "owner".to_string(),
            repo_name: "repo".to_string(),
            pr_number: 7,
            captured_at: "2026-01-01T00:00:00Z".to_string(),
            github_updated_at: Some("2026-01-01T00:00:00Z".to_string()),
            feedback_identities: vec!["IssueComment:1".to_string()],
            feedback_fingerprints: vec!["IssueComment:1::u::|old".to_string()],
        };
        let mut feedback = feedback_summary(vec![feedback_item("1", "old", None)]);
        feedback.coverage = vec![PrFeedbackCoverage {
            surface: PrFeedbackCoverageSurface::ReviewThreads,
            status: PrFeedbackCoverageStatus::Unavailable,
            detail: None,
        }];

        let freshness = feedback_freshness_from_baseline(&baseline, Some(&feedback));
        assert_eq!(freshness, None);
    }

    #[test]
    fn feedback_freshness_marks_existing_actionable_feedback_edits_as_edited() {
        let baseline = WorkScopePrFeedbackBaseline {
            work_scope_id: crate::work_scope::WorkScopeId::parse("scope-1").unwrap(),
            repo_owner: "owner".to_string(),
            repo_name: "repo".to_string(),
            pr_number: 7,
            captured_at: "2026-01-01T00:00:00Z".to_string(),
            github_updated_at: Some("2026-01-01T00:00:00Z".to_string()),
            feedback_identities: vec!["IssueComment:1".to_string()],
            feedback_fingerprints: vec!["IssueComment:1::u::|old".to_string()],
        };
        let feedback = feedback_summary(vec![feedback_item("1", "edited", None)]);

        let freshness = feedback_freshness_from_baseline(&baseline, Some(&feedback)).unwrap();
        assert_eq!(freshness, PrFeedbackFreshness::Edited { count: 1 });
    }

    #[test]
    fn resolved_only_transition_yields_no_freshness() {
        let baseline = WorkScopePrFeedbackBaseline {
            work_scope_id: crate::work_scope::WorkScopeId::parse("scope-1").unwrap(),
            repo_owner: "owner".to_string(),
            repo_name: "repo".to_string(),
            pr_number: 7,
            captured_at: "2026-01-01T00:00:00Z".to_string(),
            github_updated_at: Some("2026-01-01T00:00:00Z".to_string()),
            feedback_identities: vec!["IssueComment:1".to_string()],
            feedback_fingerprints: vec!["IssueComment:1::u::|body".to_string()],
        };
        let feedback = feedback_summary(vec![feedback_item("1", "body", Some(true))]);

        assert_eq!(
            feedback_freshness_from_baseline(&baseline, Some(&feedback)),
            None
        );
    }

    #[test]
    fn resolved_is_excluded_from_actionable_content_fingerprint() {
        let baseline = WorkScopePrFeedbackBaseline {
            work_scope_id: crate::work_scope::WorkScopeId::parse("scope-1").unwrap(),
            repo_owner: "owner".to_string(),
            repo_name: "repo".to_string(),
            pr_number: 7,
            captured_at: "2026-01-01T00:00:00Z".to_string(),
            github_updated_at: Some("2026-01-01T00:00:00Z".to_string()),
            feedback_identities: vec!["IssueComment:1".to_string()],
            feedback_fingerprints: vec!["IssueComment:1::u::|body".to_string()],
        };
        let feedback = feedback_summary(vec![feedback_item("1", "body", Some(false))]);

        assert_eq!(
            feedback_freshness_from_baseline(&baseline, Some(&feedback)),
            None
        );
    }

    #[test]
    fn legacy_resolution_fingerprint_still_matches_unchanged_actionable_feedback() {
        let baseline = WorkScopePrFeedbackBaseline {
            work_scope_id: crate::work_scope::WorkScopeId::parse("scope-1").unwrap(),
            repo_owner: "owner".to_string(),
            repo_name: "repo".to_string(),
            pr_number: 7,
            captured_at: "2026-01-01T00:00:00Z".to_string(),
            github_updated_at: Some("2026-01-01T00:00:00Z".to_string()),
            feedback_identities: vec!["IssueComment:1".to_string()],
            feedback_fingerprints: vec!["IssueComment:1::u:::false|body".to_string()],
        };
        let feedback = feedback_summary(vec![feedback_item("1", "body", Some(false))]);

        assert_eq!(
            feedback_freshness_from_baseline(&baseline, Some(&feedback)),
            None
        );
    }

    #[test]
    fn artifact_baseline_uses_only_actionable_feedback() {
        let artifact = PrAutoFixContextArtifact {
            manifest_version: ARTIFACT_VERSION,
            fetched_at: "2026-01-02T00:00:00Z".to_string(),
            repo_owner: "owner".to_string(),
            repo_name: "repo".to_string(),
            pr: PrArtifactMetadata {
                number: 7,
                title: "PR".to_string(),
                url: "https://example.test/pr/7".to_string(),
                state: "OPEN".to_string(),
                draft: false,
                base: "main".to_string(),
                head: "branch".to_string(),
                updated_at: Some("2026-01-02T00:00:00Z".to_string()),
            },
            checks: PrArtifactChecks {
                state: PrCheckState::Passing,
                summary: PrCheckSummary::default(),
                details: Vec::new(),
                log_snippets: Vec::new(),
            },
            feedback: feedback_summary(vec![
                feedback_item("1", "todo", None),
                feedback_item("2", "done", Some(true)),
            ]),
        };

        let baseline = artifact.baseline();
        assert_eq!(
            baseline.feedback_identities,
            vec!["IssueComment:1".to_string()]
        );
        assert_eq!(
            baseline.feedback_fingerprints,
            vec!["IssueComment:1::u::|todo".to_string()]
        );
    }

    #[test]
    fn artifact_deserialization_normalizes_legacy_reaction_coverage() {
        let value = serde_json::json!({
            "manifest_version": ARTIFACT_VERSION,
            "fetched_at": "now",
            "pr": {
                "number": 1,
                "title": "t",
                "url": "u",
                "state": "OPEN",
                "draft": false,
                "base": "main",
                "head": "feature",
                "updated_at": "now"
            },
            "checks": {
                "state": "passing",
                "summary": {
                    "passing": 0,
                    "pending": 0,
                    "failing": 0,
                    "skipped": 0,
                    "unknown": 0,
                    "failing_names": [],
                    "pending_names": []
                },
                "details": [],
                "log_snippets": []
            },
            "feedback": {
                "total": 1,
                "unresolved": 1,
                "items": [{
                    "id": "1",
                    "source": "issue_comment",
                    "author": "u",
                    "body": "todo"
                }],
                "coverage": [
                    { "surface": "issue_comments", "status": "fetched" },
                    { "surface": "issue_comment_reactions", "status": "fetched" },
                    { "surface": "review_comment_reactions", "status": "unavailable" },
                    { "surface": "review_summary_reactions", "status": "fetched" }
                ]
            }
        });
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("legacy-context.json");
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let artifact = read_pr_auto_fix_context_artifact(&path)
            .expect("legacy manifest-version-1 artifact should remain readable");

        assert_eq!(artifact.feedback.feedback_status, None);
        assert_eq!(
            artifact.feedback.coverage,
            vec![PrFeedbackCoverage {
                surface: PrFeedbackCoverageSurface::IssueComments,
                status: PrFeedbackCoverageStatus::Fetched,
                detail: None,
            }]
        );
        assert_eq!(
            artifact.baseline().feedback_identities,
            vec!["IssueComment:1".to_string()]
        );
    }

    #[test]
    fn no_feedback_to_compare_yields_no_freshness() {
        let baseline = WorkScopePrFeedbackBaseline {
            work_scope_id: crate::work_scope::WorkScopeId::parse("scope-1").unwrap(),
            repo_owner: "owner".to_string(),
            repo_name: "repo".to_string(),
            pr_number: 7,
            captured_at: "2026-01-01T00:00:00Z".to_string(),
            github_updated_at: Some("2026-01-01T00:00:00Z".to_string()),
            feedback_identities: vec!["IssueComment:1".to_string()],
            feedback_fingerprints: vec!["IssueComment:1::u::|old".to_string()],
        };
        assert_eq!(feedback_freshness_from_baseline(&baseline, None), None);
    }

    fn coverage_summary(coverage: Vec<PrFeedbackCoverage>) -> PrFeedbackSummary {
        PrFeedbackSummary {
            total: 0,
            unresolved: 0,
            feedback_status: Some(PrFeedbackStatus::Open),
            items: vec![],
            coverage,
        }
    }

    fn coverage(
        surface: PrFeedbackCoverageSurface,
        status: PrFeedbackCoverageStatus,
    ) -> PrFeedbackCoverage {
        PrFeedbackCoverage {
            surface,
            status,
            detail: None,
        }
    }

    #[test]
    fn coverage_health_flags_auth_over_transient() {
        let feedback = coverage_summary(vec![
            coverage(
                PrFeedbackCoverageSurface::IssueComments,
                PrFeedbackCoverageStatus::Unavailable,
            ),
            coverage(
                PrFeedbackCoverageSurface::ReviewThreads,
                PrFeedbackCoverageStatus::AuthFailed,
            ),
        ]);
        assert_eq!(
            coverage_health(&feedback),
            Some(PrFeedbackCoverageHealth::AuthRequired {
                surfaces: vec![PrFeedbackCoverageSurface::ReviewThreads],
            })
        );
    }

    #[test]
    fn coverage_health_reports_incomplete_for_transient_only() {
        let feedback = coverage_summary(vec![
            coverage(
                PrFeedbackCoverageSurface::IssueComments,
                PrFeedbackCoverageStatus::Fetched,
            ),
            coverage(
                PrFeedbackCoverageSurface::ReviewThreads,
                PrFeedbackCoverageStatus::Unavailable,
            ),
        ]);
        assert_eq!(
            coverage_health(&feedback),
            Some(PrFeedbackCoverageHealth::Incomplete {
                surfaces: vec![PrFeedbackCoverageSurface::ReviewThreads],
            })
        );
    }

    #[test]
    fn coverage_health_none_when_all_fetched() {
        let feedback = coverage_summary(vec![coverage(
            PrFeedbackCoverageSurface::IssueComments,
            PrFeedbackCoverageStatus::Fetched,
        )]);
        assert_eq!(coverage_health(&feedback), None);
    }

    #[cfg(unix)]
    #[test]
    fn context_writes_typed_artifact_and_no_push_prompt() {
        let temp = fixture_repo();
        let gh = FakeGh {
            prs: Ok(vec![pr(7, "OPEN", false, "2026-01-01")]),
            checks: Ok(vec![check("test", "FAILURE", "fail")]),
            repo: Ok(repo()),
            issue_comments: Ok(vec![]),
            review_comments: Ok(vec![]),
            review_summaries: Ok(vec![]),
            review_threads: Ok(vec![GhReviewThread {
                id: Some("PRRT_resolved".to_string()),
                is_resolved: true,
                path: Some("src/lib.rs".to_string()),
                comments: GhReviewThreadComments {
                    nodes: vec![GhReviewThreadComment {
                        id: Some("resolved-comment".to_string()),
                        body: "already fixed".to_string(),
                        url: Some("https://example.test/resolved".to_string()),
                        created_at: Some("2026-01-01T00:00:00Z".to_string()),
                        author: Some(GhGraphqlAuthor {
                            login: "reviewer".to_string(),
                        }),
                    }],
                },
            }]),
            ..FakeGh::default()
        };
        let response = capture_pr_auto_fix_context_for_branch_with_client(
            temp.path(),
            "branch",
            &gh,
            phoenix_core::llm_language::LlmLanguage::PhoenixNative,
        )
        .unwrap()
        .response;
        assert_eq!(
            response.message,
            phoenix_core::llm_language::pr_auto_fix_instruction(
                phoenix_core::llm_language::LlmLanguage::PhoenixNative,
                &response.artifact_path,
            )
        );
        assert!(response
            .message
            .contains(&format!("`{}`", response.artifact_path)));
        assert!(!response.message.to_lowercase().contains("push"));
        let artifact: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(temp.path().join(&response.artifact_path)).unwrap(),
        )
        .unwrap();
        assert!(
            response.artifact_path.contains("pr-owner--repo-")
                && response.artifact_path.contains("-7-")
        );
        assert_eq!(artifact["manifest_version"], ARTIFACT_VERSION);
        assert_eq!(artifact["pr"]["number"], 7);
        assert_eq!(
            artifact["checks"]["log_snippets"][0]["snippet"],
            "failure log"
        );
        assert!(artifact["feedback"]["coverage"].is_array());
        assert_eq!(artifact["feedback"]["total"], 0);
        assert_eq!(artifact["feedback"]["unresolved"], 0);
        assert_eq!(artifact["feedback"]["items"].as_array().unwrap().len(), 0);
        assert_eq!(
            std::fs::read_dir(temp.path().join(".phoenix/pr-context"))
                .unwrap()
                .count(),
            1,
            "successful publication leaves no temporary artifact behind"
        );
    }

    #[test]
    fn log_snippet_truncates_on_utf8_boundary() {
        let snippet = limit_log_snippet(PrCheckLogSnippet {
            check_name: "unicode".to_string(),
            source: PrCheckLogSource::CheckUrl,
            url: None,
            snippet: format!("{}é", "x".repeat(LOG_SNIPPET_LIMIT - 1)),
            truncated: false,
        });
        assert!(snippet.truncated);
        assert_eq!(snippet.snippet.len(), LOG_SNIPPET_LIMIT - 1);
        assert!(snippet.snippet.is_char_boundary(snippet.snippet.len()));
    }

    fn fixture_git_repo() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        run_git(temp.path(), &["init", "-q"]).unwrap();
        run_git(temp.path(), &["config", "user.email", "test@example.com"]).unwrap();
        run_git(temp.path(), &["config", "user.name", "Fixture"]).unwrap();
        temp
    }

    fn fixture_repo_without_pr_context_ignore() -> tempfile::TempDir {
        let temp = fixture_git_repo();
        std::fs::write(
            temp.path().join(".gitignore"),
            "!.phoenix/\n!.phoenix/pr-context/\n!.phoenix/pr-context/*\n",
        )
        .unwrap();
        temp
    }

    fn fixture_repo() -> tempfile::TempDir {
        let temp = fixture_git_repo();
        std::fs::write(temp.path().join(".gitignore"), ".phoenix/pr-context/\n").unwrap();
        temp
    }

    fn fixture_repo_ignoring_json_files() -> tempfile::TempDir {
        let temp = fixture_git_repo();
        std::fs::write(
            temp.path().join(".gitignore"),
            ".phoenix/pr-context/*.json\n",
        )
        .unwrap();
        temp
    }

    #[test]
    fn repository_identity_validation_rejects_uncertain_values() {
        for (owner, name, number) in [
            ("", "repo", 1),
            ("owner", "", 1),
            ("owner/x", "repo", 1),
            ("owner", "repo", 0),
        ] {
            assert!(!valid_pr_repository_identity(&GhPrTarget {
                repo_owner: owner.to_string(),
                repo_name: name.to_string(),
                pr_number: number,
            }));
        }
        assert!(valid_pr_repository_identity(&GhPrTarget {
            repo_owner: "owner-name".to_string(),
            repo_name: "repo.name".to_string(),
            pr_number: 1,
        }));
    }

    #[test]
    fn artifact_guard_accepts_exact_ignored_untracked_path() {
        let temp = fixture_repo();
        let relative = ".phoenix/pr-context/pr-owner--repo-7-2026-01-01T00-00-00-000Z.json";
        ensure_pr_context_destination_safe(temp.path(), relative).unwrap();
    }

    #[test]
    fn artifact_guard_rejects_not_ignored_tracked_and_symlink_destinations() {
        let temp = fixture_repo_without_pr_context_ignore();
        let relative = ".phoenix/pr-context/pr-owner--repo-7-2026-01-01.json";
        assert!(ensure_pr_context_destination_safe(temp.path(), relative)
            .expect_err("expected an error")
            .to_string()
            .contains("not already ignored"));

        std::fs::write(temp.path().join(".gitignore"), ".phoenix/pr-context/\n").unwrap();
        std::fs::create_dir_all(temp.path().join(".phoenix/pr-context")).unwrap();
        std::fs::write(temp.path().join(relative), "existing").unwrap();
        run_git(temp.path(), &["add", "-f", relative]).unwrap();
        assert!(ensure_pr_context_destination_safe(temp.path(), relative)
            .expect_err("expected an error")
            .to_string()
            .contains("tracked by Git"));
    }

    #[cfg(unix)]
    #[test]
    fn publication_supports_an_ignored_repository_subdirectory() {
        let temp = fixture_repo();
        let subdir = temp.path().join("subdir");
        std::fs::create_dir(&subdir).unwrap();
        std::fs::write(subdir.join(".gitignore"), ".phoenix/pr-context/\n").unwrap();
        let relative = ".phoenix/pr-context/pr-subdir.json";
        create_pr_context_artifact_secure(&subdir, relative, b"complete").unwrap();
        assert_eq!(std::fs::read(subdir.join(relative)).unwrap(), b"complete");
    }

    #[cfg(unix)]
    #[test]
    fn rejected_temporary_path_creates_no_directory() {
        let temp = fixture_git_repo();
        let relative = ".phoenix/pr-context/pr-owner--repo-7-2026-01-01.json";
        std::fs::write(temp.path().join(".gitignore"), format!("/{relative}\n")).unwrap();
        let error =
            create_pr_context_artifact_secure(temp.path(), relative, b"complete").unwrap_err();
        assert!(error.to_string().contains("not already ignored"));
        assert!(!temp.path().join(".phoenix").exists());
    }

    #[cfg(unix)]
    #[test]
    fn publication_preserves_prior_context_files() {
        let temp = fixture_repo();
        let dir = temp.path().join(".phoenix/pr-context");
        std::fs::create_dir_all(&dir).unwrap();
        for n in 0..5 {
            std::fs::write(dir.join(format!("pr-old-{n}.json")), b"old").unwrap();
        }
        create_pr_context_artifact_secure(temp.path(), ".phoenix/pr-context/pr-new.json", b"new")
            .unwrap();
        for n in 0..5 {
            assert_eq!(
                std::fs::read(dir.join(format!("pr-old-{n}.json"))).unwrap(),
                b"old"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_publishers_leave_one_complete_artifact() {
        let temp = fixture_repo();
        let relative = ".phoenix/pr-context/pr-concurrent.json";
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let handles: Vec<_> = [b"first".as_slice(), b"second".as_slice()]
                .into_iter()
                .map(|body| {
                    let barrier = &barrier;
                    let root = temp.path();
                    scope.spawn(move || {
                        create_pr_context_artifact_with_hook(root, relative, body, |_, _| {
                            barrier.wait();
                        })
                    })
                })
                .collect();
            let outcomes: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
        });
        let dir = temp.path().join(".phoenix/pr-context");
        let content = std::fs::read(temp.path().join(relative)).unwrap();
        assert!(content == b"first" || content == b"second");
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn substituted_temporary_artifact_is_not_accepted_or_removed() {
        let temp = fixture_repo();
        let relative = ".phoenix/pr-context/pr-substitution.json";
        let result = create_pr_context_artifact_with_hook(
            temp.path(),
            relative,
            b"expected",
            |dir, name| {
                std::fs::rename(dir.join(name), dir.join("original.json")).unwrap();
                std::fs::write(dir.join(name), b"foreign").unwrap();
            },
        );
        assert!(result.unwrap_err().to_string().contains("identity changed"));
        let dir = temp.path().join(".phoenix/pr-context");
        assert_eq!(
            std::fs::read(dir.join("original.json")).unwrap(),
            b"expected"
        );
        assert!(!dir.join("pr-substitution.json").exists());
        assert!(std::fs::read_dir(&dir).unwrap().any(|entry| {
            let entry = entry.unwrap();
            entry.file_name().to_string_lossy().contains("temporary-")
                && std::fs::read(entry.path()).unwrap() == b"foreign"
        }));
    }

    #[cfg(unix)]
    #[test]
    fn temporary_json_path_is_guarded_by_narrow_ignore_rule_before_publication() {
        let temp = fixture_repo_ignoring_json_files();
        let relative = ".phoenix/pr-context/pr-owner--repo-7-2026-01-01.json";
        create_pr_context_artifact_secure(temp.path(), relative, b"complete").unwrap();
        assert_eq!(
            std::fs::read(temp.path().join(relative)).unwrap(),
            b"complete"
        );
        assert_eq!(
            std::fs::read_dir(temp.path().join(".phoenix/pr-context"))
                .unwrap()
                .count(),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_worktree_argument_is_resolved_before_descriptor_writes() {
        let temp = fixture_repo();
        let parent = tempfile::tempdir().unwrap();
        let alias = parent.path().join("worktree-alias");
        std::os::unix::fs::symlink(temp.path(), &alias).unwrap();
        let relative = ".phoenix/pr-context/pr-owner--repo-7-2026-01-01.json";
        create_pr_context_artifact_secure(&alias, relative, b"resolved root").unwrap();
        assert_eq!(
            std::fs::read(temp.path().join(relative)).unwrap(),
            b"resolved root"
        );
        assert!(!parent.path().join(".phoenix").exists());
    }

    #[test]
    fn capture_refuses_unignored_destination_without_changing_fixture() {
        let temp = fixture_repo_without_pr_context_ignore();
        let before = run_git(temp.path(), &["status", "--porcelain"]).unwrap();
        let gh = FakeGh {
            prs: Ok(vec![pr(7, "OPEN", false, "2026-01-01")]),
            repo: Ok(repo()),
            ..FakeGh::default()
        };
        let Err(error) = capture_pr_auto_fix_context_for_pr_item(
            temp.path(),
            &gh_pr_target(&repo(), 7),
            pr(7, "OPEN", false, "2026-01-01"),
            &gh,
            phoenix_core::llm_language::LlmLanguage::PhoenixNative,
        ) else {
            panic!("expected an error")
        };
        assert!(error.to_string().contains("not already ignored"));
        assert!(!temp.path().join(".phoenix").exists());
        assert_eq!(
            run_git(temp.path(), &["status", "--porcelain"]).unwrap(),
            before
        );
    }

    #[cfg(unix)]
    #[test]
    fn capture_rejects_symlinked_context_parent_without_mutating_target() {
        let temp = fixture_repo();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), temp.path().join(".phoenix")).unwrap();
        let before = std::fs::read_dir(outside.path()).unwrap().count();
        let gh = FakeGh {
            prs: Ok(vec![pr(7, "OPEN", false, "2026-01-01")]),
            repo: Ok(repo()),
            ..FakeGh::default()
        };

        let Err(error) = capture_pr_auto_fix_context_for_pr_item(
            temp.path(),
            &gh_pr_target(&repo(), 7),
            pr(7, "OPEN", false, "2026-01-01"),
            &gh,
            phoenix_core::llm_language::LlmLanguage::PhoenixNative,
        ) else {
            panic!("expected an error")
        };

        assert!(error.to_string().contains("symbolic link"));
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), before);
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn same_name_collision_preserves_existing_ignored_artifact() {
        let temp = fixture_repo();
        let relative = ".phoenix/pr-context/pr-owner--repo-7-2026-01-01.json";
        let path = temp.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "original").unwrap();
        let error = create_pr_context_artifact_secure(temp.path(), relative, b"replacement")
            .expect_err("expected an error");
        assert!(error
            .to_string()
            .contains("already exists; it was left unchanged"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
        assert_eq!(
            std::fs::read_dir(temp.path().join(".phoenix/pr-context"))
                .unwrap()
                .count(),
            1,
            "failed publication removes its own temporary entry"
        );
    }

    #[cfg(not(unix))]
    #[test]
    fn unsupported_platform_refuses_before_creating_context_directories() {
        let temp = fixture_repo();
        let error = create_pr_context_artifact_secure(
            temp.path(),
            ".phoenix/pr-context/pr-owner--repo-7-2026-01-01.json",
            b"complete artifact",
        )
        .expect_err("expected an error");
        assert!(error.to_string().contains("unavailable on this platform"));
        assert!(!temp.path().join(".phoenix").exists());
    }

    #[test]
    fn artifact_guard_rejects_linked_parent_and_unsafe_paths() {
        let temp = fixture_repo();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(temp.path(), temp.path().join(".phoenix")).unwrap();
            let err = ensure_pr_context_destination_safe(
                temp.path(),
                ".phoenix/pr-context/pr-owner--repo-7-2026-01-01.json",
            )
            .expect_err("expected an error");
            assert!(err.to_string().contains("symbolic link"));
        }
        assert!(ensure_pr_context_destination_safe(temp.path(), "../escape.json").is_err());

        #[cfg(unix)]
        {
            let final_link = fixture_repo();

            std::fs::create_dir_all(final_link.path().join(".phoenix/pr-context")).unwrap();
            let relative = ".phoenix/pr-context/pr-owner--repo-7-2026-01-01.json";
            std::os::unix::fs::symlink(
                final_link.path().join("outside"),
                final_link.path().join(relative),
            )
            .unwrap();
            assert!(
                ensure_pr_context_destination_safe(final_link.path(), relative)
                    .expect_err("expected an error")
                    .to_string()
                    .contains("symbolic link")
            );
        }
    }

    #[test]
    fn unavailable_reason_messages_are_human_readable() {
        assert_eq!(
            unavailable_reason_message(&PrUnavailableReason::NotAuthenticated),
            "GitHub CLI is not authenticated"
        );
    }

    #[test]
    fn non_open_auto_fix_error_carries_observations() {
        let temp = fixture_repo();
        let gh = FakeGh {
            prs: Ok(vec![pr(7, "MERGED", false, "2026-01-01")]),
            repo: Ok(repo()),
            ..FakeGh::default()
        };
        let err = capture_pr_auto_fix_context_for_branch_with_client(
            temp.path(),
            "branch",
            &gh,
            phoenix_core::llm_language::LlmLanguage::PhoenixNative,
        )
        .expect_err("expected an error");
        match err {
            PrMonitorError::BadRequestWithObservations {
                message,
                observations,
            } => {
                assert!(message.contains("Auto-fix is only available"));
                assert_eq!(observations.len(), 1);
                assert_eq!(observations[0].pr_number, 7);
                assert_eq!(observations[0].state, "MERGED");
            }
            other @ (PrMonitorError::BadRequest(_) | PrMonitorError::Internal(_)) => {
                panic!("expected observations on non-open error, got {other:?}")
            }
        }
        assert!(!temp.path().join(".phoenix/pr-context").exists());
    }

    #[test]
    fn context_failure_writes_no_artifact() {
        let temp = fixture_repo();
        let gh = FakeGh {
            prs: Ok(vec![]),
            ..FakeGh::default()
        };
        let err = capture_pr_auto_fix_context_for_branch_with_client(
            temp.path(),
            "branch",
            &gh,
            phoenix_core::llm_language::LlmLanguage::PhoenixNative,
        )
        .expect_err("expected an error");
        assert!(matches!(err, PrMonitorError::BadRequest(_)));
        assert!(!temp.path().join(".phoenix/pr-context").exists());
    }

    #[test]
    fn parses_github_actions_job_url() {
        assert_eq!(
            parse_actions_job_url(
                "https://github.com/owner/repo/actions/runs/27487410933/job/81246192119"
            ),
            Some(("27487410933".to_string(), "81246192119".to_string()))
        );
        // Trailing query/fragment on the job id is tolerated.
        assert_eq!(
            parse_actions_job_url(
                "https://github.com/o/r/actions/runs/1/job/2?check_suite_focus=true"
            ),
            Some(("1".to_string(), "2".to_string()))
        );
        // GitHub also documents the plural `jobs` segment.
        assert_eq!(
            parse_actions_job_url("https://github.com/o/r/actions/runs/3/jobs/4"),
            Some(("3".to_string(), "4".to_string()))
        );
        // ...and a job URL without the `/actions` prefix.
        assert_eq!(
            parse_actions_job_url("https://github.com/o/r/runs/5/jobs/6"),
            Some(("5".to_string(), "6".to_string()))
        );
    }

    #[test]
    fn rejects_non_actions_job_urls() {
        // Workflow-run URL without a /job/ segment.
        assert_eq!(
            parse_actions_job_url("https://github.com/owner/repo/actions/runs/27487410933"),
            None
        );
        // A third-party CI check URL.
        assert_eq!(
            parse_actions_job_url("https://app.circleci.com/pipelines/github/o/r/42"),
            None
        );
        // Non-numeric ids.
        assert_eq!(
            parse_actions_job_url("https://github.com/o/r/actions/runs/abc/job/def"),
            None
        );
    }

    #[test]
    fn tail_log_snippet_keeps_the_end_when_oversized() {
        let log = format!("{}TAIL-MARKER", "x".repeat(LOG_SNIPPET_LIMIT));
        let snippet = tail_log_snippet("clippy".to_string(), "https://u".to_string(), &log);
        assert_eq!(snippet.source, PrCheckLogSource::GhActionsLog);
        assert!(snippet.truncated);
        assert!(snippet.snippet.len() <= LOG_SNIPPET_LIMIT);
        assert!(
            snippet.snippet.ends_with("TAIL-MARKER"),
            "tail must preserve the end of the log where failures surface"
        );
    }

    #[test]
    fn tail_log_snippet_passes_short_logs_through_untruncated() {
        let snippet = tail_log_snippet(
            "clippy".to_string(),
            "https://u".to_string(),
            "  short log  ",
        );
        assert!(!snippet.truncated);
        assert_eq!(snippet.snippet, "short log");
        assert_eq!(snippet.source, PrCheckLogSource::GhActionsLog);
    }
}
