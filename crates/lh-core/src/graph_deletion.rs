//! Session/source deletion — PURE ledger plans (the first destructive
//! operation on the append-only graph ledgers).
//!
//! TS: `src/core/graph-deletion.ts` (`deleteSourcesTraces`,
//! `deleteNodeTraces`) — spec 04 §2.15. No IO here: the plans take raw
//! ledger lines in and return the exact ledger contents TS would have
//! passed to `GraphStore.rewriteLedgers`, the positions write TS would
//! have made (if any), and the stats TS returns. The caller applies the
//! plan through the store in TS order: one `rewriteLedgers` call, then
//! the positions write — and only when the plan carries one.
//!
//! Semantics (owner-locked, see the TS module doc):
//!
//! - `preserve-graph`: only the source's coverage/checkpoint rows die;
//!   nodes and chains are not rewritten at all (byte-identical files).
//! - `delete-nodes`: every trace dies; a node survives iff any surviving
//!   source still points at any of its lines (untouched nodes always
//!   survive). A surviving node's FIRST line keeps its identity
//!   (name/statement/createdAt) with aliases and provenance stripped;
//!   later zero-survivor lines die. Chains die when a member died in
//!   this deletion or this deletion emptied their provenance; a chain
//!   that never had provenance rides untouched.
//! - Positions prune by **id sets** (`graph-deletion.ts:226-238`): a
//!   position survives iff its id is a live node or was never a known
//!   node AND its id is not a dead chain id. Dead chain ids are the
//!   chain-line ids with NO surviving line of that id — a surviving
//!   stripped chain keeps its `arg_` position (pinned by
//!   `tests/graph.test.ts:882-943`). The positions write happens only
//!   when the entry count changes.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::coverage::CoverageEntry;
use crate::graph::{GraphChain, GraphNode, Position, SessionCheckpoint};

// ─── modes and stats ─────────────────────────────────────────────────────────

/// The two deletion modes (owner-locked). Machine-checkable on the API
/// as the required `mode` query param — no default. TS: `ChatDeleteMode`
/// (`graph-deletion.ts:68`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatDeleteMode {
    /// `"preserve-graph"`: only extraction bookkeeping dies.
    PreserveGraph,
    /// `"delete-nodes"`: the full purge.
    DeleteNodes,
}

impl ChatDeleteMode {
    /// The wire spelling. TS: the string union (`graph-deletion.ts:68`).
    pub fn as_str(self) -> &'static str {
        match self {
            ChatDeleteMode::PreserveGraph => "preserve-graph",
            ChatDeleteMode::DeleteNodes => "delete-nodes",
        }
    }

    /// Parse the wire spelling. An unknown value errors with the exact
    /// TS message (`graph-deletion.ts:102-104`).
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "preserve-graph" => Ok(ChatDeleteMode::PreserveGraph),
            "delete-nodes" => Ok(ChatDeleteMode::DeleteNodes),
            other => Err(format!("Unknown deletion mode: {other}")),
        }
    }
}

impl std::str::FromStr for ChatDeleteMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ChatDeleteMode::parse(s)
    }
}

impl std::fmt::Display for ChatDeleteMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What one sources deletion removed from the ledgers (the DELETE
/// response's stats). TS: `ChatDeletionStats` (`graph-deletion.ts:72-81`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatDeletionStats {
    /// Distinct nodes that died entirely (all their lines).
    pub nodes_removed: u64,
    /// Chain assertion LINES removed (empty-provenance or dead member).
    pub chains_removed: u64,
    /// Coverage rows removed.
    pub coverage_removed: u64,
    /// Checkpoint lines removed.
    pub checkpoints_removed: u64,
}

/// What one node deletion removed. TS: `NodeDeletionStats`
/// (`graph-deletion.ts:279-282`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeDeletionStats {
    /// Chain assertion LINES removed (every chain referencing the node;
    /// for an `arg_` id, the argument's own lines).
    pub chains_removed: u64,
}

// ─── plans ───────────────────────────────────────────────────────────────────

/// The ledger contents for ONE `rewriteLedgers` call, in TS call order
/// (nodes → chains → coverage → checkpoints). `None` = the ledger is
/// absent from the call and its file is not touched; `Some([])` =
/// rewrite to an empty file. TS: the `rewriteLedgers` argument objects
/// (`graph-deletion.ts:120,138,215-220,307,326-329`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LedgerRewritePlan {
    pub nodes: Option<Vec<GraphNode>>,
    pub chains: Option<Vec<GraphChain>>,
    pub coverage: Option<Vec<CoverageEntry>>,
    pub checkpoints: Option<Vec<SessionCheckpoint>>,
}

/// The pure result of one [`plan_delete_sources_traces`]: the ledger
/// rewrite, the positions write (`Some` only when the entry count
/// changes — the TS write gate, `graph-deletion.ts:239-241`), and the
/// stats. Apply order: rewrite first, positions second.
#[derive(Debug, Clone, PartialEq)]
pub struct TracesPlan {
    pub rewrite: LedgerRewritePlan,
    pub positions: Option<Vec<(String, Position)>>,
    pub stats: ChatDeletionStats,
}

