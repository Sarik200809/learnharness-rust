//! Graph read model: the home view snapshot, the pipeline cost pill, the
//! in-flight extraction status feed, and the graph revision stamp.
//!
//! TS: `graphView`/`graphCosts`/`graphRevision`
//! (`src/server/graph.ts:22-73`), `graphSnapshot` (`src/core/graph.ts:510-607`),
//! `graphCostSummary` (`src/core/cost-summary.ts:124-192`), and the thin
//! routes `GET /api/graph`, `GET /api/graph/costs`,
//! `GET /api/graph/status` (`app/api/graph/{route,costs/route,status/route}.ts`).
//! Spec 04 §2.12-§2.14. Pure reads over the ledgers on every call — TS
//! re-reads the stores per snapshot and so does this (no caching).
//!
//! Hulls: the snapshot's `clusters` are birth-session member lists only
//! (`contracts/graph.ts:273-281` — "Hull + centroid are renderer
//! concerns"); polygon hull geometry is computed canvas-side from member
//! positions and is NOT part of the wire shape, so none is built here.

use std::collections::{HashMap, HashSet};

use lh_core::chat::{CallUsage, ChatRecord, ExtractionRunUsage as CoreExtractionRunUsage};
use lh_core::graph::{GraphChain, GraphNode};
use lh_core::session_clusters::{
    BirthSessionCluster, attach_imp_to_communities, birth_session_partition,
};
use serde_json::{Map, Value};

use crate::app::{App, AppError};
use crate::pricing::{
    ChatRuns, CostSummaryInput, EmissionStats as PricingEmissionStats, ExtractionRunUsage,
    ExtractionStageUsage as PricingStageUsage, ExtractionStages as PricingStages, PriceCatalog,
    SourceRuns, StageCost,
};

/// Communities below this many PROPOSITIONS are not rendered — the hull
/// presentation rule. TS: `MIN_CLUSTER_SIZE` (`src/core/clusters.ts:14`);
/// the filter lives here in the snapshot, not in the settler.
const MIN_CLUSTER_SIZE: usize = 3;

// ─── graph view ─────────────────────────────────────────────────────────────

fn node_value(node: &GraphNode) -> Value {
    serde_json::to_value(node).unwrap_or(Value::Null)
}

fn chain_value(chain: &GraphChain) -> Value {
    serde_json::to_value(chain).unwrap_or(Value::Null)
}

