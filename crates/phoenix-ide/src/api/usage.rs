//! Usage analytics endpoints.
//!
//! Serves `GET /api/usage` (the aggregate dashboard) and
//! `GET /api/usage/conversation/:id` (per-conversation drill-down). Both are
//! computed from the `turn_usage` table, which records token counts and the
//! model per LLM turn. Monetary cost is derived at presentation time from the
//! model id stored with each token row; it is not persisted.
//!
//! Token counts cross the wire as `f64` rather than `u64`: every realistic
//! count is well under 2^53, so the value is exact, and the UI gets plain
//! `number`s for charting instead of `bigint`.

// Token counts cross the wire as f64 (see module docs); every count is < 2^53,
// so the i64/usize -> f64 casts here are exact, not lossy.
#![allow(clippy::cast_precision_loss)]

use super::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use chrono::Duration;
use phoenix_core::builtin_models::{BuiltinModelId, RetiredModelId};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use ts_rs::TS;

/// Estimated USD cost for a token aggregate. `estimated_usd` includes only rows
/// with known pricing; callers must show `pricing_known == false` / non-zero
/// `unknown_turns` so unpriced models are not mistaken for free usage.
#[derive(Debug, Clone, Copy, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct CostSummary {
    pub estimated_usd: f64,
    pub pricing_known: bool,
    pub unknown_turns: f64,
}

impl Default for CostSummary {
    fn default() -> Self {
        Self {
            estimated_usd: 0.0,
            pricing_known: true,
            unknown_turns: 0.0,
        }
    }
}

impl CostSummary {
    fn add_known(&mut self, usd: f64) {
        self.estimated_usd += usd;
    }

    fn add_unknown(&mut self, turns: i64) {
        self.unknown_turns += turns as f64;
    }

    fn finish(&mut self) {
        self.pricing_known = self.unknown_turns == 0.0;
    }
}

/// Estimated per-category USD cost for one turn. Category fields are `None`
/// when the turn's model has no known pricing.
#[derive(Debug, Clone, Copy, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct TurnCost {
    pub input_usd: Option<f64>,
    pub output_usd: Option<f64>,
    pub cache_write_usd: Option<f64>,
    pub cache_read_usd: Option<f64>,
    pub total_usd: Option<f64>,
    pub pricing_known: bool,
}

/// USD prices per 1M tokens for the token classes emitted by Phoenix.
#[derive(Debug, Clone, Copy)]
struct ModelPricing {
    input: f64,
    output: f64,
    cache_write: f64,
    cache_read: f64,
}

impl ModelPricing {
    fn cost(self, input: i64, output: i64, cache_write: i64, cache_read: i64) -> TurnCost {
        let input_usd = tokens_to_usd(input, self.input);
        let output_usd = tokens_to_usd(output, self.output);
        let cache_write_usd = tokens_to_usd(cache_write, self.cache_write);
        let cache_read_usd = tokens_to_usd(cache_read, self.cache_read);
        TurnCost {
            input_usd: Some(input_usd),
            output_usd: Some(output_usd),
            cache_write_usd: Some(cache_write_usd),
            cache_read_usd: Some(cache_read_usd),
            total_usd: Some(input_usd + output_usd + cache_write_usd + cache_read_usd),
            pricing_known: true,
        }
    }
}

fn tokens_to_usd(tokens: i64, usd_per_million: f64) -> f64 {
    (tokens as f64 / 1_000_000.0) * usd_per_million
}

fn unknown_turn_cost() -> TurnCost {
    TurnCost {
        input_usd: None,
        output_usd: None,
        cache_write_usd: None,
        cache_read_usd: None,
        total_usd: None,
        pricing_known: false,
    }
}

const fn price(input: f64, output: f64, cache_write: f64, cache_read: f64) -> ModelPricing {
    ModelPricing {
        input,
        output,
        cache_write,
        cache_read,
    }
}

/// Built-in model pricing. `None` means Phoenix has no verified price for
/// that model, so its turns report unknown cost rather than zero.
const fn builtin_pricing(model: BuiltinModelId) -> Option<ModelPricing> {
    match model {
        BuiltinModelId::ClaudeOpus55 => Some(price(4.00, 20.00, 5.00, 0.20)),
        BuiltinModelId::ClaudeSonnet55 => Some(price(2.00, 10.00, 2.50, 0.20)),
        BuiltinModelId::Mock => Some(price(0.0, 0.0, 0.0, 0.0)),
        BuiltinModelId::ClaudeFable52
        | BuiltinModelId::ClaudeHaiku55
        | BuiltinModelId::GoogleGemini4Neon
        | BuiltinModelId::GoogleGemini4Hydrogen
        | BuiltinModelId::GoogleGemini4Carbon
        | BuiltinModelId::GoogleGemini4Argon
        | BuiltinModelId::GoogleGemini38Flash
        | BuiltinModelId::GoogleGeminiHelium
        | BuiltinModelId::Gpt63Astra
        | BuiltinModelId::Gpt62Astra
        | BuiltinModelId::Gpt62Sol
        | BuiltinModelId::Gpt61Terra
        | BuiltinModelId::Gpt6Luna => None,
    }
}

/// Pricing for retired built-ins, kept because historical turns retain their
/// original model identity.
const fn retired_pricing(model: RetiredModelId) -> Option<ModelPricing> {
    match model {
        RetiredModelId::ClaudeOpus46
        | RetiredModelId::ClaudeOpus47
        | RetiredModelId::ClaudeOpus48 => Some(price(15.00, 75.00, 18.75, 1.50)),
        RetiredModelId::ClaudeSonnet5 => Some(price(2.00, 10.00, 2.50, 0.20)),
        RetiredModelId::ClaudeSonnet46 => Some(price(3.00, 15.00, 3.75, 0.30)),
        RetiredModelId::ClaudeHaiku45 => Some(price(0.80, 4.00, 1.00, 0.08)),
        RetiredModelId::Gpt56Sol => Some(price(5.00, 30.00, 6.25, 0.50)),
        RetiredModelId::Gpt56Terra => Some(price(2.50, 15.00, 3.125, 0.25)),
        RetiredModelId::Gpt56Luna => Some(price(1.00, 6.00, 1.25, 0.10)),
        RetiredModelId::Gpt55 => Some(price(5.00, 30.00, 5.00, 0.50)),
        RetiredModelId::Gpt54 => Some(price(2.50, 15.00, 2.50, 0.25)),
        RetiredModelId::Gpt54Mini => Some(price(0.75, 4.50, 0.75, 0.075)),
        RetiredModelId::Gpt53Codex => Some(price(1.25, 10.00, 1.25, 0.125)),
        RetiredModelId::Gpt6Astra | RetiredModelId::Gpt6Sol | RetiredModelId::Gpt61Sol => None,
    }
}

