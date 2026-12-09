//! Read-time pricing folds. TS: `src/core/prices.ts` (pure folds),
//! `src/core/cost-summary.ts` (graph cost pill fold) and
//! `src/server/pricing.ts` (`callCost` validation over Pi's catalog
//! rates). Dollars are never stored: they are inferred at read time
//! from a turn's `model` + `steps` using catalog rates, mirroring
//! Pi's `calculateCost` arithmetic.
//!
//! TS splits this across core (pricer-injected folds) and server
//! (catalog-bound `callCost`); the folds live here for now. `JobUsage`
//! itself moved to `lh_core::jobs` and is re-exported below;
//! `ExtractionRunUsage` remains a local mirror.

use std::collections::{BTreeMap, HashMap};

use lh_agent::CLAUDE_CODE_PROVIDER;
use lh_core::chat::{CallUsage, TurnUsage};
use lh_pi_protocol::{ModelCost, ModelInfo};

// ─── subscription classification ──────────────────────────────────────────
// parity: learnharness/src/core/prices.ts:16-26,
// learnharness/src/core/contracts/subscriptions.ts:7-10

/// TS: `CUSTOM_PROVIDER.id` (`src/core/auth-keys.ts:154-158`).
const CUSTOM_PROVIDER_ID: &str = "custom";

/// `(logicalId, label)` — TS `NATIVE_SUBSCRIPTIONS`
/// (`src/core/contracts/subscriptions.ts:7-10`).
const NATIVE_SUBSCRIPTIONS: [(&str, &str); 2] = [
    ("github-copilot-subscription", "GitHub Copilot"),
    ("xai-subscription", "Grok"),
];

/// TS: `isChatGPTPlan` (`src/core/prices.ts:16-18`).
pub fn is_chatgpt_plan(model: &str) -> bool {
    model.starts_with("chatgpt:")
}

/// TS: `subscriptionLabel` (`src/core/prices.ts:19-22`).
pub fn subscription_label(model: &str) -> Option<&'static str> {
    if is_chatgpt_plan(model) {
        return Some("ChatGPT");
    }
    NATIVE_SUBSCRIPTIONS
        .iter()
        .find(|(logical_id, _)| model.starts_with(&format!("{logical_id}:")))
        .map(|(_, label)| *label)
}

/// TS: `isSubscriptionModel` (`src/core/prices.ts:23`).
pub fn is_subscription_model(model: &str) -> bool {
    subscription_label(model).is_some()
}

/// TS: `subscriptionLabels` (`src/core/prices.ts:24-26`): distinct
/// labels in first-seen order.
pub fn subscription_labels<'a>(models: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for model in models {
        if let Some(label) = subscription_label(model) {
            if !out.iter().any(|l| l == label) {
                out.push(label.to_string());
            }
        }
    }
    out
}

// ─── token folds ──────────────────────────────────────────────────────────
// parity: learnharness/src/core/prices.ts:28-65

/// Sum step token counts. Absent stays absent: a field every step
/// lacked stays `None`; a write-bearing step missing the 1h split
/// makes the summed 1h count unknown (`None`), never zero.
/// TS: `sumSteps` (`src/core/prices.ts:30-42`).
pub fn sum_steps(steps: &[CallUsage]) -> CallUsage {
    fn sum_if_any(vals: impl Iterator<Item = Option<f64>>) -> Option<f64> {
        let vals: Vec<Option<f64>> = vals.collect();
        if vals.iter().all(Option::is_none) {
            None
        } else {
            Some(vals.iter().map(|v| v.unwrap_or(0.0)).sum())
        }
    }
    CallUsage {
        input_tokens: sum_if_any(steps.iter().map(|s| s.input_tokens)),
        output_tokens: sum_if_any(steps.iter().map(|s| s.output_tokens)),
        cache_read_tokens: sum_if_any(steps.iter().map(|s| s.cache_read_tokens)),
        cache_write_tokens: sum_if_any(steps.iter().map(|s| s.cache_write_tokens)),
        cache_write_1h_tokens: if steps
            .iter()
            .any(|s| s.cache_write_tokens.unwrap_or(0.0) > 0.0 && s.cache_write_1h_tokens.is_none())
        {
            None
        } else {
            sum_if_any(steps.iter().map(|s| s.cache_write_1h_tokens))
        },
        reasoning_tokens: sum_if_any(steps.iter().map(|s| s.reasoning_tokens)),
        extra: Default::default(),
    }
}

/// Session-wide observed cache-read share. `None` until positive reads
/// exist or when any step's input is missing/invalid.
/// TS: `sessionCacheHitRate` (`src/core/prices.ts:50-65`).
pub fn session_cache_hit_rate(turns: &[TurnUsage]) -> Option<f64> {
    let mut prompt_tokens = 0.0_f64;
    let mut cache_read_tokens = 0.0_f64;
    for turn in turns {
        for step in &turn.steps {
            let input = step.input_tokens?;
            let read = step.cache_read_tokens.unwrap_or(0.0);
            let write = step.cache_write_tokens.unwrap_or(0.0);
            if [input, read, write]
                .iter()
                .any(|v| !v.is_finite() || *v < 0.0)
            {
                return None;
            }
            prompt_tokens += input + read + write;
            cache_read_tokens += read;
        }
    }
    (cache_read_tokens > 0.0 && prompt_tokens.is_finite())
        .then_some(cache_read_tokens / prompt_tokens)
}

// ─── session pricing ──────────────────────────────────────────────────────
// parity: learnharness/src/core/prices.ts:7-14,67-91

/// TS: `SessionPricing` (`src/core/prices.ts:7-14`). `subscription`
/// and `subscription_providers` are `Some` only when at least one
/// subscription turn is present (TS omits the keys entirely).
#[derive(Debug, Clone, PartialEq)]
pub struct SessionPricing {
    pub cost: f64,
    pub unpriced: usize,
    pub subscription: Option<usize>,
    pub subscription_providers: Option<Vec<String>>,
    /// Per-turn dollars keyed by turn id; `None` = subscription or unpriced.
    pub turn_costs: BTreeMap<String, Option<f64>>,
}