/// The pure result of one [`plan_delete_node_traces`]. `rewrite.nodes`
/// is `None` only on the `arg_` branch, where TS rewrites chains alone
/// (`graph-deletion.ts:307`).
#[derive(Debug, Clone, PartialEq)]
pub struct NodePlan {
    pub rewrite: LedgerRewritePlan,
    pub positions: Option<Vec<(String, Position)>>,
    pub stats: NodeDeletionStats,
}

// ─── sources deletion ────────────────────────────────────────────────────────

/// Plan removing every trace of `source_ids` from the graph ledgers,
/// for either mode. Pure: ledger lines in, plan out; nothing is read
/// or written. TS: `deleteSourcesTraces` (`graph-deletion.ts:101-244`).
///
/// - An empty id set returns zero stats and rewrites nothing
///   (`graph-deletion.ts:109`).
/// - Coverage/checkpoint rows of deleted sources die in BOTH modes.
/// - `preserve-graph`, and the delete-nodes untouched path (no node or
///   chain line names a deleted source): rewrite coverage+checkpoints
///   only when either removed count is `> 0` — then BOTH ledgers ride
///   the one call, even the unchanged one (`graph-deletion.ts:118-123`,
///   `137-140`). Files stay byte-identical otherwise (mtimes stable).
///
/// The caller applies TS order: `apply_rewrite_plan` for `rewrite`,
/// then — when `positions` is `Some` — the positions write.
#[allow(clippy::too_many_arguments)] // TS ports, one per ledger; see doc.
pub fn plan_delete_sources_traces(
    node_lines: &[GraphNode],
    chain_lines: &[GraphChain],
    coverage: &[CoverageEntry],
    checkpoints: &[SessionCheckpoint],
    positions: &[(String, Position)],
    source_ids: &HashSet<String>,
    mode: ChatDeleteMode,
) -> TracesPlan {
    let empty_rewrite = || LedgerRewritePlan {
        nodes: None,
        chains: None,
        coverage: None,
        checkpoints: None,
    };
    if source_ids.is_empty() {
        return TracesPlan {
            rewrite: empty_rewrite(),
            positions: None,
            stats: ChatDeletionStats::default(),
        };
    }

    // The bookkeeping rows die in BOTH modes (`graph-deletion.ts:110-116`).
    let kept_coverage: Vec<CoverageEntry> = coverage
        .iter()
        .filter(|row| !source_ids.contains(&row.chat_id))
        .cloned()
        .collect();
    let kept_checkpoints: Vec<SessionCheckpoint> = checkpoints
        .iter()
        .filter(|row| !source_ids.contains(&row.chat_id))
        .cloned()
        .collect();
    let mut stats = ChatDeletionStats {
        coverage_removed: (coverage.len() - kept_coverage.len()) as u64,
        checkpoints_removed: (checkpoints.len() - kept_checkpoints.len()) as u64,
        ..ChatDeletionStats::default()
    };

    // The thin paths rewrite coverage+checkpoints (both keys) only when
    // at least one row died (`graph-deletion.ts:118-123,137-140`).
    let thin_rewrite = |stats: &ChatDeletionStats| {
        if stats.coverage_removed > 0 || stats.checkpoints_removed > 0 {
            LedgerRewritePlan {
                nodes: None,
                chains: None,
                coverage: Some(kept_coverage.clone()),
                checkpoints: Some(kept_checkpoints.clone()),
            }
        } else {
            empty_rewrite()
        }
    };

    if mode == ChatDeleteMode::PreserveGraph {
        return TracesPlan {
            rewrite: thin_rewrite(&stats),
            positions: None,
            stats,
        };
    }

    // ── delete-nodes: the full purge ────────────────────────────────────
    let names_deleted_source = |points: &[crate::graph::ProvenancePoint]| {
        points.iter().any(|pt| source_ids.contains(&pt.chat_id))
    };
    let touched = node_lines
        .iter()
        .any(|line| names_deleted_source(&line.provenance))
        || chain_lines
            .iter()
            .any(|line| names_deleted_source(&line.provenance));
    if !touched {
        return TracesPlan {
            rewrite: thin_rewrite(&stats),
            positions: None,
            stats,
        };
    }

    // 1. Survival (`graph-deletion.ts:150-158`): a node lives iff it is
    //    untouched by the deleted sources, or some line still carries a
    //    surviving provenance point.
    let survives = |points: &[crate::graph::ProvenancePoint]| {
        points.iter().any(|pt| !source_ids.contains(&pt.chat_id))
    };
    let touched_nodes: HashSet<&str> = node_lines
        .iter()
        .filter(|line| names_deleted_source(&line.provenance))
        .map(|line| line.id.as_str())
        .collect();
    let mut live: HashSet<&str> = HashSet::new();
    for line in node_lines {
        if !touched_nodes.contains(line.id.as_str()) || survives(&line.provenance) {
            live.insert(line.id.as_str());
        }
    }

    // 2. Node lines, per line (`graph-deletion.ts:169-192`).
    let mut out_nodes: Vec<GraphNode> = Vec::new();
    let mut seen_ids: HashSet<&str> = HashSet::new();
    for line in node_lines {
        if !live.contains(line.id.as_str()) {
            continue; // the whole node dies
        }
        let first = !seen_ids.contains(line.id.as_str());
        seen_ids.insert(line.id.as_str());
        let points: Vec<_> = line
            .provenance
            .iter()
            .filter(|pt| !source_ids.contains(&pt.chat_id))
            .cloned()
            .collect();
        if points.len() == line.provenance.len() {
            out_nodes.push(line.clone()); // untouched by the deleted sources
            continue;
        }
        if !points.is_empty() {
            out_nodes.push(GraphNode {
                provenance: points,
                ..line.clone()
            });
            continue;
        }
        if first {
            // The create line of a surviving node a deleted source
            // minted: identity stays; phrasings and points die.
            out_nodes.push(GraphNode {
                provenance: Vec::new(),
                aliases: Vec::new(),
                ..line.clone()
            });
        }
        // else: the deleted source's link line — dies with its phrasings.
    }

    // 3. Chains (`graph-deletion.ts:200-210`): a line dies when a member
    //    node died IN THIS DELETION (existed and died — a member that
    //    never resolved is foreign data), or when this deletion emptied
    //    its provenance. A line that already had no points rides
    //    untouched.
    let dead_nodes: HashSet<&str> = {
        let mut ids: HashSet<&str> = HashSet::new();
        for line in node_lines {
            ids.insert(line.id.as_str());
        }
        ids.retain(|id| !live.contains(id));
        ids
    };
    let mut out_chains: Vec<GraphChain> = Vec::new();
    for line in chain_lines {
        if dead_nodes.contains(line.conclusion.as_str())
            || line
                .premises
                .iter()
                .any(|premise| dead_nodes.contains(premise.as_str()))
        {
            continue;
        }
        let points: Vec<_> = line
            .provenance
            .iter()
            .filter(|pt| !source_ids.contains(&pt.chat_id))
            .cloned()
            .collect();
        if !line.provenance.is_empty() && points.is_empty() {
            continue;
        }
        out_chains.push(if points.len() == line.provenance.len() {
            line.clone() // verbatim
        } else {
            GraphChain {
                provenance: points,
                ..line.clone()
            }
        });
    }

    stats.nodes_removed = dead_nodes.len() as u64;
    stats.chains_removed = (chain_lines.len() - out_chains.len()) as u64;

    // 4. Positions, by ID SETS (`graph-deletion.ts:226-241`): dead chain
    //    ids are the ids of chain lines with no surviving line of that
    //    id. A surviving stripped chain's id IS live, so its position
    //    is kept — the id-set law pinned by `tests/graph.test.ts:882-943`.
    let live_chain_ids: HashSet<&str> = out_chains.iter().map(|line| line.id.as_str()).collect();
    let dead_chain_ids: HashSet<&str> = chain_lines
        .iter()
        .map(|line| line.id.as_str())
        .filter(|id| !live_chain_ids.contains(id))
        .collect();
    let known_node_ids: HashSet<&str> = node_lines.iter().map(|line| line.id.as_str()).collect();
    let pruned_positions: Vec<(String, Position)> = positions
        .iter()
        .filter(|(id, _)| {
            (live.contains(id.as_str()) || !known_node_ids.contains(id.as_str()))
                && !dead_chain_ids.contains(id.as_str())
        })
        .cloned()
        .collect();
    let positions_plan = if pruned_positions.len() != positions.len() {
        Some(pruned_positions)
    } else {
        None
    };

    TracesPlan {
        rewrite: LedgerRewritePlan {
            // One unconditional rewrite of all four in the touched path
            // (`graph-deletion.ts:215-220`): mtimes move even when a
            // ledger's bytes happen to be unchanged.
            nodes: Some(out_nodes),
            chains: Some(out_chains),
            coverage: Some(kept_coverage),
            checkpoints: Some(kept_checkpoints),
        },
        positions: positions_plan,
        stats,
    }
}