fn model_pricing(model: &str) -> Option<ModelPricing> {
    if let Some(builtin) = BuiltinModelId::from_id(model) {
        builtin_pricing(builtin)
    } else {
        RetiredModelId::from_id(model).and_then(retired_pricing)
    }
}

#[cfg(test)]
pub(crate) fn calculate_turn_cost(
    model: &str,
    input: i64,
    output: i64,
    cache_write: i64,
    cache_read: i64,
) -> TurnCost {
    model_pricing(model).map_or_else(unknown_turn_cost, |p| {
        p.cost(input, output, cache_write, cache_read)
    })
}

pub(crate) fn calculate_turn_cost_for_tier(
    model: &str,
    service_tier: phoenix_core::domain::llm_types::ServiceTier,
    input: i64,
    output: i64,
    cache_write: i64,
    cache_read: i64,
) -> TurnCost {
    model_pricing(model).map_or_else(unknown_turn_cost, |mut pricing| {
        if BuiltinModelId::from_id(model) == Some(BuiltinModelId::ClaudeOpus55)
            && service_tier == phoenix_core::domain::llm_types::ServiceTier::Fast
        {
            pricing.input *= 2.0;
            pricing.output *= 2.0;
            pricing.cache_write *= 2.0;
            pricing.cache_read *= 2.0;
        }
        pricing.cost(input, output, cache_write, cache_read)
    })
}

fn add_cost(summary: &mut CostSummary, cost: TurnCost, turns: i64) {
    if let Some(usd) = cost.total_usd {
        summary.add_known(usd);
    } else {
        summary.add_unknown(turns);
    }
}

/// Aggregated token counts, turn count, and derived estimated cost for one
/// scope (a day, a model, a provider, a project, a conversation, or a rolling window).
#[derive(Debug, Clone, Default, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct Totals {
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub cache_write_tokens: f64,
    pub cache_read_tokens: f64,
    pub total_tokens: f64,
    pub turns: f64,
    pub cost: CostSummary,
}

impl Totals {
    fn add(&mut self, input: i64, output: i64, cw: i64, cr: i64, turns: i64, cost: TurnCost) {
        self.input_tokens += input as f64;
        self.output_tokens += output as f64;
        self.cache_write_tokens += cw as f64;
        self.cache_read_tokens += cr as f64;
        self.total_tokens += (input + output + cw + cr) as f64;
        self.turns += turns as f64;
        add_cost(&mut self.cost, cost, turns);
    }

    fn finish_cost(&mut self) {
        self.cost.finish();
    }
}

/// Token usage for the four rolling windows (UTC). `all` is unbounded.
#[derive(Debug, Clone, Default, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct UsageWindows {
    pub today: Totals,
    pub week: Totals,
    pub month: Totals,
    pub all: Totals,
}

/// One day of the timeseries. `day` is a UTC `YYYY-MM-DD`.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct DailyUsage {
    pub day: String,
    pub totals: Totals,
}

/// Per-model rollup. `provider` is resolved from the model registry.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct ModelUsage {
    pub model: String,
    pub provider: String,
    pub totals: Totals,
}

/// Per-provider rollup (provider resolved from the model registry).
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct ProviderUsage {
    pub provider: String,
    pub totals: Totals,
}

/// Per-project rollup. `project_id` is `None` for conversations not attached to
/// a project.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct ProjectUsage {
    pub project_id: Option<String>,
    pub totals: Totals,
}

/// One conversation in the per-conversation list. `label` is the best available
/// human name (title, else slug, else id). `worktree` is extracted from the
/// conversation mode when present.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct ConversationUsageRow {
    pub root_conversation_id: String,
    pub label: String,
    pub slug: Option<String>,
    pub project_id: Option<String>,
    pub worktree: Option<String>,
    pub started_at: String,
    pub totals: Totals,
}

/// One bucket of the tokens-per-turn histogram. `[lo, hi)` token range; `hi` is
/// `None` for the open-ended top bucket.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct HistogramBucket {
    pub lo: f64,
    pub hi: Option<f64>,
    pub count: f64,
}

#[derive(Debug, Clone, Copy, Serialize, TS, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum TtftAttemptScope {
    FirstAttempt,
    Retry,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