/// A chat record's title the TS way: the typed `title` field, with the
/// `?? summary.id` fallback applied by the caller when the key is absent
/// or not a string (TS records always carry a string title).
fn record_title(record: &ChatRecord) -> Option<String> {
    record
        .0
        .get("title")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The home graph view payload. TS: `graphView` (`server/graph.ts:22-26`)
/// → `graphSnapshot` (`core/graph.ts:510-607`); served by
/// `GET /api/graph`. Key order is the TS return literal's:
/// `nodes, propositions, edges, logicalEdges, impLinks, chains, sessions,
/// fileSources, nodeSessions, clusters`, plus `positions` only when the
/// positions ledger is non-empty.
///
/// parity: learnharness/src/core/graph.ts:594-606 — spec 04 §2.14
pub fn graph_view(app: &App) -> Result<Value, AppError> {
    // TS reads the organization first (server/graph.ts:23), then the
    // ledgers inside graphSnapshot. A format-stamp refusal from either
    // store surfaces as the TS throw does.
    let organization = app
        .inner
        .source_organization
        .read()
        .map_err(|e| AppError::Store(e.to_string()))?;
    let mut source_names: HashMap<String, String> = HashMap::new();
    for (id, placement) in organization.placements() {
        if let Some(name) = placement.name {
            source_names.insert(id, name);
        }
    }

    let graph_store = &app.inner.graph;
    let node_lines = graph_store
        .read_nodes()
        .map_err(|e| AppError::Store(e.to_string()))?;
    let chain_lines = graph_store
        .read_chains()
        .map_err(|e| AppError::Store(e.to_string()))?;
    let graph = lh_core::graph::get_graph(&node_lines, &chain_lines);
    let view = lh_core::graph::derive_view(&graph);

    // nodeChats (core/graph.ts:519-530): over the VIEW nodes (propositions
    // plus derived imp nodes), provenance points in order, distinct per node.
    let mut node_chats: Vec<(String, Vec<String>)> = Vec::new();
    let mut node_chat_index: HashMap<String, usize> = HashMap::new();
    for node in &view.nodes {
        let idx = match node_chat_index.get(&node.id) {
            Some(&i) => i,
            None => {
                node_chat_index.insert(node.id.clone(), node_chats.len());
                node_chats.push((node.id.clone(), Vec::new()));
                node_chats.len() - 1
            }
        };
        for point in &node.provenance {
            if !node_chats[idx].1.contains(&point.chat_id) {
                node_chats[idx].1.push(point.chat_id.clone());
            }
        }
    }
    // sourceIds in first-seen order (core/graph.ts:534-537).
    let mut source_ids: Vec<String> = Vec::new();
    let mut seen_sources: HashSet<String> = HashSet::new();
    for (_, chats) in &node_chats {
        for id in chats {
            if seen_sources.insert(id.clone()) {
                source_ids.push(id.clone());
            }
        }
    }
    // One read of the sources map per snapshot (core/graph.ts:542).
    let sources = graph_store
        .read_sources()
        .map_err(|e| AppError::Store(e.to_string()))?;
    let source_paths: HashMap<String, String> = sources
        .iter()
        .map(|s| (s.id.clone(), s.file_path.clone()))
        .collect();

    let mut sessions: Map<String, Value> = Map::new();
    let mut file_sources: Map<String, Value> = Map::new();
    for id in &source_ids {
        // Chat precedence (core/graph.ts:543-551): a live chat record wins;
        // otherwise the notes file path, when the source record exists.
        let chat = app.inner.chats.load(id).ok().flatten();
        if let Some(record) = chat {
            let title = record_title(&record).unwrap_or_default();
            sessions.insert(id.clone(), Value::String(title));
            continue;
        }
        if let Some(file_path) = source_paths.get(id) {
            file_sources.insert(id.clone(), Value::String(file_path.clone()));
        }
    }

    // nodeSessions (core/graph.ts:553-557): known sources only, omitted
    // when a node resolves to none.
    let mut node_sessions: Map<String, Value> = Map::new();
    for (node_id, chats) in &node_chats {
        let ids: Vec<Value> = chats
            .iter()
            .filter(|id| {
                sessions.contains_key(id.as_str()) || file_sources.contains_key(id.as_str())
            })
            .map(|id| Value::String(id.clone()))
            .collect();
        if !ids.is_empty() {
            node_sessions.insert(node_id.clone(), Value::Array(ids));
        }
    }

    // Birth-session clusters over the PROPOSITIONS (core/graph.ts:569-587):
    // partition, MIN_CLUSTER_SIZE filter (counting propositions), label
    // join, then imp-node attachment after the filter.
    let mut communities: Vec<BirthSessionCluster> = birth_session_partition(&graph.nodes)
        .into_iter()
        .filter(|c| c.members.len() >= MIN_CLUSTER_SIZE)
        .collect();
    attach_imp_to_communities(&mut communities, &graph.nodes, &graph.chains);
    let clusters: Vec<Value> = communities
        .iter()
        .map(|community| {
            let id = community.id.clone().unwrap_or_default();
            let label = match sessions.get(&id) {
                Some(Value::String(title)) => Value::String(title.clone()),
                _ => match file_sources.get(&id) {
                    Some(Value::String(file)) => {
                        Value::String(source_names.get(&id).cloned().unwrap_or_else(|| {
                            lh_store::source_organization::source_file_label(file)
                        }))
                    }
                    _ => Value::Null,
                },
            };
            let mut map = Map::new();
            map.insert("id".to_string(), Value::String(id));
            map.insert("label".to_string(), label);
            map.insert(
                "members".to_string(),
                Value::Array(
                    community
                        .members
                        .iter()
                        .map(|m| Value::String(m.clone()))
                        .collect(),
                ),
            );
            Value::Object(map)
        })
        .collect();

    let edges: Vec<Value> = view
        .edges
        .iter()
        .map(|e| {
            let mut map = Map::new();
            map.insert("from".to_string(), Value::String(e.from.clone()));
            map.insert("to".to_string(), Value::String(e.to.clone()));
            Value::Object(map)
        })
        .collect();
    let logical_edges: Vec<Value> = view
        .logical_edges
        .iter()
        .map(|e| {
            let mut map = Map::new();
            map.insert("from".to_string(), Value::String(e.from.clone()));
            map.insert("to".to_string(), Value::String(e.to.clone()));
            Value::Object(map)
        })
        .collect();
    let imp_links: Vec<Value> = view
        .imp_links
        .iter()
        .map(|link| {
            let mut map = Map::new();
            map.insert("id".to_string(), Value::String(link.id.clone()));
            map.insert(
                "premises".to_string(),
                Value::Array(
                    link.premises
                        .iter()
                        .map(|p| Value::String(p.clone()))
                        .collect(),
                ),
            );
            map.insert(
                "conclusion".to_string(),
                Value::String(link.conclusion.clone()),
            );
            Value::Object(map)
        })
        .collect();

    let mut out = Map::new();
    out.insert(
        "nodes".to_string(),
        Value::Array(view.nodes.iter().map(node_value).collect()),
    );
    out.insert(
        "propositions".to_string(),
        Value::Array(graph.nodes.iter().map(node_value).collect()),
    );
    out.insert("edges".to_string(), Value::Array(edges));
    out.insert("logicalEdges".to_string(), Value::Array(logical_edges));
    out.insert("impLinks".to_string(), Value::Array(imp_links));
    out.insert(
        "chains".to_string(),
        Value::Array(graph.chains.iter().map(chain_value).collect()),
    );
    out.insert("sessions".to_string(), Value::Object(sessions));
    out.insert("fileSources".to_string(), Value::Object(file_sources));
    out.insert("nodeSessions".to_string(), Value::Object(node_sessions));
    out.insert("clusters".to_string(), Value::Array(clusters));
    let positions = graph_store.read_positions();
    if !positions.is_empty() {
        out.insert("positions".to_string(), Value::Object(positions));
    }
    Ok(Value::Object(out))
}

// ─── graph costs ────────────────────────────────────────────────────────────

fn convert_stage(stage: &lh_core::chat::ExtractionStageUsage) -> PricingStageUsage {
    PricingStageUsage {
        model: stage.model.clone(),
        steps: stage.steps.clone(),
    }
}

/// Adapt one stored run (`lh_core::chat::ExtractionRunUsage`, the on-disk
/// shape) to the pricing fold's mirror type. A record without stages
/// deserializes to the core default (empty model, no steps), which the
/// fold prices exactly like TS's `unknown`/empty fallback (cost-summary
/// .ts:130): unpriced, no tokens.
fn convert_run(run: &CoreExtractionRunUsage) -> ExtractionRunUsage {
    ExtractionRunUsage {
        started_at: run.started_at,
        at: run.at.clone(),
        duration_ms: run.duration_ms,
        stats: run.stats.as_ref().map(|s| PricingEmissionStats {
            nodes: s.nodes,
            chains: s.chains,
            dropped_chains: s.dropped_chains,
        }),
        stages: Some(PricingStages {
            extractor: convert_stage(&run.stages.extractor),
            auditor: convert_stage(&run.stages.auditor),
        }),
    }
}

fn record_extractions(record: &ChatRecord) -> Vec<CoreExtractionRunUsage> {
    let Some(runs) = record.0.get("extractions").and_then(Value::as_array) else {
        return Vec::new();
    };
    runs.iter()
        .filter_map(|value| match serde_json::from_value::<CoreExtractionRunUsage>(value.clone()) {
            Ok(run) => Some(run),
            Err(e) => {
                tracing::warn!(chat_id = record.id(), error = %e, "skipping unreadable extraction usage entry");
                None
            }
        })
        .collect()
}

/// Assemble the cost fold's input from the stores. TS: `graphCosts`
/// (`server/graph.ts:34-48`) — chats with at least one extraction run
/// (title from the freshly re-read record, `record.title ?? summary.id`),
/// then notes sources with at least one run. Unreadable stores fold as
/// empty: TS `listChats`/`readSources` failures throw, but the Rust
/// stores here degrade per-record (missing/corrupt reads as absent), so
/// an Err only ever means the whole listing is unavailable.
fn collect_cost_input(app: &App) -> CostSummaryInput {
    let mut chats: Vec<ChatRuns> = Vec::new();
    if let Ok(summaries) = app.inner.chats.list() {
        for summary in &summaries {
            let Some(record) = app.inner.chats.load(summary.id()).ok().flatten() else {
                continue;
            };
            let extractions = record_extractions(&record);
            if extractions.is_empty() {
                continue;
            }
            let title = record_title(&record).unwrap_or_else(|| summary.id().to_string());
            chats.push(ChatRuns {
                title,
                extractions: extractions.iter().map(convert_run).collect(),
            });
        }
    }
    let mut sources: Vec<SourceRuns> = Vec::new();
    if let Ok(list) = app.inner.graph.read_sources() {
        for source in list {
            let Some(extractions) = source.extractions.filter(|runs| !runs.is_empty()) else {
                continue;
            };
            sources.push(SourceRuns {
                file_path: source.file_path,
                extractions: extractions.iter().map(convert_run).collect(),
            });
        }
    }
    CostSummaryInput {
        chats,
        sources,
        recent_cap: None,
    }
}

/// Token totals in TS key order. Stage tokens accumulate into the
/// `ZERO_TOKENS` literal (input, output, cacheRead, cacheWrite,
/// reasoning), and `mergeTokens` assigns `cacheWrite1hTokens` after
/// those — so the 1h split serializes LAST for a stage
/// (cost-summary.ts:86-92,109-120). Absent (`None`) stays absent, never
/// `0`/`null` (prices.ts `sumSteps` law).
fn stage_tokens_value(tokens: &CallUsage) -> Value {
    let mut map = Map::new();
    let put = |map: &mut Map<String, Value>, key: &str, value: Option<f64>| {
        if let Some(v) = value {
            map.insert(key.to_string(), Value::from(v));
        }
    };
    put(&mut map, "inputTokens", tokens.input_tokens);
    put(&mut map, "outputTokens", tokens.output_tokens);
    put(&mut map, "cacheReadTokens", tokens.cache_read_tokens);
    put(&mut map, "cacheWriteTokens", tokens.cache_write_tokens);
    put(&mut map, "reasoningTokens", tokens.reasoning_tokens);
    put(&mut map, "cacheWrite1hTokens", tokens.cache_write_1h_tokens);
    Value::Object(map)
}

/// Run tokens are a fresh `sumSteps` result, whose literal order puts
/// `cacheWrite1hTokens` before `reasoningTokens` (prices.ts:30-42).
fn run_tokens_value(tokens: &CallUsage) -> Value {
    let mut map = Map::new();
    let put = |map: &mut Map<String, Value>, key: &str, value: Option<f64>| {
        if let Some(v) = value {
            map.insert(key.to_string(), Value::from(v));
        }
    };
    put(&mut map, "inputTokens", tokens.input_tokens);
    put(&mut map, "outputTokens", tokens.output_tokens);
    put(&mut map, "cacheReadTokens", tokens.cache_read_tokens);
    put(&mut map, "cacheWriteTokens", tokens.cache_write_tokens);
    put(&mut map, "cacheWrite1hTokens", tokens.cache_write_1h_tokens);
    put(&mut map, "reasoningTokens", tokens.reasoning_tokens);
    Value::Object(map)
}

fn stage_value(stage: &StageCost) -> Value {
    // `emptyStage` literal order (cost-summary.ts:94); the subscription
    // fields are assigned during the fold and serialize after `tokens`.
    let mut map = Map::new();
    map.insert("dollars".to_string(), Value::from(stage.dollars));
    map.insert("unpricedRuns".to_string(), Value::from(stage.unpriced_runs));
    map.insert("runs".to_string(), Value::from(stage.runs));
    map.insert("tokens".to_string(), stage_tokens_value(&stage.tokens));
    if let Some(runs) = stage.subscription_runs {
        map.insert("subscriptionRuns".to_string(), Value::from(runs));
    }
    if let Some(providers) = &stage.subscription_providers {
        map.insert(
            "subscriptionProviders".to_string(),
            Value::Array(providers.iter().map(|p| Value::String(p.clone())).collect()),
        );
    }
    Value::Object(map)
}

fn merged_value(stats: &PricingEmissionStats) -> Value {
    let mut map = Map::new();
    map.insert("nodes".to_string(), Value::from(stats.nodes));
    if let Some(chains) = stats.chains {
        map.insert("chains".to_string(), Value::from(chains));
    }
    if let Some(dropped) = stats.dropped_chains {
        map.insert("droppedChains".to_string(), Value::from(dropped));
    }
    Value::Object(map)
}

/// Serialize a folded summary in TS `GraphCostSummary` key order
/// (cost-summary.ts:185-191): subscription fields first when present,
/// then `totalDollars, unpricedRuns, stages, runs`.
fn summary_value(summary: &crate::pricing::GraphCostSummary) -> Value {
    let mut out = Map::new();
    if let Some(runs) = summary.subscription_runs {
        out.insert("subscriptionRuns".to_string(), Value::from(runs));
    }
    if let Some(providers) = &summary.subscription_providers {
        out.insert(
            "subscriptionProviders".to_string(),
            Value::Array(providers.iter().map(|p| Value::String(p.clone())).collect()),
        );
    }
    out.insert(
        "totalDollars".to_string(),
        Value::from(summary.total_dollars),
    );
    out.insert(
        "unpricedRuns".to_string(),
        Value::from(summary.unpriced_runs),
    );
    let mut stages = Map::new();
    stages.insert(
        "extraction".to_string(),
        stage_value(&summary.stages.extraction),
    );
    stages.insert("audit".to_string(), stage_value(&summary.stages.audit));
    out.insert("stages".to_string(), Value::Object(stages));
    let runs: Vec<Value> = summary
        .runs
        .iter()
        .map(|run| {
            let mut map = Map::new();
            if let Some(count) = run.subscription_runs {
                map.insert("subscriptionRuns".to_string(), Value::from(count));
            }
            if let Some(providers) = &run.subscription_providers {
                map.insert(
                    "subscriptionProviders".to_string(),
                    Value::Array(providers.iter().map(|p| Value::String(p.clone())).collect()),
                );
            }
            map.insert("startedAt".to_string(), Value::from(run.started_at));
            map.insert("at".to_string(), Value::String(run.at.clone()));
            map.insert("durationMs".to_string(), Value::from(run.duration_ms));
            map.insert("kind".to_string(), Value::String(run.kind.clone()));
            map.insert("title".to_string(), Value::String(run.title.clone()));
            map.insert(
                "dollars".to_string(),
                run.dollars.map(Value::from).unwrap_or(Value::Null),
            );
            map.insert("tokens".to_string(), run_tokens_value(&run.tokens));
            if let Some(merged) = &run.merged {
                map.insert("merged".to_string(), merged_value(merged));
            }
            Value::Object(map)
        })
        .collect();
    out.insert("runs".to_string(), Value::Array(runs));
    Value::Object(out)
}

/// The graph view's cost pill, priced from the startup catalog. TS:
/// `graphCosts` (`server/graph.ts:34-48`) over `GET /api/graph/costs`.
/// Dollars are inferred at read time, never stored; an unpriced model
/// contributes zero dollars but is counted, per the money-channel law.
pub fn graph_costs(app: &App) -> Value {
    graph_costs_with_catalog(app, &app.price_catalog())
}

/// [`graph_costs`] with an explicit catalog — the injection seam for
/// tests (and any future caller holding its own catalog). Production
/// reads go through [`graph_costs`].
pub fn graph_costs_with_catalog(app: &App, catalog: &PriceCatalog) -> Value {
    let input = collect_cost_input(app);
    summary_value(&catalog.graph_cost_summary(&input))
}

// ─── graph status + revision ────────────────────────────────────────────────

/// In-flight extraction runs, oldest first. TS: `GET /api/graph/status`
/// (`app/api/graph/status/route.ts:14-35`) — `{runs: [{id, chatId, title,
/// phase, startedAt, usage}]}` where `id` is the registry job key
/// (`chatId` or `chatId#i`), the title is the run's label else the chat
/// title else the chat id, chunk jobs append ` · i/n`, and `usage` is
/// the live per-stage accumulation.
///
/// Deviation: `usage` reads `{}` here — `RunningExtractionView` carries
/// no usage handle (extraction.rs), and the live accumulation stays
/// private to the extraction module this batch does not touch. An idle
/// graph (the common poll) is byte-identical either way: TS stages are
/// absent until a step bills.
pub fn graph_status(app: &App) -> Value {
    let runs: Vec<Value> = app
        .extraction_statuses()
        .iter()
        .map(|run| {
            let id = match run.part {
                Some((i, _)) => format!("{}#{i}", run.chat_id),
                None => run.chat_id.clone(),
            };
            let base = match &run.label {
                Some(label) => label.clone(),
                None => app
                    .inner
                    .chats
                    .load(&run.chat_id)
                    .ok()
                    .flatten()
                    .and_then(|record| record_title(&record))
                    .unwrap_or_else(|| run.chat_id.clone()),
            };
            let title = match run.part {
                Some((i, n)) => format!("{base} · {i}/{n}"),
                None => base,
            };
            let mut map = Map::new();
            map.insert("id".to_string(), Value::String(id));
            map.insert("chatId".to_string(), Value::String(run.chat_id.clone()));
            map.insert("title".to_string(), Value::String(title));
            map.insert(
                "phase".to_string(),
                Value::String(run.phase.as_str().to_string()),
            );
            map.insert("startedAt".to_string(), Value::from(run.started_at));
            map.insert("usage".to_string(), Value::Object(Map::new()));
            Value::Object(map)
        })
        .collect();
    let mut out = Map::new();
    out.insert("runs".to_string(), Value::Array(runs));
    Value::Object(out)
}

/// The graph's version stamp: max mtime (ms) across the graph ledgers
/// and positions — moves on any graph write, never on reads. TS:
/// `graphRevision` (`server/graph.ts:57-73`); the status route itself
/// carries no revision (it is the DELETE responses' field).
pub fn graph_revision(app: &App) -> f64 {
    app.inner.graph.revision()
}