impl SessionPricing {
    /// Turns that priced at least partially: TS StatsBar counts
    /// `turns.length - unpriced - subscription`
    /// (`components/stats-bar.tsx:103-106`) and shows dollars only
    /// when this is positive (otherwise "—", never a fake $0).
    pub fn priced_count(&self, turn_count: usize) -> usize {
        turn_count - self.unpriced - self.subscription.unwrap_or(0)
    }
}

// ─── job usage ────────────────────────────────────────────────────────────
// `JobUsage` and its fold moved to `lh_core::jobs` (their TS home is
// the core contracts, `src/core/contracts/jobs.ts:66-85,116-149`);
// re-exported here so `pricing::JobUsage` call sites and tests keep
// working unchanged.
pub use lh_core::jobs::{accumulate_job_usage, JobUsage};

// ─── graph cost summary ───────────────────────────────────────────────────
// parity: learnharness/src/core/cost-summary.ts:23-192

/// TS: `ExtractionStageUsage` (`src/core/contracts/chat.ts:76-83`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtractionStageUsage {
    pub model: String,
    pub steps: Vec<CallUsage>,
}

/// TS: the `stages` pair (`src/core/contracts/chat.ts:98-101`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtractionStages {
    pub extractor: ExtractionStageUsage,
    pub auditor: ExtractionStageUsage,
}

/// What one extraction run merged into the graph.
/// TS: `EmissionStats` (`src/core/contracts/graph.ts:54-63`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EmissionStats {
    pub nodes: u64,
    pub chains: Option<u64>,
    pub dropped_chains: Option<u64>,
}

/// TS: `ExtractionRunUsage` (`src/core/contracts/chat.ts:89-102`).
/// `stages: None` mirrors the TS fold's `??` fallback (both stages
/// unknown/empty) for older records.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtractionRunUsage {
    pub started_at: i64,
    pub at: String,
    pub duration_ms: i64,
    pub stats: Option<EmissionStats>,
    pub stages: Option<ExtractionStages>,
}

/// TS: `StageCost` (`src/core/cost-summary.ts:24-36`).
#[derive(Debug, Clone, PartialEq)]
pub struct StageCost {
    pub subscription_runs: Option<usize>,
    pub subscription_providers: Option<Vec<String>>,
    pub dollars: f64,
    pub unpriced_runs: usize,
    pub runs: usize,
    pub tokens: CallUsage,
}

/// TS: `RecentRun` (`src/core/cost-summary.ts:38-55`); `kind` is
/// `"extraction"` (the only run kind the fold emits).
#[derive(Debug, Clone, PartialEq)]
pub struct RecentRun {
    pub subscription_runs: Option<usize>,
    pub subscription_providers: Option<Vec<String>>,
    pub started_at: i64,
    pub at: String,
    pub duration_ms: i64,
    pub kind: String,
    pub title: String,
    pub dollars: Option<f64>,
    pub tokens: CallUsage,
    pub merged: Option<EmissionStats>,
}

/// TS: `GraphCostSummary` (`src/core/cost-summary.ts:58-75`).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphCostSummary {
    pub subscription_runs: Option<usize>,
    pub subscription_providers: Option<Vec<String>>,
    pub total_dollars: f64,
    pub unpriced_runs: usize,
    pub stages: GraphStages,
    pub runs: Vec<RecentRun>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphStages {
    pub extraction: StageCost,
    pub audit: StageCost,
}