#[allow(clippy::struct_field_names)]
pub struct TtftPercentiles {
    pub p50_ms: Option<f64>,
    pub p75_ms: Option<f64>,
    pub p90_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct TtftThresholdStat {
    pub threshold_ms: f64,
    pub exceeded_count: f64,
    pub exceeded_rate: Option<f64>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct TtftSummaryRow {
    pub attempt_scope: TtftAttemptScope,
    pub provider: String,
    pub model: Option<String>,
    pub transport: Option<String>,
    pub sample_count: f64,
    pub no_token_success_count: f64,
    pub cancellation_count: f64,
    pub error_count: f64,
    pub percentiles: TtftPercentiles,
    pub thresholds: Vec<TtftThresholdStat>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct DailyTtftTrendRow {
    pub day: String,
    pub attempt_scope: TtftAttemptScope,
    pub sample_count: f64,
    pub no_token_success_count: f64,
    pub cancellation_count: f64,
    pub error_count: f64,
    pub percentiles: TtftPercentiles,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct TtftWindowSummary {
    pub window_days: f64,
    pub sample_count: f64,
    pub no_token_success_count: f64,
    pub cancellation_count: f64,
    pub error_count: f64,
    pub provider_rows: Vec<TtftSummaryRow>,
    pub grouped_rows: Vec<TtftSummaryRow>,
    pub daily_trend: Vec<DailyTtftTrendRow>,
}

/// The full `/api/usage` payload.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct UsageOverview {
    pub generated_at: String,
    pub windows: UsageWindows,
    pub daily: Vec<DailyUsage>,
    pub by_model: Vec<ModelUsage>,
    pub by_provider: Vec<ProviderUsage>,
    pub by_project: Vec<ProjectUsage>,
    pub conversations: Vec<ConversationUsageRow>,
    pub turn_token_histogram: Vec<HistogramBucket>,
    pub ttft: TtftWindowSummary,
    pub capacity: CapacityDiagnostics,
}

/// Bounded recent capacity plans; all aggregates describe this sample only.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct CapacityDiagnostics {
    pub sample_limit: u32,
    pub local_refusals: u32,
    pub comparable_input_count: u32,
    pub mean_local_prediction_error_tokens: Option<f64>,
    pub recent: Vec<CapacityDiagnostic>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct CapacityDiagnostic {
    pub plan: phoenix_core::domain::request_capacity::RequestCapacityPlan,
    pub created_at: String,
    pub retained_input_tokens: u32,
    pub input_occupancy: Option<f64>,
    pub count_is_estimated: bool,
    pub local_prediction_error_tokens: Option<f64>,
    pub provider_count_error_tokens: Option<f64>,
    pub attempt_status: CapacityAttemptStatus,
    pub attempt: Option<CapacityProviderAttempt>,
    pub usage: Option<CapacityObservedUsage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum CapacityAttemptStatus {
    NotDispatched,
    Observed,
    Unknown,
}

fn capacity_attempt_status(
    kind: phoenix_core::domain::request_capacity::RequestPlanKind,
    outcome: phoenix_core::domain::request_capacity::RequestPlanOutcome,
    metrics: bool,
    usage: bool,
) -> CapacityAttemptStatus {
    if metrics || usage {
        CapacityAttemptStatus::Observed
    } else if kind == phoenix_core::domain::request_capacity::RequestPlanKind::SuccessorProjection
        || outcome != phoenix_core::domain::request_capacity::RequestPlanOutcome::Ready
    {
        CapacityAttemptStatus::NotDispatched
    } else {
        CapacityAttemptStatus::Unknown
    }
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct CapacityProviderAttempt {
    pub outcome: String,
    pub provider: String,
    pub duration_ms: f64,
    pub ttft_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
#[allow(clippy::struct_field_names)] // token units are part of the public usage contract
pub struct CapacityObservedUsage {
    pub input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
    pub cache_write_tokens: Option<f64>,
    pub cache_read_tokens: Option<f64>,
}

fn capacity_diagnostics(rows: Vec<phoenix_db::CapacityDiagnosticRow>) -> CapacityDiagnostics {
    let recent: Vec<_> = rows
        .into_iter()
        .map(|row| {
            let retained_input_tokens = row.plan.retained_input_tokens();
            let local_prediction_error_tokens = row
                .actual_input_tokens
                .map(|actual| f64::from(row.plan.local_prediction_tokens) - actual as f64);
            let provider_count_error_tokens = row
                .actual_input_tokens
                .zip(row.plan.provider_input_tokens)
                .map(|(actual, predicted)| f64::from(predicted) - actual as f64);
            let count_is_estimated = row.plan.count_is_estimated();
            let input_occupancy = (row.plan.context_window_tokens > 0).then(|| {
                f64::from(retained_input_tokens) / f64::from(row.plan.context_window_tokens)
            });
            let attempt_status = capacity_attempt_status(
                row.plan.kind,
                row.plan.outcome,
                row.attempt_outcome.is_some(),
                row.usage_recorded,
            );
            CapacityDiagnostic {
                attempt_status,
                plan: row.plan,
                created_at: row.created_at,
                retained_input_tokens,
                input_occupancy,
                count_is_estimated,
                local_prediction_error_tokens,
                provider_count_error_tokens,
                attempt: row.attempt_outcome.map(|outcome| CapacityProviderAttempt {
                    outcome,
                    provider: row.provider.expect("metrics row has provider"),
                    duration_ms: row.provider_duration_ms.expect("metrics row has duration") as f64,
                    ttft_ms: row.provider_ttft_ms.map(|v| v as f64),
                }),
                usage: row.usage_recorded.then_some(CapacityObservedUsage {
                    input_tokens: row.actual_input_tokens.map(|v| v as f64),
                    output_tokens: row.actual_output_tokens.map(|v| v as f64),
                    cache_write_tokens: row.cache_write_tokens.map(|v| v as f64),
                    cache_read_tokens: row.cache_read_tokens.map(|v| v as f64),
                }),
            }
        })
        .collect();
    let errors: Vec<_> = recent
        .iter()
        .filter_map(|row| row.local_prediction_error_tokens)
        .collect();
    CapacityDiagnostics {
        sample_limit: 200,
        local_refusals: u32::try_from(
            recent
                .iter()
                .filter(|row| {
                    row.plan.outcome
                        != phoenix_core::domain::request_capacity::RequestPlanOutcome::Ready
                })
                .count(),
        )
        .unwrap_or(u32::MAX),
        comparable_input_count: u32::try_from(errors.len()).unwrap_or(u32::MAX),
        mean_local_prediction_error_tokens: (!errors.is_empty())
            .then(|| errors.iter().sum::<f64>() / errors.len() as f64),
        recent,
    }
}

/// One turn in the per-conversation drill-down.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct TurnPoint {
    pub index: f64,
    pub created_at: String,
    pub first_byte_at: Option<String>,
    pub first_byte_latency_ms: Option<f64>,
    pub model: String,
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub reasoning_tokens: Option<f64>,
    pub effort_source: phoenix_core::domain::llm_types::EffortSource,
    pub effort_level: Option<phoenix_core::domain::llm_types::ModelEffort>,
    pub service_tier: phoenix_core::domain::llm_types::ServiceTier,
    pub cache_write_tokens: f64,
    pub cache_read_tokens: f64,
    pub total_tokens: f64,
    pub cost: TurnCost,
    /// Access plan that served the turn; `None` for turns recorded before plans.
    pub access_plan: Option<String>,
}

/// The `/api/usage/conversation/:id` payload.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct ConversationUsageDetail {
    pub root_conversation_id: String,
    pub totals: Totals,
    pub turns: Vec<TurnPoint>,
    pub capacity: CapacityDiagnostics,
}

/// Resolve a model id to a provider display name, or `"Unknown"` if the id is
/// not in the live registry.
fn provider_display(state: &AppState, model_id: &str) -> String {
    state.llm_registry.provider_display_name(model_id)
}

/// Fixed token-count bucket edges for the tokens-per-turn histogram. The final
/// bucket is open-ended above the last edge.
const HISTOGRAM_EDGES: &[i64] = &[
    1_000, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000, 1_000_000,
];

fn build_histogram(per_turn_totals: &[i64]) -> Vec<HistogramBucket> {
    let mut counts = vec![0f64; HISTOGRAM_EDGES.len() + 1];
    for &t in per_turn_totals {
        let idx = HISTOGRAM_EDGES
            .iter()
            .position(|&edge| t < edge)
            .unwrap_or(HISTOGRAM_EDGES.len());
        counts[idx] += 1.0;
    }
    let mut buckets = Vec::with_capacity(counts.len());
    let mut lo = 0i64;
    for (i, &count) in counts.iter().enumerate() {
        let hi = HISTOGRAM_EDGES.get(i).copied();
        buckets.push(HistogramBucket {
            lo: lo as f64,
            hi: hi.map(|h| h as f64),
            count,
        });
        if let Some(h) = hi {
            lo = h;
        }
    }
    buckets
}

const TTFT_WINDOW_DAYS: i64 = 14;
const TTFT_THRESHOLDS_MS: &[u64] = &[2_000, 5_000, 10_000, 30_000];

#[derive(Debug, Clone, Default)]
struct TtftAccumulator {
    sample_ms: Vec<u64>,
    no_token_success_count: u64,
    cancellation_count: u64,
    error_count: u64,
}

impl TtftAccumulator {
    fn observe(
        &mut self,
        outcome: &phoenix_core::domain::llm_types::LlmAttemptOutcome,
        transport: phoenix_core::domain::llm_types::LlmTransport,
        ttft_ms: Option<u64>,
    ) {
        match (outcome, ttft_ms) {
            (phoenix_core::domain::llm_types::LlmAttemptOutcome::Success, Some(ms)) => {
                self.sample_ms.push(ms);
            }
            (phoenix_core::domain::llm_types::LlmAttemptOutcome::Success, None)
                if matches!(
                    transport,
                    phoenix_core::domain::llm_types::LlmTransport::HttpSse
                        | phoenix_core::domain::llm_types::LlmTransport::Websocket
                ) =>
            {
                self.no_token_success_count += 1;
            }
            (phoenix_core::domain::llm_types::LlmAttemptOutcome::Success, None) => {}
            (phoenix_core::domain::llm_types::LlmAttemptOutcome::Cancelled, _) => {
                self.cancellation_count += 1;
            }
            (_, _) => self.error_count += 1,
        }
    }

    fn into_summary_row(
        mut self,
        attempt_scope: TtftAttemptScope,
        provider: String,
        model: Option<String>,
        transport: Option<String>,
    ) -> TtftSummaryRow {
        self.sample_ms.sort_unstable();
        TtftSummaryRow {
            attempt_scope,
            provider,
            model,
            transport,
            sample_count: self.sample_ms.len() as f64,
            no_token_success_count: self.no_token_success_count as f64,
            cancellation_count: self.cancellation_count as f64,
            error_count: self.error_count as f64,
            percentiles: ttft_percentiles(&self.sample_ms),
            thresholds: ttft_thresholds(&self.sample_ms),
        }
    }

    fn into_daily_row(mut self, day: String, attempt_scope: TtftAttemptScope) -> DailyTtftTrendRow {
        self.sample_ms.sort_unstable();
        DailyTtftTrendRow {
            day,
            attempt_scope,
            sample_count: self.sample_ms.len() as f64,
            no_token_success_count: self.no_token_success_count as f64,
            cancellation_count: self.cancellation_count as f64,
            error_count: self.error_count as f64,
            percentiles: ttft_percentiles(&self.sample_ms),
        }
    }
}

fn ttft_percentile(sorted: &[u64], percentile: usize) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let numerator = (sorted.len() - 1).saturating_mul(percentile);
    let idx = numerator.saturating_add(50) / 100;
    Some(sorted[idx] as f64)
}

fn ttft_percentiles(sorted: &[u64]) -> TtftPercentiles {
    TtftPercentiles {
        p50_ms: ttft_percentile(sorted, 50),
        p75_ms: ttft_percentile(sorted, 75),
        p90_ms: ttft_percentile(sorted, 90),
        p95_ms: ttft_percentile(sorted, 95),
        p99_ms: ttft_percentile(sorted, 99),
    }
}

fn ttft_thresholds(sorted: &[u64]) -> Vec<TtftThresholdStat> {
    let denom = sorted.len() as f64;
    TTFT_THRESHOLDS_MS
        .iter()
        .map(|&threshold| {
            let exceeded = sorted.iter().filter(|&&ms| ms > threshold).count() as f64;
            TtftThresholdStat {
                threshold_ms: threshold as f64,
                exceeded_count: exceeded,
                exceeded_rate: (denom > 0.0).then_some(exceeded / denom),
            }
        })
        .collect()
}

fn attempt_scope(retry_attempt: u32) -> TtftAttemptScope {
    if retry_attempt <= 1 {
        TtftAttemptScope::FirstAttempt
    } else {
        TtftAttemptScope::Retry
    }
}

fn empty_ttft_summary() -> TtftWindowSummary {
    TtftWindowSummary {
        window_days: TTFT_WINDOW_DAYS as f64,
        sample_count: 0.0,
        no_token_success_count: 0.0,
        cancellation_count: 0.0,
        error_count: 0.0,
        provider_rows: Vec::new(),
        grouped_rows: Vec::new(),
        daily_trend: Vec::new(),
    }
}

fn build_ttft_summary(rows: Vec<phoenix_db::UsageRecentLlmMetricRow>) -> TtftWindowSummary {
    if rows.is_empty() {
        return empty_ttft_summary();
    }

    let mut provider_map: BTreeMap<(TtftAttemptScope, String), TtftAccumulator> = BTreeMap::new();
    let mut grouped_map: BTreeMap<(TtftAttemptScope, String, String, String), TtftAccumulator> =
        BTreeMap::new();
    let mut daily_map: BTreeMap<(String, TtftAttemptScope), TtftAccumulator> = BTreeMap::new();
    let mut totals = TtftAccumulator {
        sample_ms: Vec::new(),
        no_token_success_count: 0,
        cancellation_count: 0,
        error_count: 0,
    };
    let mut seen_days = BTreeSet::new();

    for row in rows {
        let scope = attempt_scope(row.retry_attempt);
        let ttft_ms = row.dispatch_to_first_generation_event_ms;
        let outcome = row.outcome;
        let provider = row.provider;
        let model = row.model;
        let transport_kind = row.transport;
        let transport = transport_kind.as_str().to_string();
        let day = row.created_at.chars().take(10).collect::<String>();
        seen_days.insert(day.clone());

        totals.observe(&outcome, transport_kind, ttft_ms);
        provider_map
            .entry((scope, provider.clone()))
            .or_default()
            .observe(&outcome, transport_kind, ttft_ms);
        grouped_map
            .entry((scope, provider.clone(), model.clone(), transport.clone()))
            .or_default()
            .observe(&outcome, transport_kind, ttft_ms);
        daily_map
            .entry((day, scope))
            .or_default()
            .observe(&outcome, transport_kind, ttft_ms);
    }

    let mut provider_rows: Vec<_> = provider_map
        .into_iter()
        .map(|((scope, provider), acc)| acc.into_summary_row(scope, provider, None, None))
        .collect();
    provider_rows.sort_by(|a, b| {
        b.sample_count
            .total_cmp(&a.sample_count)
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.attempt_scope.cmp(&b.attempt_scope))
    });

    let mut grouped_rows: Vec<_> = grouped_map
        .into_iter()
        .map(|((scope, provider, model, transport), acc)| {
            acc.into_summary_row(scope, provider, Some(model), Some(transport))
        })
        .collect();
    grouped_rows.sort_by(|a, b| {
        b.sample_count
            .total_cmp(&a.sample_count)
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.transport.cmp(&b.transport))
            .then_with(|| a.attempt_scope.cmp(&b.attempt_scope))
    });

    let mut daily_trend: Vec<_> = Vec::new();
    for day in seen_days {
        for scope in [TtftAttemptScope::FirstAttempt, TtftAttemptScope::Retry] {
            let acc = daily_map.remove(&(day.clone(), scope)).unwrap_or_default();
            daily_trend.push(acc.into_daily_row(day.clone(), scope));
        }
    }

    TtftWindowSummary {
        window_days: TTFT_WINDOW_DAYS as f64,
        sample_count: totals.sample_ms.len() as f64,
        no_token_success_count: totals.no_token_success_count as f64,
        cancellation_count: totals.cancellation_count as f64,
        error_count: totals.error_count as f64,
        provider_rows,
        grouped_rows,
        daily_trend,
    }
}

/// Cap on the number of conversations returned (highest token use first).
const MAX_CONVERSATIONS: usize = 200;

/// Accumulator for one conversation's rollup while grouping the per-model rows.
struct ConvAcc {
    label: String,
    slug: Option<String>,
    project_id: Option<String>,
    worktree: Option<String>,
    started_at: String,
    totals: Totals,
}

/// `GET /api/usage` — assemble the aggregate usage dashboard.
#[allow(clippy::too_many_lines)] // one linear assembly of the dashboard payload
pub async fn usage_overview(State(state): State<AppState>) -> impl IntoResponse {
    let daily_rows = match state.db.usage_daily_by_model().await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "usage_daily_by_model failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "usage query failed").into_response();
        }
    };
    let conv_rows = match state
        .db
        .usage_by_conversation(state.password.is_some())
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "usage_by_conversation failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "usage query failed").into_response();
        }
    };
    let per_turn = match state.db.usage_turn_token_totals().await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "usage_turn_token_totals failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "usage query failed").into_response();
        }
    };

    let now = phoenix_time::utc_now();
    let ttft_since = (now - Duration::days(TTFT_WINDOW_DAYS - 1)).date_naive();
    let ttft_rows = match state
        .db
        .usage_recent_llm_metrics(&format!("{ttft_since}T00:00:00+00:00"))
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "usage_recent_llm_metrics failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "usage query failed").into_response();
        }
    };
    let ttft = build_ttft_summary(ttft_rows);

    let today = now.format("%Y-%m-%d").to_string();
    let week_start = (now - Duration::days(6)).format("%Y-%m-%d").to_string();
    let month_start = (now - Duration::days(29)).format("%Y-%m-%d").to_string();

    let mut windows = UsageWindows::default();
    let mut daily_map: BTreeMap<String, Totals> = BTreeMap::new();
    let mut model_map: BTreeMap<String, Totals> = BTreeMap::new();
    let mut provider_map: BTreeMap<String, Totals> = BTreeMap::new();

    for row in &daily_rows {
        let (i, o, cw, cr, t) = (
            row.input_tokens,
            row.output_tokens,
            row.cache_creation_tokens,
            row.cache_read_tokens,
            row.turns,
        );
        let cost = calculate_turn_cost_for_tier(&row.model, row.service_tier, i, o, cw, cr);
        daily_map
            .entry(row.day.clone())
            .or_default()
            .add(i, o, cw, cr, t, cost);
        model_map
            .entry(row.model.clone())
            .or_default()
            .add(i, o, cw, cr, t, cost);
        provider_map
            .entry(provider_display(&state, &row.model))
            .or_default()
            .add(i, o, cw, cr, t, cost);

        windows.all.add(i, o, cw, cr, t, cost);
        if row.day.as_str() >= month_start.as_str() {
            windows.month.add(i, o, cw, cr, t, cost);
        }
        if row.day.as_str() >= week_start.as_str() {
            windows.week.add(i, o, cw, cr, t, cost);
        }
        if row.day == today {
            windows.today.add(i, o, cw, cr, t, cost);
        }
    }

    windows.today.finish_cost();
    windows.week.finish_cost();
    windows.month.finish_cost();
    windows.all.finish_cost();

    let daily: Vec<DailyUsage> = daily_map
        .into_iter()
        .map(|(day, mut totals)| {
            totals.finish_cost();
            DailyUsage { day, totals }
        })
        .collect();

    let mut by_model: Vec<ModelUsage> = model_map
        .into_iter()
        .map(|(model, mut totals)| {
            totals.finish_cost();
            ModelUsage {
                provider: provider_display(&state, &model),
                model,
                totals,
            }
        })
        .collect();
    by_model.sort_by(|a, b| b.totals.total_tokens.total_cmp(&a.totals.total_tokens));

    let mut by_provider: Vec<ProviderUsage> = provider_map
        .into_iter()
        .map(|(provider, mut totals)| {
            totals.finish_cost();
            ProviderUsage { provider, totals }
        })
        .collect();
    by_provider.sort_by(|a, b| b.totals.total_tokens.total_cmp(&a.totals.total_tokens));

    // Per-conversation and per-project rollups from the conversation rows.
    let mut conv_map: BTreeMap<String, ConvAcc> = BTreeMap::new();
    let mut project_map: BTreeMap<Option<String>, Totals> = BTreeMap::new();

    for row in &conv_rows {
        let (i, o, cw, cr, t) = (
            row.input_tokens,
            row.output_tokens,
            row.cache_creation_tokens,
            row.cache_read_tokens,
            row.turns,
        );
        let label = row
            .title
            .clone()
            .or_else(|| row.slug.clone())
            .unwrap_or_else(|| row.root_conversation_id.clone());
        let acc = conv_map
            .entry(row.root_conversation_id.clone())
            .or_insert_with(|| ConvAcc {
                label,
                slug: row.slug.clone(),
                project_id: row.project_id.clone(),
                worktree: row.worktree_path.clone(),
                started_at: row.started_at.clone(),
                totals: Totals::default(),
            });
        let cost = calculate_turn_cost_for_tier(&row.model, row.service_tier, i, o, cw, cr);
        acc.totals.add(i, o, cw, cr, t, cost);
        if row.started_at < acc.started_at {
            acc.started_at.clone_from(&row.started_at);
        }
        project_map
            .entry(row.project_id.clone())
            .or_default()
            .add(i, o, cw, cr, t, cost);
    }

    let mut conversations: Vec<ConversationUsageRow> = conv_map
        .into_iter()
        .map(|(id, mut a)| {
            a.totals.finish_cost();
            ConversationUsageRow {
                root_conversation_id: id,
                label: a.label,
                slug: a.slug,
                project_id: a.project_id,
                worktree: a.worktree,
                started_at: a.started_at,
                totals: a.totals,
            }
        })
        .collect();
    conversations.sort_by(|a, b| b.totals.total_tokens.total_cmp(&a.totals.total_tokens));
    conversations.truncate(MAX_CONVERSATIONS);

    let mut by_project: Vec<ProjectUsage> = project_map
        .into_iter()
        .map(|(project_id, mut totals)| {
            totals.finish_cost();
            ProjectUsage { project_id, totals }
        })
        .collect();
    by_project.sort_by(|a, b| b.totals.total_tokens.total_cmp(&a.totals.total_tokens));

    let capacity = match state
        .db
        .usage_capacity_diagnostics(
            None,
            &(phoenix_time::utc_now() - Duration::days(30)).to_rfc3339(),
            state.password.is_some(),
        )
        .await
    {
        Ok(rows) => capacity_diagnostics(rows),
        Err(error) => {
            tracing::error!(%error, "failed to load capacity diagnostics");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to load capacity diagnostics",
            )
                .into_response();
        }
    };
    let overview = UsageOverview {
        generated_at: now.to_rfc3339(),
        windows,
        daily,
        by_model,
        by_provider,
        by_project,
        conversations,
        turn_token_histogram: build_histogram(&per_turn),
        ttft,
        capacity,
    };

    Json(overview).into_response()
}