// ─── single-node deletion ────────────────────────────────────────────────────

/// Plan FULL DEATH for one node (or one argument, by its `arg_` id):
/// every line of the node, every chain naming it, and the positions of
/// the node and the dead chains. Returns `None` when no such
/// node/chain exists (the orchestration maps that to 404).
/// TS: `deleteNodeTraces` (`graph-deletion.ts:298-345`).
///
/// - Argument branch (`arg_` prefix): the chain lines die and that is
///   the whole death — members survive. The chains ledger rewrites
///   alone (`graph-deletion.ts:304-314`); the position write is gated
///   on the key existing.
/// - Node branch: the nodes ledger always rewrites; the chains ledger
///   rides only when rows actually drop (`graph-deletion.ts:326-329`).
///   Dead chain ids are id sets over the surviving lines
///   (`graph-deletion.ts:332-333`).
pub fn plan_delete_node_traces(
    node_lines: &[GraphNode],
    chain_lines: &[GraphChain],
    positions: &[(String, Position)],
    node_id: &str,
) -> Option<NodePlan> {
    if node_id.starts_with("arg_") {
        let out_chains: Vec<GraphChain> = chain_lines
            .iter()
            .filter(|line| line.id != node_id)
            .cloned()
            .collect();
        if out_chains.len() == chain_lines.len() {
            return None; // unknown argument
        }
        let positions_plan = if positions.iter().any(|(id, _)| id == node_id) {
            Some(
                positions
                    .iter()
                    .filter(|(id, _)| id != node_id)
                    .cloned()
                    .collect(),
            )
        } else {
            None
        };
        return Some(NodePlan {
            rewrite: LedgerRewritePlan {
                nodes: None,
                chains: Some(out_chains.clone()),
                coverage: None,
                checkpoints: None,
            },
            positions: positions_plan,
            stats: NodeDeletionStats {
                chains_removed: (chain_lines.len() - out_chains.len()) as u64,
            },
        });
    }

    if !node_lines.iter().any(|line| line.id == node_id) {
        return None;
    }
    let out_nodes: Vec<GraphNode> = node_lines
        .iter()
        .filter(|line| line.id != node_id)
        .cloned()
        .collect();
    let out_chains: Vec<GraphChain> = chain_lines
        .iter()
        .filter(|line| line.conclusion != node_id && !line.premises.iter().any(|p| p == node_id))
        .cloned()
        .collect();
    let chains_plan = if out_chains.len() != chain_lines.len() {
        Some(out_chains.clone())
    } else {
        None
    };

    // The resting positions die with the node and every dead chain —
    // dead chain ids by id set (`graph-deletion.ts:331-340`).
    let live_chain_ids: HashSet<&str> = out_chains.iter().map(|line| line.id.as_str()).collect();
    let dead_chain_ids: HashSet<&str> = chain_lines
        .iter()
        .map(|line| line.id.as_str())
        .filter(|id| !live_chain_ids.contains(id))
        .collect();
    let pruned_positions: Vec<(String, Position)> = positions
        .iter()
        .filter(|(id, _)| id != node_id && !dead_chain_ids.contains(id.as_str()))
        .cloned()
        .collect();
    let positions_plan = if pruned_positions.len() != positions.len() {
        Some(pruned_positions)
    } else {
        None
    };

    Some(NodePlan {
        rewrite: LedgerRewritePlan {
            nodes: Some(out_nodes),
            chains: chains_plan,
            coverage: None,
            checkpoints: None,
        },
        positions: positions_plan,
        stats: NodeDeletionStats {
            chains_removed: (chain_lines.len() - out_chains.len()) as u64,
        },
    })
}