/// TS: `CostSummaryInput` (`src/core/cost-summary.ts:77-84`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostSummaryInput {
    pub chats: Vec<ChatRuns>,
    pub sources: Vec<SourceRuns>,
    pub recent_cap: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatRuns {
    pub title: String,
    pub extractions: Vec<ExtractionRunUsage>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceRuns {
    pub file_path: String,
    pub extractions: Vec<ExtractionRunUsage>,
}

fn empty_stage() -> StageCost {
    StageCost {
        subscription_runs: None,
        subscription_providers: None,
        dollars: 0.0,
        unpriced_runs: 0,
        runs: 0,
        tokens: CallUsage::default(),
    }
}

/// TS `mergeTokens` (`src/core/cost-summary.ts:109-120`): the 1h
/// split folds before total writes update, so an older aggregate
/// missing the split stays unknown.
fn merge_tokens(into: &mut CallUsage, steps: &[CallUsage]) {
    let summed = sum_steps(steps);
    into.cache_write_1h_tokens = sum_steps(&[into.clone(), summed.clone()]).cache_write_1h_tokens;
    into.input_tokens = Some(into.input_tokens.unwrap_or(0.0) + summed.input_tokens.unwrap_or(0.0));
    into.output_tokens =
        Some(into.output_tokens.unwrap_or(0.0) + summed.output_tokens.unwrap_or(0.0));
    into.cache_read_tokens =
        Some(into.cache_read_tokens.unwrap_or(0.0) + summed.cache_read_tokens.unwrap_or(0.0));
    into.cache_write_tokens =
        Some(into.cache_write_tokens.unwrap_or(0.0) + summed.cache_write_tokens.unwrap_or(0.0));
    into.reasoning_tokens =
        Some(into.reasoning_tokens.unwrap_or(0.0) + summed.reasoning_tokens.unwrap_or(0.0));
}

fn extend_unique_providers(into: &mut Option<Vec<String>>, model: &str) {
    let labels = subscription_labels([model]);
    if labels.is_empty() {
        return;
    }
    let providers = into.get_or_insert_with(Vec::new);
    for label in labels {
        if !providers.contains(&label) {
            providers.push(label);
        }
    }
}

// ─── the catalog-bound pricer ─────────────────────────────────────────────
// parity: learnharness/src/server/pricing.ts:12-54

/// Pi catalog rates keyed by `"provider:id"`, fetched once from the
/// sidecar (`models.list`) and cached in `App`. Exclusion rules are
/// applied at lookup time, exactly as TS `catalogModel` does.
///
/// The catalog also retains every listed `ModelInfo` (rated or not):
/// compaction's deps builder reads `contextWindow` (threshold law) and
/// `api` (reasoning-aware estimate identity) from the same startup
/// fetch TS reads via `catalogContextLimits()` (chat-handler.ts:382).
#[derive(Debug, Clone, Default)]
pub struct PriceCatalog {
    costs: HashMap<String, ModelCost>,
    /// Every model in the `models.list` response, keyed `"provider:id"`,
    /// including rateless ones (rates alone cannot answer window/api).
    models: HashMap<String, ModelInfo>,
}

impl PriceCatalog {
    pub fn empty() -> Self {
        Self {
            costs: HashMap::new(),
            models: HashMap::new(),
        }
    }

    /// Build from a `models.list` response; models without rates are
    /// skipped in the rates map (they price as unpriced) but retained
    /// in the model map for window/api lookups.
    pub fn from_models(models: &[ModelInfo]) -> Self {
        let mut costs = HashMap::new();
        let mut retained = HashMap::new();
        for model in models {
            let key = format!("{}:{}", model.provider, model.id);
            if let Some(cost) = &model.cost {
                costs.insert(key.clone(), cost.clone());
            }
            retained.insert(key, model.clone());
        }
        Self {
            costs,
            models: retained,
        }
    }

    pub fn from_costs(entries: impl IntoIterator<Item = (String, ModelCost)>) -> Self {
        Self {
            costs: entries.into_iter().collect(),
            models: HashMap::new(),
        }
    }

    /// The retained catalog entry for `"provider:id"`, if the startup
    /// fetch listed it. TS: the Pi catalog `getModel` lookup behind
    /// `catalogContextLimits()` (chat-handler.ts:382).
    pub fn model_info(&self, model_id: &str) -> Option<&ModelInfo> {
        self.models.get(model_id)
    }

    /// The model's catalog context window, if listed with one. Unknown
    /// model/window → `None` (the threshold falls back to the setting
    /// alone, TS `effectiveThresholdTokens` law).
    pub fn context_window(&self, model_id: &str) -> Option<u64> {
        self.models.get(model_id).and_then(|m| m.context_window)
    }

    /// TS `catalogModel` (`src/server/pricing.ts:12-18`): no colon,
    /// subscription models, the Claude Code CLI adapter and the
    /// custom-endpoint provider never resolve to catalog rates.
    fn catalog_cost(&self, model_id: &str) -> Option<&ModelCost> {
        let (provider, _) = model_id.split_once(':')?;
        if is_subscription_model(model_id)
            || provider == CLAUDE_CODE_PROVIDER
            || provider == CUSTOM_PROVIDER_ID
        {
            return None;
        }
        self.costs.get(model_id)
    }

    /// TS `callCost` (`src/server/pricing.ts:20-40`): required
    /// input/output, finite non-negative buckets, 1h ⊆ writes, and
    /// the old-record split rule (a missing 1h split prices only when
    /// every rate charges exactly 2× input for writes, so the missing
    /// detail cannot affect the result).
    pub fn call_cost(&self, call: &CallUsage, model_id: &str) -> Option<f64> {
        let cost = self.catalog_cost(model_id)?;
        let input = call.input_tokens?;
        let output = call.output_tokens?;
        let cache_read = call.cache_read_tokens.unwrap_or(0.0);
        let cache_write = call.cache_write_tokens.unwrap_or(0.0);
        let cache_write_1h = call.cache_write_1h_tokens.unwrap_or(0.0);
        if [input, output, cache_read, cache_write, cache_write_1h]
            .iter()
            .any(|v| !v.is_finite() || *v < 0.0)
            || cache_write_1h > cache_write
        {
            return None;
        }
        if cache_write > 0.0 && call.cache_write_1h_tokens.is_none() {
            let base_mismatch = cost.cache_write != 2.0 * cost.input;
            let tier_mismatch = cost
                .tiers
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .any(|tier| tier.cache_write != 2.0 * tier.input);
            if base_mismatch || tier_mismatch {
                return None;
            }
        }
        let total = calculate_cost(cost, input, output, cache_read, cache_write, cache_write_1h);
        (total.is_finite() && total >= 0.0).then_some(total)
    }

    fn turn_cost_for(&self, model: &str, steps: &[CallUsage]) -> Option<f64> {
        if is_subscription_model(model) || steps.is_empty() {
            return None;
        }
        let mut total = 0.0;
        for step in steps {
            total += self.call_cost(step, model)?;
        }
        Some(total)
    }

    /// TS `turnCost` (`src/core/prices.ts:67-76` via
    /// `src/server/pricing.ts:42-44`).
    pub fn turn_cost(&self, turn: &TurnUsage) -> Option<f64> {
        self.turn_cost_for(&turn.model, &turn.steps)
    }

    /// TS `sessionCost` (`src/core/prices.ts:78-91` via
    /// `src/server/pricing.ts:45-47`).
    pub fn session_cost(&self, turns: &[TurnUsage]) -> SessionPricing {
        let mut cost = 0.0;
        let mut unpriced = 0;
        let mut subscription = 0;
        let mut turn_costs = BTreeMap::new();
        for turn in turns {
            let dollars = self.turn_cost(turn);
            turn_costs.insert(turn.id.clone(), dollars);
            if is_subscription_model(&turn.model) {
                subscription += 1;
            } else if dollars.is_none() {
                unpriced += 1;
            } else {
                cost += dollars.unwrap_or(0.0);
            }
        }
        let (subscription, subscription_providers) = if subscription > 0 {
            (
                Some(subscription),
                Some(subscription_labels(turns.iter().map(|t| t.model.as_str()))),
            )
        } else {
            (None, None)
        };
        SessionPricing {
            cost,
            unpriced,
            subscription,
            subscription_providers,
            turn_costs,
        }
    }

    /// TS `jobCost` (`src/server/pricing.ts:48-53` +
    /// `src/core/prices.ts:93-103`): per-call pricing when the calls
    /// are preserved; a multi-call aggregate over a tiered model is
    /// unknown (per-call sizes are lost), a one-call aggregate is
    /// fully reconstructible.
    pub fn job_cost(&self, usage: Option<&JobUsage>) -> Option<f64> {
        let usage = usage?;
        if usage.steps < 1 {
            return None;
        }
        let has_calls = usage
            .calls
            .as_ref()
            .is_some_and(|calls| calls.len() == usage.steps);
        if !has_calls && usage.steps > 1 {
            if let Some(cost) = self.catalog_cost(&usage.model) {
                if cost.tiers.as_ref().is_some_and(|tiers| !tiers.is_empty()) {
                    return None;
                }
            }
        }
        if is_subscription_model(&usage.model) {
            return None;
        }
        if let Some(calls) = &usage.calls {
            if calls.len() == usage.steps {
                return self.turn_cost_for(&usage.model, calls);
            }
        }
        self.call_cost(&usage.totals_as_call(), &usage.model)
    }

    /// TS `graphCostSummary` (`src/core/cost-summary.ts:124-192`).
    pub fn graph_cost_summary(&self, input: &CostSummaryInput) -> GraphCostSummary {
        let mut extraction = empty_stage();
        let mut audit = empty_stage();
        let mut runs: Vec<RecentRun> = Vec::new();
        for chat in &input.chats {
            for run in &chat.extractions {
                fold_extraction_run(
                    self,
                    run,
                    &chat.title,
                    &mut extraction,
                    &mut audit,
                    &mut runs,
                );
            }
        }
        for source in &input.sources {
            for run in &source.extractions {
                fold_extraction_run(
                    self,
                    run,
                    &source.file_path,
                    &mut extraction,
                    &mut audit,
                    &mut runs,
                );
            }
        }

        runs.sort_by_key(|r| std::cmp::Reverse(r.started_at));
        let unpriced_runs = runs
            .iter()
            .filter(|r| r.dollars.is_none() && r.subscription_runs.unwrap_or(0) < 2)
            .count();
        let subscription_runs_total =
            extraction.subscription_runs.unwrap_or(0) + audit.subscription_runs.unwrap_or(0);
        let mut capped = runs;
        capped.truncate(input.recent_cap.unwrap_or(10));
        let (subscription_runs, subscription_providers) = if subscription_runs_total > 0 {
            let mut providers: Vec<String> = Vec::new();
            for stage in [&extraction, &audit] {
                if let Some(stage_providers) = &stage.subscription_providers {
                    for provider in stage_providers {
                        if !providers.contains(provider) {
                            providers.push(provider.clone());
                        }
                    }
                }
            }
            (Some(subscription_runs_total), Some(providers))
        } else {
            (None, None)
        };
        GraphCostSummary {
            subscription_runs,
            subscription_providers,
            total_dollars: extraction.dollars + audit.dollars,
            unpriced_runs,
            stages: GraphStages { extraction, audit },
            runs: capped,
        }
    }

    fn stage_dollars(&self, model: &str, steps: &[CallUsage]) -> Option<f64> {
        // TS `stageDollars` (cost-summary.ts:98-107).
        self.turn_cost_for(model, steps)
    }
}

fn fold_extraction_run(
    catalog: &PriceCatalog,
    run: &ExtractionRunUsage,
    title: &str,
    extraction: &mut StageCost,
    audit: &mut StageCost,
    runs: &mut Vec<RecentRun>,
) {
    let unknown = ExtractionStages {
        extractor: ExtractionStageUsage {
            model: "unknown".to_string(),
            steps: vec![],
        },
        auditor: ExtractionStageUsage {
            model: "unknown".to_string(),
            steps: vec![],
        },
    };
    let stages = run.stages.as_ref().unwrap_or(&unknown);

    extraction.runs += 1;
    merge_tokens(&mut extraction.tokens, &stages.extractor.steps);
    let ext_dollars = catalog.stage_dollars(&stages.extractor.model, &stages.extractor.steps);
    if is_subscription_model(&stages.extractor.model) {
        extraction.subscription_runs = Some(extraction.subscription_runs.unwrap_or(0) + 1);
        extend_unique_providers(
            &mut extraction.subscription_providers,
            &stages.extractor.model,
        );
    } else if ext_dollars.is_none() {
        extraction.unpriced_runs += 1;
    } else {
        extraction.dollars += ext_dollars.unwrap_or(0.0);
    }

    audit.runs += 1;
    merge_tokens(&mut audit.tokens, &stages.auditor.steps);
    let aud_dollars = catalog.stage_dollars(&stages.auditor.model, &stages.auditor.steps);
    if is_subscription_model(&stages.auditor.model) {
        audit.subscription_runs = Some(audit.subscription_runs.unwrap_or(0) + 1);
        extend_unique_providers(&mut audit.subscription_providers, &stages.auditor.model);
    } else if aud_dollars.is_none() {
        audit.unpriced_runs += 1;
    } else {
        audit.dollars += aud_dollars.unwrap_or(0.0);
    }

    let run_dollars = match (ext_dollars, aud_dollars) {
        (None, None) => None,
        _ => Some(ext_dollars.unwrap_or(0.0) + aud_dollars.unwrap_or(0.0)),
    };
    let subscription_runs = [(&stages.extractor.model), (&stages.auditor.model)]
        .iter()
        .filter(|model| is_subscription_model(model))
        .count();
    let mut all_steps = stages.extractor.steps.clone();
    all_steps.extend(stages.auditor.steps.iter().cloned());
    let (sub_runs, sub_providers) = if subscription_runs > 0 {
        (
            Some(subscription_runs),
            Some(subscription_labels([
                stages.extractor.model.as_str(),
                stages.auditor.model.as_str(),
            ])),
        )
    } else {
        (None, None)
    };
    runs.push(RecentRun {
        subscription_runs: sub_runs,
        subscription_providers: sub_providers,
        started_at: run.started_at,
        at: run.at.clone(),
        duration_ms: run.duration_ms,
        kind: "extraction".to_string(),
        title: title.to_string(),
        dollars: run_dollars,
        tokens: sum_steps(&all_steps),
        merged: run.stats.clone(),
    });
}

/// Pi `calculateCost` arithmetic (`pi-ai/dist/models.js:691-715`),
/// rates USD per 1M tokens. Tier selection counts
/// input+cacheRead+cacheWrite strictly above a tier's threshold
/// (highest matched threshold wins). The saved-usage shape carries
/// no image-token split, so when an `imageOutput` rate exists all
/// output prices at it, exactly as Pi does with `imageOutput`
/// undefined on the usage.
fn calculate_cost(
    cost: &ModelCost,
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
    cache_write_1h: f64,
) -> f64 {
    #[derive(Clone, Copy)]
    struct Rates {
        input: f64,
        output: f64,
        cache_read: f64,
        cache_write: f64,
    }
    let tier_tokens = input + cache_read + cache_write;
    let mut rates = Rates {
        input: cost.input,
        output: cost.output,
        cache_read: cost.cache_read,
        cache_write: cost.cache_write,
    };
    let mut matched_threshold = -1.0_f64;
    for tier in cost.tiers.as_deref().unwrap_or(&[]) {
        if tier_tokens > tier.input_tokens_above && tier.input_tokens_above > matched_threshold {
            rates = Rates {
                input: tier.input,
                output: tier.output,
                cache_read: tier.cache_read,
                cache_write: tier.cache_write,
            };
            matched_threshold = tier.input_tokens_above;
        }
    }
    let long_write = cache_write_1h;
    let short_write = cache_write - long_write;
    let image_rate = cost.image_output;
    let image_tokens = if image_rate.is_some() { output } else { 0.0 };
    let input_cost = (rates.input / 1_000_000.0) * input;
    let output_cost = (rates.output * (output - image_tokens)
        + image_rate.unwrap_or(0.0) * image_tokens)
        / 1_000_000.0;
    let cache_read_cost = (rates.cache_read / 1_000_000.0) * cache_read;
    let cache_write_cost =
        (rates.cache_write * short_write + rates.input * 2.0 * long_write) / 1_000_000.0;
    input_cost + output_cost + cache_read_cost + cache_write_cost
}

#[cfg(test)]
mod tests {
    use super::*;
    use lh_pi_protocol::ModelCostTier;

    // Fixture rates are the Pi catalog values the TS pricing tests pin
    // (usage.test.ts:26-38, pricing-native-parity.test.ts:13-26):
    //   openrouter:z-ai/glm-5.3-flash  0.15 / 0.5 / 0.03 / 0
    //   anthropic:claude-haiku-4-5     1 / 5 / 0.1 / 1.25
    //   openrouter:openai/gpt-6.1-sol  2 / 10 / 0.1 / 2.5, tier >272000: 4 / 15 / 0.2 / 5
    //   openai:gpt-5                   1.25 / 10 / 0.125 / 0
    fn glm() -> ModelCost {
        ModelCost {
            input: 0.15,
            output: 0.5,
            cache_read: 0.03,
            cache_write: 0.0,
            image_output: None,
            tiers: None,
        }
    }
    fn haiku() -> ModelCost {
        ModelCost {
            input: 1.0,
            output: 5.0,
            cache_read: 0.1,
            cache_write: 1.25,
            image_output: None,
            tiers: None,
        }
    }
    fn sol() -> ModelCost {
        ModelCost {
            input: 2.0,
            output: 10.0,
            cache_read: 0.1,
            cache_write: 2.5,
            image_output: None,
            tiers: Some(vec![ModelCostTier {
                input: 4.0,
                output: 15.0,
                cache_read: 0.2,
                cache_write: 5.0,
                input_tokens_above: 272_000.0,
            }]),
        }
    }
    fn gpt5() -> ModelCost {
        ModelCost {
            input: 1.25,
            output: 10.0,
            cache_read: 0.125,
            cache_write: 0.0,
            image_output: None,
            tiers: None,
        }
    }

    fn catalog() -> PriceCatalog {
        PriceCatalog::from_costs([
            ("openrouter:z-ai/glm-5.3-flash".to_string(), glm()),
            ("anthropic:claude-haiku-4-5".to_string(), haiku()),
            ("openrouter:openai/gpt-6.1-sol".to_string(), sol()),
            ("openai:gpt-5".to_string(), gpt5()),
            // Exclusion proofs: entries exist but must never price.
            ("claude-code:sonnet".to_string(), gpt5()),
            ("custom:m".to_string(), gpt5()),
            ("chatgpt:gpt-5".to_string(), gpt5()),
        ])
    }

    fn call(input: Option<f64>, output: Option<f64>) -> CallUsage {
        CallUsage {
            input_tokens: input,
            output_tokens: output,
            ..Default::default()
        }
    }

    fn step(input: f64, output: f64) -> CallUsage {
        CallUsage {
            input_tokens: Some(input),
            output_tokens: Some(output),
            cache_read_tokens: Some(0.0),
            reasoning_tokens: Some(0.0),
            ..Default::default()
        }
    }

    fn turn(id: &str, model: &str, steps: Vec<CallUsage>) -> TurnUsage {
        TurnUsage {
            id: id.to_string(),
            message_id: "m1".to_string(),
            at: "x".to_string(),
            model: model.to_string(),
            steps,
            extra: Default::default(),
        }
    }

    fn close(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("priced");
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }

    // parity: learnharness/tests/usage.test.ts:16-24 — prices.ts sumSteps
    #[test]
    fn sum_steps_absent_stays_absent_and_unknown_1h_split_stays_unknown() {
        let a = CallUsage {
            input_tokens: Some(100.0),
            output_tokens: Some(20.0),
            ..Default::default()
        };
        let b = CallUsage {
            input_tokens: Some(50.0),
            output_tokens: Some(10.0),
            cache_read_tokens: Some(30.0),
            ..Default::default()
        };
        let sum = sum_steps(&[a, b]);
        assert_eq!(sum.input_tokens, Some(150.0));
        assert_eq!(sum.output_tokens, Some(30.0));
        assert_eq!(sum.cache_read_tokens, Some(30.0));
        assert_eq!(sum.cache_write_tokens, None);
        assert_eq!(sum_steps(&[call(None, None)]).input_tokens, None);
        let w1 = CallUsage {
            cache_write_tokens: Some(10.0),
            ..Default::default()
        };
        let w2 = CallUsage {
            cache_write_tokens: Some(20.0),
            cache_write_1h_tokens: Some(5.0),
            ..Default::default()
        };
        assert_eq!(sum_steps(&[w1, w2]).cache_write_1h_tokens, None);
    }

    // parity: learnharness/tests/usage.test.ts:26-31
    #[test]
    fn call_cost_prices_fresh_input_without_subtracting_caches() {
        let cat = catalog();
        let usage = CallUsage {
            input_tokens: Some(100_000.0),
            output_tokens: Some(20_000.0),
            cache_read_tokens: Some(10_000.0),
            ..Default::default()
        };
        close(
            cat.call_cost(&usage, "openrouter:z-ai/glm-5.3-flash"),
            0.015 + 0.0003 + 0.01,
        );
        let usage2 = CallUsage {
            input_tokens: Some(10_000.0),
            output_tokens: Some(1_000.0),
            cache_read_tokens: Some(70_000.0),
            ..Default::default()
        };
        close(
            cat.call_cost(&usage2, "openrouter:openai/gpt-6.1-sol"),
            0.037,
        );
    }

    // parity: learnharness/tests/usage.test.ts:33-38
    #[test]
    fn cache_writes_price_short_and_1h_and_reject_unknown_splits() {
        let cat = catalog();
        let usage = CallUsage {
            input_tokens: Some(1_000_000.0),
            output_tokens: Some(0.0),
            cache_write_tokens: Some(500_000.0),
            cache_write_1h_tokens: Some(0.0),
            ..Default::default()
        };
        close(cat.call_cost(&usage, "anthropic:claude-haiku-4-5"), 1.625);
        let long = CallUsage {
            cache_write_1h_tokens: Some(200_000.0),
            ..usage.clone()
        };
        close(cat.call_cost(&long, "anthropic:claude-haiku-4-5"), 1.775);
        let unknown = CallUsage {
            cache_write_1h_tokens: None,
            ..usage
        };
        assert_eq!(cat.call_cost(&unknown, "anthropic:claude-haiku-4-5"), None);
    }

    // parity: learnharness/tests/usage.test.ts:40-44 + pricing.ts:28
    #[test]
    fn unknown_missing_or_invalid_usage_is_null_never_fake_zero() {
        let cat = catalog();
        assert_eq!(
            cat.call_cost(&call(Some(0.0), Some(0.0)), "not/a-model"),
            None
        );
        assert_eq!(cat.call_cost(&call(Some(1.0), None), "openai:gpt-5"), None);
        for value in [-1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                cat.call_cost(&call(Some(value), Some(0.0)), "openai:gpt-5"),
                None
            );
        }
        // 1h bucket larger than all writes (pricing.ts:28).
        let over = CallUsage {
            input_tokens: Some(1.0),
            output_tokens: Some(1.0),
            cache_write_tokens: Some(10.0),
            cache_write_1h_tokens: Some(11.0),
            ..Default::default()
        };
        assert_eq!(cat.call_cost(&over, "openai:gpt-5"), None);
        // Exclusions price nothing even with catalog rates present
        // (pricing.ts:16; claude-code-usage.test.tsx:20,45,
        // custom-provider-lifecycle.test.ts:86, chatgpt-usage.test.ts:13).
        let priced = call(Some(1_000.0), Some(100.0));
        assert_eq!(cat.call_cost(&priced, "claude-code:sonnet"), None);
        assert_eq!(cat.call_cost(&priced, "custom:m"), None);
        assert_eq!(cat.call_cost(&priced, "chatgpt:gpt-5"), None);
        assert_eq!(
            cat.call_cost(&priced, "github-copilot-subscription:gpt-5"),
            None
        );
    }

    // parity: learnharness/tests/usage.test.ts:46-53
    #[test]
    fn turn_and_session_costs_sum_calls_and_count_unpriced_separately() {
        let cat = catalog();
        let t = turn(
            "t1",
            "openrouter:z-ai/glm-5.3-flash",
            vec![step(10_000.0, 2_000.0), step(12_000.0, 1_000.0)],
        );
        let t2 = turn("t2", "not/a-model", t.steps.clone());
        let totals = cat.session_cost(&[t.clone(), t2]);
        assert_eq!(totals.unpriced, 1);
        assert_eq!(totals.cost, cat.turn_cost(&t).unwrap());
        assert_eq!(totals.turn_costs["t1"], Some(totals.cost));
        assert_eq!(totals.turn_costs["t2"], None);
        assert_eq!(totals.priced_count(2), 1);
    }

    // parity: learnharness/tests/chatgpt-usage.test.ts:11-19
    #[test]
    fn subscription_turns_are_neither_dollars_nor_unpriced_mistakes() {
        let cat = catalog();
        let plan_step = CallUsage {
            input_tokens: Some(1_000.0),
            output_tokens: Some(100.0),
            ..Default::default()
        };
        let plan = turn("scratch-turn", "chatgpt:gpt-5", vec![plan_step.clone()]);
        assert_eq!(cat.turn_cost(&turn("e", "chatgpt:gpt-5", vec![])), None);
        let totals = cat.session_cost(&[plan.clone(), turn("plan-empty", "chatgpt:gpt-5", vec![])]);
        assert_eq!(totals.cost, 0.0);
        assert_eq!(totals.unpriced, 0);
        assert_eq!(totals.subscription, Some(2));
        assert_eq!(
            totals.subscription_providers,
            Some(vec!["ChatGPT".to_string()])
        );
        assert_eq!(totals.turn_costs["scratch-turn"], None);

        let api = turn("api", "openai:gpt-5", vec![plan_step]);
        let unknown = turn("u", "unknown:missing", vec![step(1.0, 1.0)]);
        let mixed = cat.session_cost(&[plan, api.clone(), unknown]);
        assert_eq!(mixed.cost, cat.turn_cost(&api).unwrap());
        assert_eq!(mixed.unpriced, 1);
        assert_eq!(mixed.subscription, Some(1));
    }

    // parity: learnharness/tests/pricing-native-parity.test.ts:13-26 —
    // tier threshold applies to input+cacheRead+cacheWrite, strictly above.
    #[test]
    fn tier_boundary_pricing_matches_calculate_cost() {
        let cat = catalog();
        let at = |input: f64| CallUsage {
            input_tokens: Some(input),
            output_tokens: Some(1_000.0),
            cache_read_tokens: Some(10_000.0),
            cache_write_tokens: Some(2_000.0),
            cache_write_1h_tokens: Some(500.0),
            reasoning_tokens: Some(500.0),
            ..Default::default()
        };
        // 260_000 + 12_000 = 272_000, not above the tier: base rates.
        close(
            cat.call_cost(&at(260_000.0), "openrouter:openai/gpt-6.1-sol"),
            0.53675,
        );
        // One token more: tier rates.
        close(
            cat.call_cost(&at(260_001.0), "openrouter:openai/gpt-6.1-sol"),
            1.068504,
        );
    }

    // parity: pricing.ts:29-32 old-record split rule, both directions.
    #[test]
    fn missing_1h_split_prices_only_when_writes_cost_exactly_double_input() {
        let flat = ModelCost {
            input: 1.0,
            output: 1.0,
            cache_read: 1.0,
            cache_write: 2.0,
            image_output: None,
            tiers: None,
        };
        let tiered_bad = ModelCost {
            tiers: Some(vec![ModelCostTier {
                input: 1.0,
                output: 1.0,
                cache_read: 1.0,
                cache_write: 3.0,
                input_tokens_above: 1_000.0,
            }]),
            ..flat.clone()
        };
        let cat = PriceCatalog::from_costs([
            ("fixture:flat2x".to_string(), flat),
            ("fixture:tierbad".to_string(), tiered_bad),
        ]);
        let usage = CallUsage {
            input_tokens: Some(100.0),
            output_tokens: Some(0.0),
            cache_write_tokens: Some(50.0),
            ..Default::default()
        };
        close(cat.call_cost(&usage, "fixture:flat2x"), 0.0002);
        assert_eq!(cat.call_cost(&usage, "fixture:tierbad"), None);
    }

    // pi-ai calculateCost imageOutput handling (models.js:704-709):
    // no saved image split => all output at the image rate.
    #[test]
    fn image_output_rate_prices_all_output_when_present() {
        let img = ModelCost {
            input: 1.0,
            output: 10.0,
            cache_read: 0.0,
            cache_write: 0.0,
            image_output: Some(3.0),
            tiers: None,
        };
        let cat = PriceCatalog::from_costs([("fixture:img".to_string(), img)]);
        close(
            cat.call_cost(&call(Some(1_000.0), Some(1_000.0)), "fixture:img"),
            0.004,
        );
    }

    // parity: learnharness/tests/pricing-native-parity.test.ts:28-45
    #[test]
    fn job_cost_preserves_per_call_tiers_and_rejects_tiered_aggregates() {
        let cat = catalog();
        let model = "openrouter:openai/gpt-6.1-sol";
        let make_step = || CallUsage {
            input_tokens: Some(136_000.0),
            output_tokens: Some(1_000.0),
            cache_read_tokens: Some(10_000.0),
            cache_write_tokens: Some(2_000.0),
            cache_write_1h_tokens: Some(500.0),
            reasoning_tokens: Some(500.0),
            ..Default::default()
        };
        assert_eq!(cat.job_cost(None), None);
        let total = accumulate_job_usage(
            Some(accumulate_job_usage(None, model, &make_step())),
            model,
            &make_step(),
        );
        assert_eq!(total.calls.as_ref().map(Vec::len), Some(2));
        assert_eq!(total.cache_write_1h_tokens, Some(1_000.0));
        assert_eq!(
            total
                .last_step
                .as_ref()
                .and_then(|s| s.cache_write_1h_tokens),
            Some(500.0)
        );
        // Two base-rate calls: 2 × 0.28875.
        close(cat.job_cost(Some(&total)), 0.5775);
        let no_calls = JobUsage {
            calls: None,
            ..total.clone()
        };
        assert_eq!(
            cat.job_cost(Some(&no_calls)),
            None,
            "tiered aggregate is unknown"
        );
        // Resuming a legacy aggregate never reconstructs its calls.
        let resumed = accumulate_job_usage(Some(no_calls.clone()), model, &make_step());
        assert_eq!(resumed.calls, None);
        // A legacy one-call job is fully reconstructible from its total.
        let legacy_one = JobUsage {
            calls: None,
            steps: 1,
            ..accumulate_job_usage(None, model, &make_step())
        };
        close(cat.job_cost(Some(&legacy_one)), 0.28875);
    }

    // parity: learnharness/tests/usage.test.ts:55-59 legacy flat-rate job
    #[test]
    fn legacy_flat_rate_job_remains_priceable() {
        let cat = catalog();
        let job = JobUsage {
            model: "openrouter:z-ai/glm-5.3-flash".to_string(),
            input_tokens: Some(1_000_000.0),
            output_tokens: Some(100_000.0),
            cache_read_tokens: Some(0.0),
            cache_write_tokens: Some(0.0),
            reasoning_tokens: Some(0.0),
            steps: 4,
            ..Default::default()
        };
        assert!(cat.job_cost(Some(&job)).is_some_and(|c| c > 0.0));
    }

    fn priced_step(input: f64, output: f64) -> CallUsage {
        // cost-summary.test.ts step(): cacheReadTokens 0, cacheWrite undefined.
        CallUsage {
            input_tokens: Some(input),
            output_tokens: Some(output),
            cache_read_tokens: Some(0.0),
            reasoning_tokens: Some(0.0),
            ..Default::default()
        }
    }

    fn extraction_run(started_at: i64, extractor: &str, auditor: &str) -> ExtractionRunUsage {
        ExtractionRunUsage {
            started_at,
            at: format!("t{started_at}"),
            duration_ms: 10_000,
            stats: None,
            stages: Some(ExtractionStages {
                extractor: ExtractionStageUsage {
                    model: extractor.to_string(),
                    steps: vec![priced_step(1_000.0, 200.0)],
                },
                auditor: ExtractionStageUsage {
                    model: auditor.to_string(),
                    steps: vec![priced_step(2_000.0, 100.0)],
                },
            }),
        }
    }

    const PRICED: &str = "openrouter:z-ai/glm-5.3-flash";

    // parity: learnharness/tests/cost-summary.test.ts:48-72
    #[test]
    fn graph_summary_folds_both_channels_newest_first() {
        let cat = catalog();
        let s = cat.graph_cost_summary(&CostSummaryInput {
            chats: vec![ChatRuns {
                title: "Testing session".into(),
                extractions: vec![extraction_run(100, PRICED, PRICED)],
            }],
            sources: vec![SourceRuns {
                file_path: "/vault/modal.md".into(),
                extractions: vec![extraction_run(200, PRICED, PRICED)],
            }],
            recent_cap: None,
        });
        let ext_step = cat.call_cost(&priced_step(1_000.0, 200.0), PRICED).unwrap();
        let aud_step = cat.call_cost(&priced_step(2_000.0, 100.0), PRICED).unwrap();
        close(Some(s.stages.extraction.dollars), ext_step * 2.0);
        close(Some(s.stages.audit.dollars), aud_step * 2.0);
        assert_eq!(s.stages.extraction.runs, 2);
        assert_eq!(s.stages.extraction.tokens.input_tokens, Some(2_000.0));
        assert_eq!(s.stages.audit.tokens.output_tokens, Some(200.0));
        close(Some(s.total_dollars), ext_step * 2.0 + aud_step * 2.0);
        let titles: Vec<&str> = s.runs.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["/vault/modal.md", "Testing session"]);
        assert!(s.runs.iter().all(|r| r.kind == "extraction"));
        assert_eq!(s.unpriced_runs, 0);
    }

    // parity: learnharness/tests/cost-summary.test.ts:74-87
    #[test]
    fn graph_summary_unpriced_models_counted_and_run_null_only_when_both_unpriced() {
        let cat = catalog();
        let s = cat.graph_cost_summary(&CostSummaryInput {
            chats: vec![ChatRuns {
                title: "partial".into(),
                extractions: vec![extraction_run(100, PRICED, "unknown-model")],
            }],
            sources: vec![SourceRuns {
                file_path: "/vault/x.md".into(),
                extractions: vec![extraction_run(200, "unknown-model", "unknown-model")],
            }],
            recent_cap: None,
        });
        assert_eq!(s.stages.audit.unpriced_runs, 2);
        assert_eq!(s.stages.audit.dollars, 0.0);
        assert_eq!(s.stages.extraction.unpriced_runs, 1);
        assert_eq!(s.runs[0].dollars, None);
        assert!(s.runs[1].dollars.is_some());
        assert_eq!(s.unpriced_runs, 1);
    }

    // parity: learnharness/tests/cost-summary.test.ts:89-113
    #[test]
    fn graph_summary_recent_cap_and_empty_and_failed_runs() {
        let cat = catalog();
        let extractions: Vec<_> = [100, 200, 300, 400]
            .into_iter()
            .map(|n| extraction_run(n, PRICED, PRICED))
            .collect();
        let s = cat.graph_cost_summary(&CostSummaryInput {
            chats: vec![ChatRuns {
                title: "chat".into(),
                extractions,
            }],
            sources: vec![],
            recent_cap: Some(2),
        });
        assert_eq!(s.runs.len(), 2);
        assert_eq!(
            s.runs.iter().map(|r| r.started_at).collect::<Vec<_>>(),
            [400, 300]
        );
        assert_eq!(s.stages.extraction.runs, 4);
        assert_eq!(s.runs[0].merged, None, "failed runs carry no merged stats");

        let empty = cat.graph_cost_summary(&CostSummaryInput::default());
        assert_eq!(empty.total_dollars, 0.0);
        assert!(empty.runs.is_empty());
        assert_eq!(empty.stages.extraction.tokens.input_tokens, None);
    }

    // parity: learnharness/tests/chatgpt-usage.test.ts:24-34 (graph part)
    #[test]
    fn graph_summary_keeps_subscription_stages_separate() {
        let cat = catalog();
        let mut run = extraction_run(1, "chatgpt:gpt-5", "chatgpt:gpt-5");
        run.stages.as_mut().unwrap().auditor.steps = vec![];
        let s = cat.graph_cost_summary(&CostSummaryInput {
            chats: vec![ChatRuns {
                title: "Scratch".into(),
                extractions: vec![run],
            }],
            sources: vec![],
            recent_cap: None,
        });
        assert_eq!(s.unpriced_runs, 0);
        assert_eq!(s.subscription_runs, Some(2));
        assert_eq!(s.stages.extraction.unpriced_runs, 0);
        assert_eq!(s.stages.audit.unpriced_runs, 0);
        assert_eq!(s.runs[0].dollars, None);

        let mut mixed = extraction_run(1, "chatgpt:gpt-5", "openai:gpt-5");
        mixed.stages.as_mut().unwrap().extractor.steps = vec![priced_step(1_000.0, 100.0)];
        mixed.stages.as_mut().unwrap().auditor.steps = vec![priced_step(1_000.0, 100.0)];
        let s2 = cat.graph_cost_summary(&CostSummaryInput {
            chats: vec![ChatRuns {
                title: "Scratch".into(),
                extractions: vec![mixed],
            }],
            sources: vec![],
            recent_cap: None,
        });
        assert_eq!(s2.subscription_runs, Some(1));
        close(
            Some(s2.total_dollars),
            cat.call_cost(&priced_step(1_000.0, 100.0), "openai:gpt-5")
                .unwrap(),
        );
        assert_eq!(s2.runs[0].subscription_runs, Some(1));
        assert_eq!(s2.unpriced_runs, 0);
    }

    // parity: prices.ts:50-65 (no dedicated TS test; derived from the fold)
    #[test]
    fn session_cache_hit_rate_weights_by_prompt_tokens() {
        let t = turn(
            "t",
            "openai:gpt-5",
            vec![
                CallUsage {
                    input_tokens: Some(100.0),
                    cache_read_tokens: Some(50.0),
                    cache_write_tokens: Some(50.0),
                    ..Default::default()
                },
                CallUsage {
                    input_tokens: Some(100.0),
                    cache_read_tokens: Some(50.0),
                    cache_write_tokens: Some(0.0),
                    ..Default::default()
                },
            ],
        );
        let rate = session_cache_hit_rate(&[t]).unwrap();
        assert!((rate - 100.0 / 350.0).abs() < 1e-12);
        let missing = turn("t2", "openai:gpt-5", vec![call(None, Some(1.0))]);
        assert_eq!(session_cache_hit_rate(&[missing]), None);
        let no_reads = turn("t3", "openai:gpt-5", vec![step(100.0, 10.0)]);
        assert_eq!(session_cache_hit_rate(&[no_reads]), None);
    }

    // from_models keeps only models carrying rates (models.list shape).
    #[test]
    fn catalog_from_models_skips_rateless_models() {
        let with_cost = ModelInfo {
            provider: "openai".into(),
            id: "gpt-5".into(),
            name: None,
            api: None,
            reasoning: false,
            input: vec![],
            context_window: None,
            max_tokens: None,
            thinking_levels: vec![],
            key_present: false,
            cost: Some(gpt5()),
            input_limits: None,
        };
        let without = ModelInfo {
            id: "free".into(),
            ..with_cost.clone()
        };
        let without = ModelInfo {
            cost: None,
            ..without
        };
        let cat = PriceCatalog::from_models(&[with_cost, without]);
        assert!(cat
            .call_cost(&step(1_000.0, 100.0), "openai:gpt-5")
            .is_some());
        assert_eq!(cat.call_cost(&step(1_000.0, 100.0), "openai:free"), None);
    }
}