/// `GET /api/usage/conversation/:id` — per-conversation drill-down. `:id` is the
/// root conversation id; sub-agent turns are included.
pub async fn usage_conversation_detail(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Err(error) = super::handlers::require_configured_owner_for_transcript(&state, &id).await
    {
        return error.into_response();
    }
    let turns_projection =
        match crate::analytics::project_usage_turns_for_root(&state.db, &id).await {
            Ok(t) => t,
            Err(e) => {
                tracing::error!(error = %e, conv_id = %id, "usage analytics projection failed");
                return (StatusCode::INTERNAL_SERVER_ERROR, "usage query failed").into_response();
            }
        };

    let mut totals = Totals::default();
    let turns: Vec<TurnPoint> = turns_projection
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            totals.add(
                r.tokens.input_tokens,
                r.tokens.output_tokens,
                r.tokens.cache_creation_tokens,
                r.tokens.cache_read_tokens,
                1,
                r.cost,
            );
            TurnPoint {
                index: idx as f64,
                created_at: r.created_at.to_rfc3339(),
                first_byte_at: r.first_byte_at.map(|t| t.to_rfc3339()),
                first_byte_latency_ms: r.first_byte_latency_ms.map(|ms| ms as f64),
                model: r.model.clone(),
                input_tokens: r.tokens.input_tokens as f64,
                output_tokens: r.tokens.output_tokens as f64,
                reasoning_tokens: r.tokens.reasoning_tokens.map(|tokens| tokens as f64),
                effort_source: r.effort_source,
                effort_level: r.effort_level,
                service_tier: r.service_tier,
                cache_write_tokens: r.tokens.cache_creation_tokens as f64,
                cache_read_tokens: r.tokens.cache_read_tokens as f64,
                total_tokens: (r.tokens.input_tokens
                    + r.tokens.output_tokens
                    + r.tokens.cache_creation_tokens
                    + r.tokens.cache_read_tokens) as f64,
                cost: r.cost,
                access_plan: r.access_plan.clone(),
            }
        })
        .collect();
    totals.finish_cost();

    let capacity = match state
        .db
        .usage_capacity_diagnostics(Some(&id), "", state.password.is_some())
        .await
    {
        Ok(rows) => capacity_diagnostics(rows),
        Err(error) => {
            tracing::error!(%error, "failed to load capacity diagnostics");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to load capacity diagnostics",
            )
                .into_response();
        }
    };
    Json(ConversationUsageDetail {
        root_conversation_id: id,
        totals,
        turns,
        capacity,
    })
    .into_response()
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // exact counts on small, exactly-representable values
mod tests {
    use super::*;