// ─── tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::*;
    use crate::graph::ProvenancePoint;

    fn pt(chat_id: &str, message_id: &str) -> ProvenancePoint {
        ProvenancePoint {
            chat_id: chat_id.into(),
            message_id: message_id.into(),
            extra: Map::new(),
        }
    }

    fn node(
        id: &str,
        name: &str,
        statement: &str,
        aliases: &[&str],
        created_at: &str,
        provenance: Vec<ProvenancePoint>,
    ) -> GraphNode {
        GraphNode {
            id: id.into(),
            name: name.into(),
            statement: statement.into(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            created_at: created_at.into(),
            provenance,
            extra: Map::new(),
        }
    }

    fn chain(
        id: &str,
        premises: &[&str],
        conclusion: &str,
        created_at: &str,
        provenance: Vec<ProvenancePoint>,
    ) -> GraphChain {
        GraphChain {
            id: id.into(),
            premises: premises.iter().map(|p| p.to_string()).collect(),
            conclusion: conclusion.into(),
            created_at: created_at.into(),
            provenance,
            extra: Map::new(),
        }
    }

    fn cov(chat_id: &str, fp: &str) -> CoverageEntry {
        CoverageEntry {
            chat_id: chat_id.into(),
            fp: fp.into(),
            tokens: 10,
            folded_at: "2026-09-23T00:02:00.000Z".into(),
        }
    }

    fn checkpoint(chat_id: &str) -> SessionCheckpoint {
        SessionCheckpoint {
            chat_id: chat_id.into(),
            folded_at: "2026-09-23T00:02:00.000Z".into(),
            extra: Map::new(),
        }
    }

    fn pos(id: &str, x: f64, y: f64) -> (String, Position) {
        (id.into(), Position { x, y })
    }

    /// The two-session scenario of `tests/graph.test.ts:774-829`, plus
    /// the shared/mixed/dead chains of `:882-923`, a provenance-free
    /// legacy node, a foreign-only node, a mixed-provenance single-line
    /// node, a foreign empty-provenance chain, and unknown-member
    /// chains. Chat A is the deleted source.
    struct Scenario {
        nodes: Vec<GraphNode>,
        chains: Vec<GraphChain>,
        coverage: Vec<CoverageEntry>,
        checkpoints: Vec<SessionCheckpoint>,
        positions: Vec<(String, Position)>,
    }

    fn two_session_scenario() -> Scenario {
        let nodes = vec![
            node(
                "n_x",
                "Shared core",
                "Shared core statement",
                &["shared feel"],
                "2026-09-23T00:00:00.000Z",
                vec![pt("chat_a", "")],
            ),
            node(
                "n_y",
                "Solo fact",
                "Solo fact statement",
                &["solo feel"],
                "2026-09-23T00:00:00.000Z",
                vec![pt("chat_a", "")],
            ),
            node(
                "n_x",
                "Shared again",
                "Shared core, rephrased",
                &["B phrasing"],
                "2026-09-23T00:01:00.000Z",
                vec![pt("chat_b", "")],
            ),
            node(
                "n_z",
                "B extra",
                "B extra statement",
                &["b extra feel"],
                "2026-09-23T00:01:00.000Z",
                vec![pt("chat_b", "")],
            ),
            node(
                "n_w",
                "Surviving third",
                "Surviving third statement",
                &[],
                "2026-09-23T00:01:30.000Z",
                vec![pt("chat_b", "")],
            ),
            node(
                "n_legacy",
                "Legacy",
                "Legacy statement",
                &["legacy feel"],
                "2026-09-23T00:00:00.000Z",
                vec![],
            ),
            node(
                "n_foreign",
                "Foreign",
                "Foreign statement",
                &["foreign feel"],
                "2026-09-23T00:00:00.000Z",
                vec![pt("chat_foreign", "")],
            ),
            node(
                "n_mixed",
                "Mixed",
                "Mixed statement",
                &["mixed feel"],
                "2026-09-23T00:00:30.000Z",
                vec![pt("chat_a", "m1"), pt("chat_b", "m2")],
            ),
        ];
        let chains = vec![
            chain(
                "arg_xy",
                &["n_x"],
                "n_y",
                "2026-09-23T00:00:00.000Z",
                vec![pt("chat_a", "")],
            ),
            chain(
                "arg_xz",
                &["n_x"],
                "n_z",
                "2026-09-23T00:01:00.000Z",
                vec![pt("chat_b", "")],
            ),
            chain(
                "arg_shared",
                &["n_x", "n_z"],
                "n_w",
                "2026-09-23T00:02:00.000Z",
                vec![pt("chat_a", "")],
            ),
            chain(
                "arg_shared",
                &["n_x", "n_z"],
                "n_w",
                "2026-09-23T00:02:05.000Z",
                vec![pt("chat_b", "")],
            ),
            chain(
                "arg_mixed",
                &["n_x", "n_w"],
                "n_z",
                "2026-09-23T00:02:10.000Z",
                vec![pt("chat_a", ""), pt("chat_b", "")],
            ),
            chain(
                "arg_dead",
                &["n_z", "n_w"],
                "n_x",
                "2026-09-23T00:02:15.000Z",
                vec![pt("chat_a", "")],
            ),
            chain(
                "arg_foreign_empty",
                &["n_w"],
                "n_legacy",
                "2026-09-23T00:02:20.000Z",
                vec![],
            ),
            chain(
                "arg_unknown_mixed",
                &["n_ghost"],
                "n_z",
                "2026-09-23T00:02:25.000Z",
                vec![pt("chat_a", ""), pt("chat_b", "")],
            ),
            chain(
                "arg_unknown_foreign",
                &["n_ghost2"],
                "n_z",
                "2026-09-23T00:02:30.000Z",
                vec![pt("chat_b", "")],
            ),
        ];
        let coverage = vec![
            cov("chat_a", "chat_a-0"),
            cov("chat_a", "chat_a-1"),
            cov("chat_b", "chat_b-0"),
            cov("chat_b", "chat_b-1"),
        ];
        let checkpoints = vec![checkpoint("chat_a"), checkpoint("chat_b")];
        let positions = vec![
            pos("n_x", 1.0, 1.0),
            pos("n_y", 2.0, 2.0),
            pos("n_z", 3.0, 3.0),
            pos("n_w", 4.0, 4.0),
            pos("n_legacy", 5.0, 5.0),
            pos("arg_foreign_empty", 7.0, 7.0),
            pos("n_ghost_pos", 9.0, 9.0),
            pos("arg_shared", 10.0, 20.0),
            pos("arg_mixed", 30.0, 40.0),
            pos("arg_dead", 50.0, 60.0),
        ];
        Scenario {
            nodes,
            chains,
            coverage,
            checkpoints,
            positions,
        }
    }

    fn deleted_a() -> HashSet<String> {
        HashSet::from(["chat_a".to_string()])
    }

    // parity: graph-deletion.ts:68,102-104 — mode names and error text.
    #[test]
    fn mode_names_and_unknown_mode_error() {
        assert_eq!(ChatDeleteMode::PreserveGraph.as_str(), "preserve-graph");
        assert_eq!(ChatDeleteMode::DeleteNodes.as_str(), "delete-nodes");
        assert_eq!(
            ChatDeleteMode::parse("preserve-graph"),
            Ok(ChatDeleteMode::PreserveGraph)
        );
        assert_eq!(
            ChatDeleteMode::parse("delete-nodes"),
            Ok(ChatDeleteMode::DeleteNodes)
        );
        assert_eq!(
            ChatDeleteMode::parse("bogus"),
            Err("Unknown deletion mode: bogus".to_string())
        );
        assert_eq!(
            ChatDeleteMode::parse(""),
            Err("Unknown deletion mode: ".to_string())
        );
        assert_eq!(
            "delete-nodes".parse::<ChatDeleteMode>(),
            Ok(ChatDeleteMode::DeleteNodes)
        );
    }

    // parity: graph-deletion.ts:72-88 — stats JSON keys are camelCase.
    #[test]
    fn stats_serialize_camel_case() {
        let stats = ChatDeletionStats {
            nodes_removed: 1,
            chains_removed: 3,
            coverage_removed: 2,
            checkpoints_removed: 1,
        };
        assert_eq!(
            serde_json::to_value(stats).unwrap(),
            serde_json::json!({
                "nodesRemoved": 1,
                "chainsRemoved": 3,
                "coverageRemoved": 2,
                "checkpointsRemoved": 1,
            })
        );
        let node_stats = NodeDeletionStats { chains_removed: 2 };
        assert_eq!(
            serde_json::to_value(node_stats).unwrap(),
            serde_json::json!({"chainsRemoved": 2})
        );
    }

    // parity: graph-deletion.ts:109 — empty id set: zero stats, no writes.
    #[test]
    fn empty_source_set_plans_nothing() {
        let s = two_session_scenario();
        for mode in [ChatDeleteMode::PreserveGraph, ChatDeleteMode::DeleteNodes] {
            let plan = plan_delete_sources_traces(
                &s.nodes,
                &s.chains,
                &s.coverage,
                &s.checkpoints,
                &s.positions,
                &HashSet::new(),
                mode,
            );
            assert_eq!(plan.stats, ChatDeletionStats::default(), "{mode}");
            assert_eq!(plan.rewrite, LedgerRewritePlan::default(), "{mode}");
            assert_eq!(plan.positions, None, "{mode}");
        }
    }

    // parity: graph.test.ts:831-880 (+882-943 for positions) — the full
    // delete-nodes purge over the two-session scenario.
    #[test]
    fn delete_nodes_two_session_purge() {
        let s = two_session_scenario();
        let plan = plan_delete_sources_traces(
            &s.nodes,
            &s.chains,
            &s.coverage,
            &s.checkpoints,
            &s.positions,
            &deleted_a(),
            ChatDeleteMode::DeleteNodes,
        );
        assert_eq!(
            plan.stats,
            ChatDeletionStats {
                nodes_removed: 1,
                chains_removed: 3,
                coverage_removed: 2,
                checkpoints_removed: 1,
            }
        );

        let nodes = plan.rewrite.nodes.as_ref().expect("nodes rewrite");
        // Order preserved; the orphan n_y is gone entirely.
        assert_eq!(
            nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            [
                "n_x",
                "n_x",
                "n_z",
                "n_w",
                "n_legacy",
                "n_foreign",
                "n_mixed"
            ]
        );
        // The surviving shared node's create line: identity kept,
        // creator aliases + provenance stripped (2026-09-23 ruling).
        let x_create = &nodes[0];
        assert_eq!(x_create.name, "Shared core");
        assert_eq!(x_create.statement, "Shared core statement");
        assert_eq!(x_create.created_at, "2026-09-23T00:00:00.000Z");
        assert!(x_create.aliases.is_empty());
        assert!(x_create.provenance.is_empty());
        // Session B's link line rides verbatim.
        assert_eq!(nodes[1], s.nodes[2]);
        // Provenance-free legacy and foreign-only nodes ride verbatim.
        assert_eq!(nodes[4], s.nodes[5]);
        assert_eq!(nodes[5], s.nodes[6]);
        // The mixed single line is stripped to the surviving point only,
        // aliases kept (partial-line rule).
        let mixed = nodes.iter().find(|n| n.id == "n_mixed").unwrap();
        assert_eq!(mixed.provenance, vec![pt("chat_b", "m2")]);
        assert_eq!(mixed.aliases, vec!["mixed feel".to_string()]);

        let chains = plan.rewrite.chains.as_ref().expect("chains rewrite");
        assert_eq!(
            chains.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            [
                "arg_xz",
                "arg_shared",
                "arg_mixed",
                "arg_foreign_empty",
                "arg_unknown_mixed",
                "arg_unknown_foreign",
            ]
        );
        // The shared chain's surviving (chat_b) line rides verbatim.
        assert_eq!(chains[1], s.chains[3]);
        // The mixed-provenance chain is stripped and survives.
        assert_eq!(chains[2].provenance, vec![pt("chat_b", "")]);
        // A foreign empty-provenance chain rides untouched.
        assert_eq!(chains[3], s.chains[6]);
        assert!(chains[3].provenance.is_empty());
        // Unknown-member chains: the mixed one is provenance-stripped
        // but survives (its member never existed as a node); the
        // foreign one rides verbatim.
        assert_eq!(chains[4].provenance, vec![pt("chat_b", "")]);
        assert_eq!(chains[5], s.chains[8]);

        // Coverage/checkpoints filtered to chat_b.
        assert_eq!(
            plan.rewrite.coverage.as_ref().unwrap(),
            &vec![cov("chat_b", "chat_b-0"), cov("chat_b", "chat_b-1")]
        );
        assert_eq!(
            plan.rewrite.checkpoints.as_ref().unwrap(),
            &vec![checkpoint("chat_b")]
        );

        // Positions, id-set law: n_y (dead node) and arg_dead (dead
        // chain) pruned; the surviving shared-id and stripped-mixed
        // chains KEEP theirs; unknown ids ride (never known nodes).
        let pruned = plan.positions.as_ref().expect("positions write");
        assert_eq!(
            pruned.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            [
                "n_x",
                "n_z",
                "n_w",
                "n_legacy",
                "arg_foreign_empty",
                "n_ghost_pos",
                "arg_shared",
                "arg_mixed",
            ]
        );

        // Idempotent: planning the same deletion over the plan's own
        // output finds nothing — zero stats, no rewrites, no positions.
        let again = plan_delete_sources_traces(
            nodes,
            chains,
            plan.rewrite.coverage.as_ref().unwrap(),
            plan.rewrite.checkpoints.as_ref().unwrap(),
            pruned,
            &deleted_a(),
            ChatDeleteMode::DeleteNodes,
        );
        assert_eq!(again.stats, ChatDeletionStats::default());
        assert_eq!(again.rewrite, LedgerRewritePlan::default());
        assert_eq!(again.positions, None);
    }

    // parity: graph.test.ts:945-965 — preserve-graph kills only the
    // bookkeeping; the conditional rewrite carries BOTH ledgers when
    // either count is > 0, and neither when both are zero.
    #[test]
    fn preserve_graph_rewrites_only_bookkeeping_conditionally() {
        let s = two_session_scenario();
        let plan = plan_delete_sources_traces(
            &s.nodes,
            &s.chains,
            &s.coverage,
            &s.checkpoints,
            &s.positions,
            &deleted_a(),
            ChatDeleteMode::PreserveGraph,
        );
        assert_eq!(
            plan.stats,
            ChatDeletionStats {
                nodes_removed: 0,
                chains_removed: 0,
                coverage_removed: 2,
                checkpoints_removed: 1,
            }
        );
        assert_eq!(plan.rewrite.nodes, None);
        assert_eq!(plan.rewrite.chains, None);
        assert_eq!(
            plan.rewrite.coverage.as_ref().unwrap(),
            &vec![cov("chat_b", "chat_b-0"), cov("chat_b", "chat_b-1")]
        );
        assert_eq!(
            plan.rewrite.checkpoints.as_ref().unwrap(),
            &vec![checkpoint("chat_b")]
        );
        assert_eq!(plan.positions, None);

        // Zero removals → no rewrite at all (mtimes stay put).
        let none_left = plan_delete_sources_traces(
            &s.nodes,
            &s.chains,
            plan.rewrite.coverage.as_ref().unwrap(),
            plan.rewrite.checkpoints.as_ref().unwrap(),
            &s.positions,
            &deleted_a(),
            ChatDeleteMode::PreserveGraph,
        );
        assert_eq!(none_left.stats, ChatDeletionStats::default());
        assert_eq!(none_left.rewrite, LedgerRewritePlan::default());

        // Only checkpoints removed → BOTH ledgers still ride the call
        // (the unchanged coverage ledger is rewritten with same bytes).
        let only_checkpoints = plan_delete_sources_traces(
            &s.nodes,
            &s.chains,
            &[cov("chat_b", "chat_b-0")],
            &s.checkpoints,
            &s.positions,
            &deleted_a(),
            ChatDeleteMode::PreserveGraph,
        );
        assert_eq!(only_checkpoints.stats.coverage_removed, 0);
        assert_eq!(only_checkpoints.stats.checkpoints_removed, 1);
        assert_eq!(
            only_checkpoints.rewrite.coverage,
            Some(vec![cov("chat_b", "chat_b-0")])
        );
        assert_eq!(
            only_checkpoints.rewrite.checkpoints,
            Some(vec![checkpoint("chat_b")])
        );
    }

    // parity: graph-deletion.ts:133-141 — delete-nodes over a source
    // with no graph traces still drops its bookkeeping rows,thin.
    #[test]
    fn delete_nodes_untouched_source_is_thin() {
        let s = two_session_scenario();
        let ghost: HashSet<String> = HashSet::from(["chat_never_extracted".to_string()]);
        let coverage = vec![cov("chat_never_extracted", "g-0"), cov("chat_b", "b-0")];
        let checkpoints = vec![checkpoint("chat_b")];
        let plan = plan_delete_sources_traces(
            &s.nodes,
            &s.chains,
            &coverage,
            &checkpoints,
            &s.positions,
            &ghost,
            ChatDeleteMode::DeleteNodes,
        );
        assert_eq!(
            plan.stats,
            ChatDeletionStats {
                nodes_removed: 0,
                chains_removed: 0,
                coverage_removed: 1,
                checkpoints_removed: 0,
            }
        );
        assert_eq!(plan.rewrite.nodes, None);
        assert_eq!(plan.rewrite.chains, None);
        assert_eq!(plan.rewrite.coverage, Some(vec![cov("chat_b", "b-0")]));
        assert_eq!(plan.rewrite.checkpoints, Some(checkpoints.clone()));
        assert_eq!(plan.positions, None);

        // And with no bookkeeping rows either: nothing at all.
        let bare = plan_delete_sources_traces(
            &s.nodes,
            &s.chains,
            &[cov("chat_b", "b-0")],
            &checkpoints,
            &s.positions,
            &ghost,
            ChatDeleteMode::DeleteNodes,
        );
        assert_eq!(bare.stats, ChatDeletionStats::default());
        assert_eq!(bare.rewrite, LedgerRewritePlan::default());
        assert_eq!(bare.positions, None);
    }

    /// The single-node scenario of `tests/graph.test.ts:1012-1051`.
    fn node_scenario() -> (Vec<GraphNode>, Vec<GraphChain>, Vec<(String, Position)>) {
        let nodes = vec![
            node(
                "n_dead",
                "Doomed",
                "Doomed statement",
                &[],
                "2026-09-23T00:00:00.000Z",
                vec![],
            ),
            node(
                "n_dead",
                "Doomed",
                "Doomed statement",
                &["doomed, rephrased"],
                "2026-09-23T00:00:00.000Z",
                vec![pt("chat_node_a", "m1")],
            ),
            node(
                "n_keep",
                "Keeper",
                "Keeper statement",
                &[],
                "2026-09-23T00:00:00.000Z",
                vec![pt("chat_node_a", "m2")],
            ),
        ];
        let chains = vec![
            chain(
                "arg_dead_keep",
                &["n_dead"],
                "n_keep",
                "2026-09-23T00:00:00.000Z",
                vec![pt("chat_node_a", "m1")],
            ),
            chain(
                "arg_keep_dead",
                &["n_keep"],
                "n_dead",
                "2026-09-23T00:00:00.000Z",
                vec![pt("chat_node_b", "m3")],
            ),
            chain(
                "arg_keep_other",
                &["n_keep"],
                "n_other",
                "2026-09-23T00:00:00.000Z",
                vec![pt("chat_node_b", "m3")],
            ),
        ];
        let positions = vec![
            pos("n_dead", 1.0, 1.0),
            pos("n_keep", 2.0, 2.0),
            pos("arg_dead_keep", 1.5, 1.5),
            pos("arg_keep_dead", 2.5, 2.5),
            pos("arg_keep_other", 3.5, 3.5),
        ];
        (nodes, chains, positions)
    }

    // parity: graph.test.ts:1053-1083 — FULL DEATH waves the chains.
    #[test]
    fn node_plan_full_death_waves_chains() {
        let (nodes, chains, positions) = node_scenario();
        let plan =
            plan_delete_node_traces(&nodes, &chains, &positions, "n_dead").expect("known node");

        assert_eq!(plan.stats, NodeDeletionStats { chains_removed: 2 });
        // Every line of n_dead dies; the neighbor rides verbatim.
        assert_eq!(plan.rewrite.nodes, Some(vec![nodes[2].clone()]));
        // Only the chains naming n_dead die; the foreign chain stays.
        assert_eq!(plan.rewrite.chains, Some(vec![chains[2].clone()]));
        assert_eq!(plan.rewrite.coverage, None);
        assert_eq!(plan.rewrite.checkpoints, None);
        // Positions of the node and both dead chains die.
        assert_eq!(
            plan.positions,
            Some(vec![
                pos("n_keep", 2.0, 2.0),
                pos("arg_keep_other", 3.5, 3.5)
            ])
        );

        // Idempotent in the wave-6 sense: a second plan finds no node.
        let after_nodes = plan.rewrite.nodes.clone().unwrap();
        let after_chains = plan.rewrite.chains.clone().unwrap();
        let after_positions = plan.positions.clone().unwrap();
        assert_eq!(
            plan_delete_node_traces(&after_nodes, &after_chains, &after_positions, "n_dead"),
            None
        );
    }

    // parity: graph.test.ts:1085-1097 — a solo node dies and only its
    // file moves: the chains ledger is absent from the rewrite.
    #[test]
    fn node_plan_solo_node_leaves_chains_ledger_alone() {
        let (mut nodes, chains, positions) = node_scenario();
        nodes.push(node(
            "n_solo",
            "Solo",
            "Solo statement",
            &[],
            "2026-09-23T00:00:00.000Z",
            vec![pt("chat_node_solo", "m1")],
        ));
        let plan =
            plan_delete_node_traces(&nodes, &chains, &positions, "n_solo").expect("known node");
        assert_eq!(plan.stats, NodeDeletionStats { chains_removed: 0 });
        assert_eq!(
            plan.rewrite
                .nodes
                .as_ref()
                .unwrap()
                .iter()
                .map(|n| n.id.as_str())
                .collect::<Vec<_>>(),
            ["n_dead", "n_dead", "n_keep"]
        );
        assert_eq!(plan.rewrite.chains, None, "unchanged file keeps its mtime");
        // No position existed for n_solo and no chain died: no write.
        assert_eq!(plan.positions, None);
    }

    // parity: graph-deletion.ts:304-314 — an arg_ death kills the chain
    // lines only; members survive; the position write is gated on the
    // key existing.
    #[test]
    fn node_plan_arg_death_spares_members() {
        let (nodes, chains, positions) = node_scenario();
        let plan = plan_delete_node_traces(&nodes, &chains, &positions, "arg_dead_keep")
            .expect("known argument");
        assert_eq!(plan.stats, NodeDeletionStats { chains_removed: 1 });
        assert_eq!(plan.rewrite.nodes, None, "members survive untouched");
        assert_eq!(
            plan.rewrite.chains,
            Some(vec![chains[1].clone(), chains[2].clone()])
        );
        assert_eq!(
            plan.positions,
            Some(vec![
                pos("n_dead", 1.0, 1.0),
                pos("n_keep", 2.0, 2.0),
                pos("arg_keep_dead", 2.5, 2.5),
                pos("arg_keep_other", 3.5, 3.5),
            ])
        );

        // Same death with no resting position: no positions write.
        let without =
            plan_delete_node_traces(&nodes, &chains, &[], "arg_dead_keep").expect("known argument");
        assert_eq!(without.positions, None);
    }

    // parity: graph-deletion.ts:306,317 — unknown ids plan nothing.
    #[test]
    fn node_plan_unknown_ids_are_none() {
        let (nodes, chains, positions) = node_scenario();
        assert_eq!(
            plan_delete_node_traces(&nodes, &chains, &positions, "n_missing"),
            None
        );
        assert_eq!(
            plan_delete_node_traces(&nodes, &chains, &positions, "arg_missing"),
            None
        );
        // An empty ledger knows nothing either.
        assert_eq!(plan_delete_node_traces(&[], &[], &[], "n_dead"), None);
        assert_eq!(plan_delete_node_traces(&[], &[], &[], "arg_x"), None);
    }
}