    #[test]
    fn histogram_buckets_by_edge() {
        let totals = vec![0, 500, 1_500, 30_000, 2_000_000];
        let h = build_histogram(&totals);
        assert_eq!(h.len(), HISTOGRAM_EDGES.len() + 1);
        // 0 and 500 fall in [0, 1000)
        assert_eq!(h[0].count, 2.0);
        assert_eq!(h[0].lo, 0.0);
        assert_eq!(h[0].hi, Some(1000.0));
        // 1500 falls in [1000, 5000)
        assert_eq!(h[1].count, 1.0);
        // 2_000_000 falls in the open-ended top bucket
        assert_eq!(h.last().unwrap().count, 1.0);
        assert_eq!(h.last().unwrap().hi, None);
    }

    #[test]
    fn totals_sum_tokens_and_turns() {
        let mut t = Totals::default();
        let known = calculate_turn_cost("claude-sonnet-5", 1_000_000, 0, 0, 0);
        let unknown = calculate_turn_cost("unpriced-model", 0, 500_000, 250_000, 1_000_000);
        t.add(1_000_000, 0, 0, 0, 1, known);
        t.add(0, 500_000, 250_000, 1_000_000, 1, unknown);
        t.finish_cost();
        assert_eq!(t.input_tokens, 1_000_000.0);
        assert_eq!(t.output_tokens, 500_000.0);
        assert_eq!(t.total_tokens, 2_750_000.0);
        assert_eq!(t.turns, 2.0);
        assert_eq!(t.cost.estimated_usd, 2.0);
        assert_eq!(t.cost.unknown_turns, 1.0);
        assert!(!t.cost.pricing_known);
    }

    #[test]
    fn cost_calculation_prices_each_token_category() {
        let cost = calculate_turn_cost(
            "claude-sonnet-4-6",
            1_000_000,
            2_000_000,
            3_000_000,
            4_000_000,
        );
        assert!(cost.pricing_known);
        assert_eq!(cost.input_usd, Some(3.0));
        assert_eq!(cost.output_usd, Some(30.0));
        assert_eq!(cost.cache_write_usd, Some(11.25));
        assert_eq!(cost.cache_read_usd, Some(1.2));
        assert_eq!(cost.total_usd, Some(45.45));
    }

    #[test]
    fn sonnet_55_uses_its_own_standard_rates() {
        let cost = calculate_turn_cost(
            "claude-sonnet-5-5",
            1_000_000,
            1_000_000,
            1_000_000,
            1_000_000,
        );
        assert!(cost.pricing_known);
        assert_eq!(cost.input_usd, Some(2.0));
        assert_eq!(cost.output_usd, Some(10.0));
        assert_eq!(cost.cache_write_usd, Some(2.5));
        assert_eq!(cost.cache_read_usd, Some(0.2));
        assert_eq!(
            cost.total_usd,
            calculate_turn_cost(
                "claude-sonnet-5",
                1_000_000,
                1_000_000,
                1_000_000,
                1_000_000
            )
            .total_usd
        );
        assert_eq!(cost.total_usd, Some(14.7));
    }

    #[test]
    fn opus_55_fast_mode_uses_double_standard_rates() {
        use phoenix_core::domain::llm_types::ServiceTier;

        let standard = calculate_turn_cost_for_tier(
            "claude-opus-5-5",
            ServiceTier::Standard,
            1_000_000,
            1_000_000,
            1_000_000,
            1_000_000,
        );
        let fast = calculate_turn_cost_for_tier(
            "claude-opus-5-5",
            ServiceTier::Fast,
            1_000_000,
            1_000_000,
            1_000_000,
            1_000_000,
        );
        assert_eq!(standard.total_usd, Some(29.20));
        assert_eq!(fast.total_usd, Some(58.40));
    }

    #[test]
    fn gpt_56_variant_pricing_uses_announcement_cache_multipliers() {
        let sol = calculate_turn_cost("gpt-5.6-sol", 1_000_000, 1_000_000, 1_000_000, 1_000_000);
        assert!(sol.pricing_known);
        assert_eq!(sol.input_usd, Some(5.0));
        assert_eq!(sol.output_usd, Some(30.0));
        assert_eq!(sol.cache_write_usd, Some(6.25));
        assert_eq!(sol.cache_read_usd, Some(0.5));
        assert_eq!(sol.total_usd, Some(41.75));

        let terra =
            calculate_turn_cost("gpt-5.6-terra", 1_000_000, 1_000_000, 1_000_000, 1_000_000);
        assert!(terra.pricing_known);
        assert_eq!(terra.input_usd, Some(2.5));
        assert_eq!(terra.output_usd, Some(15.0));
        assert_eq!(terra.cache_write_usd, Some(3.125));
        assert_eq!(terra.cache_read_usd, Some(0.25));
        assert_eq!(terra.total_usd, Some(20.875));

        let luna = calculate_turn_cost("gpt-5.6-luna", 1_000_000, 1_000_000, 1_000_000, 1_000_000);
        assert!(luna.pricing_known);
        assert_eq!(luna.input_usd, Some(1.0));
        assert_eq!(luna.output_usd, Some(6.0));
        assert_eq!(luna.cache_write_usd, Some(1.25));
        assert_eq!(luna.cache_read_usd, Some(0.1));
        assert_eq!(luna.total_usd, Some(8.35));
    }

    #[test]
    fn gpt_61_sol_pricing_is_unknown_without_per_request_long_context_data() {
        use phoenix_core::domain::llm_types::ServiceTier;
        for tier in [ServiceTier::Standard, ServiceTier::Fast] {
            let cost =
                calculate_turn_cost_for_tier("gpt-6.1-sol", tier, 300_000, 100_000, 20_000, 50_000);
            assert!(!cost.pricing_known);
            assert_eq!(cost.total_usd, None);
        }
    }

    #[test]
    fn gpt_6_sol_luna_pricing_is_unknown_without_per_request_long_context_data() {
        use phoenix_core::domain::llm_types::ServiceTier;
        for model in ["gpt-6-sol", "gpt-6-luna"] {
            let standard =
                calculate_turn_cost_for_tier(model, ServiceTier::Standard, 100_000, 10_000, 0, 0);
            let fast =
                calculate_turn_cost_for_tier(model, ServiceTier::Fast, 100_000, 10_000, 0, 0);
            assert!(!standard.pricing_known);
            assert!(!fast.pricing_known);
        }
    }

    #[test]
    fn gpt_6_astra_pricing_is_unknown_without_route_tier_and_long_context_data() {
        for model in ["gpt-6-astra", BuiltinModelId::Gpt63Astra.as_str()] {
            let cost = calculate_turn_cost(model, 1_000_000, 1_000_000, 100_000, 100_000);
            assert!(!cost.pricing_known, "{model}");
            assert_eq!(cost.total_usd, None, "{model}");
        }
    }

    #[test]
    fn unknown_model_pricing_is_not_zero_cost() {
        let cost = calculate_turn_cost("future-model", 1_000_000, 1_000_000, 0, 0);
        assert!(!cost.pricing_known);
        assert_eq!(cost.total_usd, None);

        let mut totals = Totals::default();
        totals.add(1_000_000, 1_000_000, 0, 0, 1, cost);
        totals.finish_cost();
        assert_eq!(totals.cost.estimated_usd, 0.0);
        assert_eq!(totals.cost.unknown_turns, 1.0);
        assert!(!totals.cost.pricing_known);
    }

    #[test]
    fn mixed_model_aggregation_sums_per_model_costs() {
        let mut totals = Totals::default();
        totals.add(
            1_000_000,
            0,
            0,
            0,
            1,
            calculate_turn_cost("claude-sonnet-5", 1_000_000, 0, 0, 0),
        );
        totals.add(
            0,
            1_000_000,
            0,
            0,
            1,
            calculate_turn_cost("claude-haiku-4-5", 0, 1_000_000, 0, 0),
        );
        totals.finish_cost();

        assert_eq!(totals.cost.estimated_usd, 6.0);
        assert_eq!(totals.cost.unknown_turns, 0.0);
        assert!(totals.cost.pricing_known);
    }

    #[test]
    fn ttft_summary_separates_cancellations_from_provider_errors() {
        use phoenix_core::domain::llm_types::{LlmAttemptOutcome, LlmTransport};

        let summary = build_ttft_summary(vec![phoenix_db::UsageRecentLlmMetricRow {
            request_id: "req-cancelled".to_string(),
            retry_attempt: 1,
            created_at: "2025-08-10T02:00:00+00:00".to_string(),
            provider: "anthropic".to_string(),
            model: "claude-sonnet-5".to_string(),
            transport: LlmTransport::HttpSse,
            outcome: LlmAttemptOutcome::Cancelled,
            dispatch_to_first_generation_event_ms: None,
        }]);

        assert_eq!(summary.cancellation_count, 1.0);
        assert_eq!(summary.error_count, 0.0);
        assert_eq!(summary.provider_rows[0].cancellation_count, 1.0);
        assert_eq!(summary.daily_trend[0].cancellation_count, 1.0);
    }

    #[test]
    fn ttft_summary_excludes_unsupported_transport_from_no_token_successes() {
        use phoenix_core::domain::llm_types::{LlmAttemptOutcome, LlmTransport};

        let summary = build_ttft_summary(vec![phoenix_db::UsageRecentLlmMetricRow {
            request_id: "req-http-json-success".to_string(),
            retry_attempt: 1,
            created_at: "2025-08-10T02:30:00+00:00".to_string(),
            provider: "anthropic".to_string(),
            model: "claude-sonnet-5".to_string(),
            transport: LlmTransport::HttpJson,
            outcome: LlmAttemptOutcome::Success,
            dispatch_to_first_generation_event_ms: None,
        }]);

        assert_eq!(summary.sample_count, 0.0);
        assert_eq!(summary.no_token_success_count, 0.0);
        assert_eq!(summary.cancellation_count, 0.0);
        assert_eq!(summary.error_count, 0.0);
        assert_eq!(summary.grouped_rows[0].no_token_success_count, 0.0);
    }

    #[test]
    fn ttft_summary_separates_first_attempts_retries_and_non_samples() {
        use phoenix_core::domain::llm_types::{LlmAttemptOutcome, LlmTransport};
        use phoenix_db::UsageRecentLlmMetricRow;

        let summary = build_ttft_summary(vec![
            UsageRecentLlmMetricRow {
                request_id: "req-1".to_string(),
                retry_attempt: 1,
                created_at: "2025-08-10T01:00:00+00:00".to_string(),
                provider: "anthropic".to_string(),
                model: "claude-sonnet-5".to_string(),
                transport: LlmTransport::HttpSse,
                outcome: LlmAttemptOutcome::Success,
                dispatch_to_first_generation_event_ms: Some(800),
            },
            UsageRecentLlmMetricRow {
                request_id: "req-2".to_string(),
                retry_attempt: 1,
                created_at: "2025-08-10T02:00:00+00:00".to_string(),
                provider: "anthropic".to_string(),
                model: "claude-sonnet-5".to_string(),
                transport: LlmTransport::HttpSse,
                outcome: LlmAttemptOutcome::Success,
                dispatch_to_first_generation_event_ms: None,
            },
            UsageRecentLlmMetricRow {
                request_id: "req-3".to_string(),
                retry_attempt: 2,
                created_at: "2025-08-10T03:00:00+00:00".to_string(),
                provider: "anthropic".to_string(),
                model: "claude-sonnet-5".to_string(),
                transport: LlmTransport::HttpSse,
                outcome: LlmAttemptOutcome::Success,
                dispatch_to_first_generation_event_ms: Some(6_000),
            },
            UsageRecentLlmMetricRow {
                request_id: "req-4".to_string(),
                retry_attempt: 2,
                created_at: "2025-08-11T03:00:00+00:00".to_string(),
                provider: "openai".to_string(),
                model: "gpt-5.6-sol".to_string(),
                transport: LlmTransport::HttpJson,
                outcome: LlmAttemptOutcome::ServerError,
                dispatch_to_first_generation_event_ms: None,
            },
        ]);

        assert_eq!(summary.sample_count, 2.0);
        assert_eq!(summary.no_token_success_count, 1.0);
        assert_eq!(summary.cancellation_count, 0.0);
        assert_eq!(summary.error_count, 1.0);
        assert_eq!(summary.provider_rows.len(), 3);

        let first_attempt = summary
            .provider_rows
            .iter()
            .find(|row| {
                row.provider == "anthropic" && row.attempt_scope == TtftAttemptScope::FirstAttempt
            })
            .expect("first attempt provider row");
        assert_eq!(first_attempt.sample_count, 1.0);
        assert_eq!(first_attempt.no_token_success_count, 1.0);
        assert_eq!(first_attempt.error_count, 0.0);
        assert_eq!(first_attempt.percentiles.p50_ms, Some(800.0));
        assert_eq!(first_attempt.thresholds[0].exceeded_count, 0.0);

        let retry = summary
            .provider_rows
            .iter()
            .find(|row| row.provider == "anthropic" && row.attempt_scope == TtftAttemptScope::Retry)
            .expect("retry provider row");
        assert_eq!(retry.sample_count, 1.0);
        assert_eq!(retry.percentiles.p95_ms, Some(6_000.0));
        assert_eq!(retry.thresholds[0].exceeded_count, 1.0);
        assert_eq!(retry.thresholds[0].exceeded_rate, Some(1.0));
        assert_eq!(retry.thresholds[1].exceeded_count, 1.0);
        assert_eq!(retry.thresholds[2].exceeded_count, 0.0);

        let retry_error = summary
            .provider_rows
            .iter()
            .find(|row| row.provider == "openai" && row.attempt_scope == TtftAttemptScope::Retry)
            .expect("retry error provider row");
        assert_eq!(retry_error.sample_count, 0.0);
        assert_eq!(retry_error.error_count, 1.0);
        assert_eq!(retry_error.percentiles.p50_ms, None);
        assert_eq!(retry_error.thresholds[0].exceeded_rate, None);

        assert_eq!(summary.daily_trend.len(), 4);
        let retry_day = summary
            .daily_trend
            .iter()
            .find(|row| row.day == "2025-08-11" && row.attempt_scope == TtftAttemptScope::Retry)
            .expect("daily retry row");
        assert_eq!(retry_day.error_count, 1.0);
        assert_eq!(retry_day.sample_count, 0.0);
    }
}

#[cfg(test)]
mod capacity_attempt_status_tests {
    use super::*;
    use phoenix_core::domain::request_capacity::{RequestPlanKind as K, RequestPlanOutcome as O};
    #[test]
    fn capacity_diagnostics_absent_metrics_does_not_prove_absent_call() {
        assert_eq!(
            capacity_attempt_status(K::Ordinary, O::Ready, false, false),
            CapacityAttemptStatus::Unknown
        );
        assert_eq!(
            capacity_attempt_status(K::Ordinary, O::Ready, false, true),
            CapacityAttemptStatus::Observed
        );
        assert_eq!(
            capacity_attempt_status(K::Compaction, O::Ready, true, false),
            CapacityAttemptStatus::Observed
        );
        assert_eq!(
            capacity_attempt_status(K::Ordinary, O::NeedsCompaction, false, false),
            CapacityAttemptStatus::NotDispatched
        );
        assert_eq!(
            capacity_attempt_status(K::HandoffShortening, O::CapacityConflict, false, false),
            CapacityAttemptStatus::NotDispatched
        );
        assert_eq!(
            capacity_attempt_status(K::SuccessorProjection, O::Ready, false, false),
            CapacityAttemptStatus::NotDispatched
        );
    }
}
