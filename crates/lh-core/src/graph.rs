//! Knowledge-graph pure logic: ledger types, the merger plan, chain
//! simplification, the BM25 proposition-candidate search, the
//! same-source digest, notes chunking, and the teacher-prose view.
//!
//! TS: `src/core/graph.ts` (merger, `simplifyChains`, `getGraph`,
//! `deriveView`), `src/core/contracts/graph.ts` (types),
//! `src/core/proposition-candidates.ts` (BM25), and the pure seams of
//! `src/agent/subagents/extraction.ts` (`sourceDigest`, `chunkNotes`,
//! `proseView`). Spec 04 §2.7-§2.14.
//!
//! Ledger types carry a flattened `extra` map so unknown keys survive a
//! read → write round trip (data-compatibility rule); extras serialize
//! after the known fields, in the order they were read. Field order is
//! the TS writers' stored order (notably `GraphChain.createdAt` before
//! `provenance`, from the merger's append literal —
//! `graph.ts:251`), which is what makes typed → compact-JSON reproduce
//! the golden ledger bytes.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::compaction::utf16_len;
use crate::content_reader::{js_is_space, trim_js};
use crate::coverage::{self, CoverageEntry};

/// TS: `CURRENT_GRAPH_FORMAT_VERSION` (`contracts/graph.ts:110`).
pub const CURRENT_GRAPH_FORMAT_VERSION: i64 = 1;

/// One `(chatId, messageId)` provenance anchor. TS: `ProvenancePoint`
/// (`contracts/graph.ts:68-74`); an empty `messageId` is the chat-level
/// point (notes sources and chain assertions).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvenancePoint {
    pub chat_id: String,
    pub message_id: String,
    /// Unknown keys, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ProvenancePoint {
    /// The chat-level point for a source (chains, notes) — `messageId ""`.
    pub fn chat_level(chat_id: &str) -> Self {
        Self {
            chat_id: chat_id.to_string(),
            message_id: String::new(),
            extra: Map::new(),
        }
    }
}

/// TS `samePoint` (`graph.ts:125-126`): identity is the two coordinates;
/// extra keys do not distinguish points.
fn same_point(a: &ProvenancePoint, b: &ProvenancePoint) -> bool {
    a.chat_id == b.chat_id && a.message_id == b.message_id
}

/// One proposition ledger line. Repeated ids are link-appends; reads
/// merge by id ([`get_graph`]). TS: `GraphNode`
/// (`contracts/graph.ts:113-134`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub id: String,
    pub name: String,
    pub statement: String,
    pub aliases: Vec<String>,
    pub created_at: String,
    pub provenance: Vec<ProvenancePoint>,
    /// Unknown keys, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One chain assertion line. TS: `GraphChain`
/// (`contracts/graph.ts:37-49`); stored field order follows the
/// merger's append literal (`graph.ts:251`): `createdAt` before
/// `provenance`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphChain {
    pub id: String,
    pub premises: Vec<String>,
    pub conclusion: String,
    pub created_at: String,
    pub provenance: Vec<ProvenancePoint>,
    /// Unknown keys, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `sessions.jsonl` line — the whole-source emission checkpoint.
/// TS: `SessionCheckpoint` (`contracts/graph.ts:138-142`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCheckpoint {
    pub chat_id: String,
    pub folded_at: String,
    /// Unknown keys, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Counts merged into the ledgers by one run. TS: `EmissionStats`
/// (`contracts/graph.ts:54-63`) — `chains`/`droppedChains` are omitted
/// (never `0`/`null`) when unset, as TS `undefined` fields are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmissionStats {
    pub nodes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chains: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dropped_chains: Option<u64>,
    /// Unknown keys (older records carry edge counts), preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An imported notes source and its usage log. TS: `NotesSource`
/// (`contracts/graph.ts:80-92`); `contentFp` is legacy: read and kept,
/// never written by new imports.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotesSource {
    pub id: String,
    pub file_path: String,
    pub imported_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_fp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extractions: Option<Vec<crate::chat::ExtractionRunUsage>>,
    /// Unknown keys, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One proposed proposition — a node candidate (or a re-encounter).
/// TS: `ExtractedProposition` (`contracts/graph.ts:198-229`);
/// `message_id` is the session door's passage anchor (absent on notes).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedProposition {
    pub id: String,
    pub name: String,
    pub statement: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

/// One proposed argument; endpoints are extractor-local ids or existing
/// graph ids. TS: `ExtractedChain` (`contracts/graph.ts:234-239`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedChain {
    pub premises: Vec<String>,
    pub conclusion: String,
}

/// The extractor's output. TS: `SessionFindings`
/// (`contracts/graph.ts:242-245`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFindings {
    #[serde(default)]
    pub propositions: Vec<ExtractedProposition>,
    #[serde(default)]
    pub chains: Vec<ExtractedChain>,
}

/// One identity verdict: a local proposition id IS an existing node.
/// TS: `IdentityLink` (`contracts/graph.ts:254-257`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityLink {
    pub id: String,
    pub link_to: String,
}

/// The auditor's entire deliverable. TS: `AuditVerdicts`
/// (`contracts/graph.ts:267-269`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditVerdicts {
    #[serde(default)]
    pub links: Vec<IdentityLink>,
}

/// A node's resting layout position. TS: `Position`
/// (`contracts/graph.ts:329-332`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

/// A derived canvas/logical arrow. TS: `GraphEdge`
/// (`contracts/graph.ts:27-30`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
}

/// Junction linkage for one multi-premise chain (layout input).
/// TS: the `impLinks` element of `deriveView` (`graph.ts:461`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpLink {
    pub id: String,
    pub premises: Vec<String>,
    pub conclusion: String,
}

/// The merged stored truth: propositions + chains, recomputed from the
/// ledger lines on every read. TS: `DerivedGraph` (`graph.ts:392-395`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DerivedGraph {
    pub nodes: Vec<GraphNode>,
    pub chains: Vec<GraphChain>,
}

/// The canvas-facing derived view. TS: `deriveView`'s return
/// (`graph.ts:457-462`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DerivedView {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub logical_edges: Vec<GraphEdge>,
    pub imp_links: Vec<ImpLink>,
}

// ─── ids ─────────────────────────────────────────────────────────────────────

/// Format a minted id: a prefix (`n_`/`arg_`) plus lowercase hex of the
/// random bytes — TS mints from 6 random bytes → 12 hex chars
/// (`graph.ts:80-88`). The merger plan takes its bytes from an injected
/// source (tests inject a counter; production supplies randomness).
pub fn mint_prefixed_id(prefix: &str, random_bytes: &[u8]) -> String {
    let mut out = String::with_capacity(prefix.len() + random_bytes.len() * 2);
    out.push_str(prefix);
    for b in random_bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

// ─── chain key ───────────────────────────────────────────────────────────────

/// A chain's merge key: sorted premises joined `+`, then `>`, then the
/// conclusion (`graph.ts:92-94`). JS `.sort()` is UTF-16 code-unit
/// order; Rust string order is UTF-8 byte order. Minted ids are ASCII,
/// where the two agree (spec 04 §2.9); premises are ids, so byte order
/// is exact on every reachable input.
pub fn chain_key(premises: &[String], conclusion: &str) -> String {
    let mut sorted: Vec<&str> = premises.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let mut out = sorted.join("+");
    out.push('>');
    out.push_str(conclusion);
    out
}

// ─── derivation ──────────────────────────────────────────────────────────────

/// Merge raw ledger lines into the stored truth. Node lines: the FIRST
/// line defines name/statement/createdAt (its aliases/provenance taken
/// as-is, duplicates included); later lines' statements and aliases
/// join `aliases` (non-empty, not already present) and provenance
/// unions by exact point. Chain lines merge by chain key: the first
/// line's id/premises/createdAt stand, provenance unions. Order is
/// first appearance. TS: `getGraph` (`graph.ts:406-442`).
pub fn get_graph(node_lines: &[GraphNode], chain_lines: &[GraphChain]) -> DerivedGraph {
    let mut nodes: Vec<GraphNode> = Vec::new();
    let mut node_index: HashMap<String, usize> = HashMap::new();
    for line in node_lines {
        match node_index.get(&line.id) {
            None => {
                node_index.insert(line.id.clone(), nodes.len());
                nodes.push(line.clone());
            }
            Some(&i) => {
                let existing = &mut nodes[i];
                if !line.statement.is_empty() && !existing.aliases.contains(&line.statement) {
                    let statement = line.statement.clone();
                    existing.aliases.push(statement);
                }
                for alias in &line.aliases {
                    if !alias.is_empty() && !existing.aliases.contains(alias) {
                        existing.aliases.push(alias.clone());
                    }
                }
                for point in &line.provenance {
                    if !existing.provenance.iter().any(|q| same_point(q, point)) {
                        existing.provenance.push(point.clone());
                    }
                }
            }
        }
    }

    let mut chains: Vec<GraphChain> = Vec::new();
    let mut chain_index: HashMap<String, usize> = HashMap::new();
    for line in chain_lines {
        let key = chain_key(&line.premises, &line.conclusion);
        match chain_index.get(&key) {
            Some(&i) => {
                let existing = &mut chains[i];
                for point in &line.provenance {
                    if !existing.provenance.iter().any(|q| same_point(q, point)) {
                        existing.provenance.push(point.clone());
                    }
                }
            }
            None => {
                chain_index.insert(key, chains.len());
                chains.push(line.clone());
            }
        }
    }
    DerivedGraph { nodes, chains }
}

/// A chain as one world-facing line: premise NAMES (sorted by id,
/// unknown ids fall back to the raw id) joined `, `, then ` → ` and the
/// conclusion name; the `(no premises)` form when the joined names are
/// empty. TS: `formatChainLine` (`chains.ts:84-93`).
pub fn format_chain_line(
    premises: &[String],
    conclusion: &str,
    names: &HashMap<String, String>,
) -> String {
    let mut sorted: Vec<&String> = premises.iter().collect();
    sorted.sort();
    let joined = sorted
        .iter()
        .map(|id| names.get(*id).cloned().unwrap_or_else(|| (*id).clone()))
        .collect::<Vec<_>>()
        .join(", ");
    let conclusion_name = names
        .get(conclusion)
        .cloned()
        .unwrap_or_else(|| conclusion.to_string());
    if !joined.is_empty() {
        format!("{joined} → {conclusion_name}")
    } else {
        format!("{conclusion_name} (no premises)")
    }
}

/// The canvas-facing view: a single-premise chain collapses to one
/// direct arrow; a multi-premise (or empty-premise) chain mints an
/// implication node named `⟹` with premise→node→conclusion arrows.
/// Chains naming a missing member drop. `logical_edges` contracts every
/// chain to direct premise→conclusion arrows, deduped on `from\0to`.
/// TS: `deriveView` (`graph.ts:457-505`).
pub fn derive_view(graph: &DerivedGraph) -> DerivedView {
    let names: HashMap<String, String> = graph
        .nodes
        .iter()
        .map(|n| (n.id.clone(), n.name.clone()))
        .collect();
    let live: HashSet<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
    let mut imp_nodes: Vec<GraphNode> = Vec::new();
    let mut edges: Vec<GraphEdge> = Vec::new();
    let mut logical_edges: Vec<GraphEdge> = Vec::new();
    let mut logical_seen: HashSet<String> = HashSet::new();
    let mut imp_links: Vec<ImpLink> = Vec::new();
    for chain in &graph.chains {
        if !live.contains(chain.conclusion.as_str())
            || !chain.premises.iter().all(|p| live.contains(p.as_str()))
        {
            continue;
        }
        for premise in &chain.premises {
            let key = format!("{premise}\0{}", chain.conclusion);
            if logical_seen.insert(key) {
                logical_edges.push(GraphEdge {
                    from: premise.clone(),
                    to: chain.conclusion.clone(),
                });
            }
        }
        if chain.premises.len() == 1 {
            edges.push(GraphEdge {
                from: chain.premises[0].clone(),
                to: chain.conclusion.clone(),
            });
            continue;
        }
        imp_nodes.push(GraphNode {
            id: chain.id.clone(),
            name: "⟹".to_string(),
            statement: format_chain_line(&chain.premises, &chain.conclusion, &names),
            aliases: Vec::new(),
            created_at: chain.created_at.clone(),
            provenance: chain.provenance.clone(),
            extra: Map::new(),
        });
        imp_links.push(ImpLink {
            id: chain.id.clone(),
            premises: chain.premises.clone(),
            conclusion: chain.conclusion.clone(),
        });
        for premise in &chain.premises {
            edges.push(GraphEdge {
                from: premise.clone(),
                to: chain.id.clone(),
            });
        }
        edges.push(GraphEdge {
            from: chain.id.clone(),
            to: chain.conclusion.clone(),
        });
    }
    let mut nodes = graph.nodes.clone();
    nodes.extend(imp_nodes);
    DerivedView {
        nodes,
        edges,
        logical_edges,
        imp_links,
    }
}

// ─── chain simplification ────────────────────────────────────────────────────

/// One part of a lazily-unioned ancestry set (see `ancestry` in
/// [`simplify_chains`]): a single premise, or a shared completed
/// sub-ancestry. Memoizing the union DAG instead of materialized sets
/// keeps a 10k-deep linear chain O(n) rather than O(n²) in retained
/// sets, while expanding it on demand yields exactly the recursive
/// implementation's `HashSet`.
enum AncestryPart {
    Single(Rc<str>),
    Shared(Rc<Vec<AncestryPart>>),
}

/// Expand an ancestry union DAG to its materialized set. Shared
/// sub-ancestries are expanded once (by `Rc` identity); set union is
/// idempotent, so the result is identical to re-expanding them.
fn materialize_ancestry(parts: &Rc<Vec<AncestryPart>>) -> HashSet<String> {
    let mut out: HashSet<String> = HashSet::new();
    let mut seen: HashSet<*const Vec<AncestryPart>> = HashSet::new();
    let mut stack: Vec<AncestryPart> = vec![AncestryPart::Shared(Rc::clone(parts))];
    while let Some(part) = stack.pop() {
        match part {
            AncestryPart::Single(s) => {
                out.insert(s.to_string());
            }
            AncestryPart::Shared(rc) => {
                if seen.insert(Rc::as_ptr(&rc)) {
                    for p in rc.iter() {
                        stack.push(match p {
                            AncestryPart::Single(s) => AncestryPart::Single(Rc::clone(s)),
                            AncestryPart::Shared(r) => AncestryPart::Shared(Rc::clone(r)),
                        });
                    }
                }
            }
        }
    }
    out
}

/// The deterministic chain-simplification pass: per conclusion, greedy
/// in (premiseCount, createdAt, key) order — a candidate is redundant
/// when a kept chain's premises are a subset of its own (rule 1), or
/// every candidate premise is a kept premise or derivable behind one
/// through the full pre-simplification set (rule 2, ancestry).
/// Returns the kept lines in original ledger order plus the dropped
/// LINE count. TS: `simplifyChains` (`graph.ts:301-383`).
///
/// Deviation (delegated): the sort's `localeCompare` legs are byte
/// comparisons here (Rust `str` order), where TS uses the runtime
/// default locale. Keys are ASCII ids and timestamps ISO strings, so
/// the orders agree on reachable inputs.
pub fn simplify_chains(lines: &[GraphChain]) -> (Vec<GraphChain>, usize) {
    if lines.len() < 2 {
        return (lines.to_vec(), 0);
    }

    // Group lines by chain key (insertion order = first key appearance).
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut group_index: HashMap<String, usize> = HashMap::new();
    for (i, line) in lines.iter().enumerate() {
        let key = chain_key(&line.premises, &line.conclusion);
        match group_index.get(&key) {
            Some(&g) => groups[g].1.push(i),
            None => {
                group_index.insert(key.clone(), groups.len());
                groups.push((key, vec![i]));
            }
        }
    }

    // Ancestry over the FULL set: premisesOf[conclusion] = one premises
    // array per line, in ledger order.
    let mut premises_of: HashMap<String, Vec<Vec<String>>> = HashMap::new();
    for line in lines {
        premises_of
            .entry(line.conclusion.clone())
            .or_default()
            .push(line.premises.clone());
    }
    let mut memo: HashMap<String, Rc<Vec<AncestryPart>>> = HashMap::new();
    // Iterative ancestry: an explicit frame stack mirrors the recursive
    // TS walk exactly (memo hit first, visiting cycle-cut empty and not
    // memoized, premise inserted before descending, frame memoized on
    // completion) without growing the Rust call stack on deep chains.
    // Frame results are union DAGs (see `AncestryPart`); only the value
    // returned to the caller is materialized.
    fn ancestry(
        id: &str,
        premises_of: &HashMap<String, Vec<Vec<String>>>,
        memo: &mut HashMap<String, Rc<Vec<AncestryPart>>>,
        visiting: &mut HashSet<String>,
    ) -> HashSet<String> {
        if let Some(hit) = memo.get(id) {
            return materialize_ancestry(hit);
        }
        if visiting.contains(id) {
            return HashSet::new(); // a cycle cut: empty, and NOT memoized (TS verbatim)
        }
        fn flattened(
            premises_of: &HashMap<String, Vec<Vec<String>>>,
            id: &str,
        ) -> Vec<String> {
            premises_of
                .get(id)
                .map(|buckets| {
                    buckets
                        .iter()
                        .flat_map(|premises| premises.iter().cloned())
                        .collect()
                })
                .unwrap_or_default()
        }
        struct Frame {
            id: String,
            premises: Vec<String>,
            idx: usize,
            parts: Vec<AncestryPart>,
        }
        visiting.insert(id.to_string());
        let mut stack: Vec<Frame> = vec![Frame {
            id: id.to_string(),
            premises: flattened(premises_of, id),
            idx: 0,
            parts: Vec::new(),
        }];
        let mut root: Option<Rc<Vec<AncestryPart>>> = None;
        while !stack.is_empty() {
            let has_next = {
                let top = stack.last().expect("non-empty stack");
                top.idx < top.premises.len()
            };
            if has_next {
                let premise = {
                    let top = stack.last_mut().expect("non-empty stack");
                    let premise = top.premises[top.idx].clone();
                    top.idx += 1;
                    top.parts
                        .push(AncestryPart::Single(Rc::from(premise.as_str())));
                    premise
                };
                if let Some(hit) = memo.get(&premise) {
                    let hit = Rc::clone(hit);
                    stack
                        .last_mut()
                        .expect("non-empty stack")
                        .parts
                        .push(AncestryPart::Shared(hit));
                } else if visiting.contains(&premise) {
                    // Cycle cut: contributes nothing, not memoized.
                } else {
                    visiting.insert(premise.clone());
                    let premises = flattened(premises_of, &premise);
                    stack.push(Frame {
                        id: premise,
                        premises,
                        idx: 0,
                        parts: Vec::new(),
                    });
                }
                continue;
            }
            let frame = stack.pop().expect("non-empty stack");
            visiting.remove(&frame.id);
            let completed = Rc::new(frame.parts);
            memo.insert(frame.id.clone(), Rc::clone(&completed));
            match stack.last_mut() {
                Some(parent) => parent.parts.push(AncestryPart::Shared(completed)),
                None => root = Some(completed),
            }
        }
        match root {
            Some(parts) => materialize_ancestry(&parts),
            None => HashSet::new(),
        }
    }

    // Per conclusion: one candidate per key-group, represented by the
    // group's first line (its premises and createdAt stand).
    struct Candidate {
        key: String,
        premises: Vec<String>,
        created_at: String,
    }
    let mut by_conclusion: Vec<(String, Vec<Candidate>)> = Vec::new();
    let mut conclusion_index: HashMap<String, usize> = HashMap::new();
    for (key, bucket) in &groups {
        let head = &lines[bucket[0]];
        let entry = Candidate {
            key: key.clone(),
            premises: head.premises.clone(),
            created_at: head.created_at.clone(),
        };
        match conclusion_index.get(&head.conclusion) {
            Some(&c) => by_conclusion[c].1.push(entry),
            None => {
                conclusion_index.insert(head.conclusion.clone(), by_conclusion.len());
                by_conclusion.push((head.conclusion.clone(), vec![entry]));
            }
        }
    }

    let mut dropped_keys: HashSet<String> = HashSet::new();
    for (_, mut candidates) in by_conclusion {
        // Stable sort: (premises.len asc, createdAt byte-cmp, key byte-cmp).
        candidates.sort_by(|a, b| {
            a.premises
                .len()
                .cmp(&b.premises.len())
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.key.cmp(&b.key))
        });
        let mut kept: Vec<&Candidate> = Vec::new();
        for candidate in &candidates {
            let candidate_set: HashSet<&str> =
                candidate.premises.iter().map(String::as_str).collect();
            let redundant = kept.iter().any(|k| {
                // Rule 1 — prefer-fewest-premises (subset).
                if k.premises
                    .iter()
                    .all(|p| candidate_set.contains(p.as_str()))
                {
                    return true;
                }
                // Rule 2 — ancestry-cover, fresh visiting set per premise.
                let mut covered: HashSet<&str> = k.premises.iter().map(String::as_str).collect();
                let mut owned: HashSet<String> = HashSet::new();
                for p in &k.premises {
                    let mut visiting: HashSet<String> = HashSet::new();
                    owned.extend(ancestry(p, &premises_of, &mut memo, &mut visiting));
                }
                covered.extend(owned.iter().map(String::as_str));
                candidate
                    .premises
                    .iter()
                    .all(|p| covered.contains(p.as_str()))
            });
            if redundant {
                dropped_keys.insert(candidate.key.clone());
            } else {
                kept.push(candidate);
            }
        }
    }

    if dropped_keys.is_empty() {
        return (lines.to_vec(), 0);
    }
    let kept_lines: Vec<GraphChain> = lines
        .iter()
        .filter(|line| !dropped_keys.contains(&chain_key(&line.premises, &line.conclusion)))
        .cloned()
        .collect();
    let dropped = lines.len() - kept_lines.len();
    (kept_lines, dropped)
}

// ─── the merger plan ─────────────────────────────────────────────────────────

/// One ledger write, in TS `mergeFindings` write order: node appends,
/// chain appends, the optional chains rewrite, then coverage appends
/// (chat path) or the sessions checkpoint (notes path).
#[derive(Debug, Clone, PartialEq)]
pub enum LedgerOp {
    AppendNode(GraphNode),
    AppendChain(GraphChain),
    RewriteChains(Vec<GraphChain>),
    AppendCoverage(CoverageEntry),
    AppendCheckpoint(SessionCheckpoint),
}

/// The deterministic result of one merge: the writes to apply, in
/// order, plus the emission stats. Applying the ops through the store
/// in order reproduces TS `mergeFindings` exactly, including the
/// crash-visible seams between files.
#[derive(Debug, Clone, PartialEq)]
pub struct MergePlan {
    pub ops: Vec<LedgerOp>,
    pub stats: EmissionStats,
}

/// Plan one merge. Pure: existing ledger lines in, ordered writes out;
/// nothing is read or written. TS: `mergeFindings` (`graph.ts:149-290`).
///
/// - `verdicts` are the auditor's identity links; on duplicate ids the
///   LAST entry wins (`graph.ts:169`).
/// - `now_iso` is the single timestamp every appended line carries.
/// - `id_source` mints ids: it receives the prefix (`"n_"`/`"arg_"`)
///   and returns the full id (production: prefix + hex of 6 random
///   bytes; tests inject a counter).
/// - `coverage_entries`: `Some(..)` is the chat path (one coverage
///   append per entry, no checkpoint — an empty slice appends nothing,
///   mirroring TS `coverage !== undefined`); `None` is the notes path
///   (one sessions checkpoint `{source_id, folded_at}`).
/// - Simplification runs over existing + appended chain lines
///   simulated in-plan; a rewrite op is emitted only when lines drop.
#[allow(clippy::too_many_arguments)] // TS ports + injected seam; see doc comment.
pub fn merge_findings_plan(
    existing_node_lines: &[GraphNode],
    existing_chain_lines: &[GraphChain],
    findings: &SessionFindings,
    verdicts: &[IdentityLink],
    source_id: &str,
    folded_at: &str,
    coverage_entries: Option<&[CoverageEntry]>,
    now_iso: &str,
    id_source: &mut dyn FnMut(&str) -> String,
) -> MergePlan {
    let mut ops: Vec<LedgerOp> = Vec::new();
    let mut stats = EmissionStats {
        nodes: 0,
        chains: Some(0),
        dropped_chains: None,
        extra: Map::new(),
    };

    let mut existing_ids: HashSet<String> =
        existing_node_lines.iter().map(|n| n.id.clone()).collect();
    let mut link_of: HashMap<String, String> = HashMap::new();
    for link in verdicts {
        link_of.insert(link.id.clone(), link.link_to.clone()); // last wins
    }
    let mut mapping: HashMap<String, String> = HashMap::new();

    for p in &findings.propositions {
        if mapping.contains_key(&p.id) {
            continue; // duplicate id WITHIN this submit — first resolution stands
        }
        let points = vec![ProvenancePoint {
            chat_id: source_id.to_string(),
            message_id: p.message_id.clone().unwrap_or_default(),
            extra: Map::new(),
        }];
        let graph_node_id = match link_of.get(&p.id) {
            Some(link_to) if existing_ids.contains(link_to) => {
                ops.push(LedgerOp::AppendNode(GraphNode {
                    id: link_to.clone(),
                    name: p.name.clone(),
                    statement: p.statement.clone(),
                    aliases: p.aliases.clone(),
                    created_at: now_iso.to_string(),
                    provenance: points,
                    extra: Map::new(),
                }));
                link_to.clone()
            }
            _ => {
                let id = id_source("n_");
                ops.push(LedgerOp::AppendNode(GraphNode {
                    id: id.clone(),
                    name: p.name.clone(),
                    statement: p.statement.clone(),
                    aliases: p.aliases.clone(),
                    created_at: now_iso.to_string(),
                    provenance: points,
                    extra: Map::new(),
                }));
                stats.nodes += 1;
                existing_ids.insert(id.clone());
                id
            }
        };
        mapping.insert(p.id.clone(), graph_node_id);
    }

    // Chains: resolution pre-pass over the existing lines.
    let mut asserted_by_chat: HashSet<String> = HashSet::new();
    let mut id_of_key: HashMap<String, String> = HashMap::new();
    for line in existing_chain_lines {
        let key = chain_key(&line.premises, &line.conclusion);
        id_of_key
            .entry(key.clone())
            .or_insert_with(|| line.id.clone());
        if line.provenance.iter().any(|pt| pt.chat_id == source_id) {
            asserted_by_chat.insert(key);
        }
    }
    let resolve = |endpoint: &str,
                   mapping: &HashMap<String, String>,
                   existing_ids: &HashSet<String>|
     -> Option<String> {
        match mapping.get(endpoint) {
            Some(id) => Some(id.clone()),
            None if existing_ids.contains(endpoint) => Some(endpoint.to_string()),
            None => None,
        }
    };
    let mut appended_chains: Vec<GraphChain> = Vec::new();
    for chain in &findings.chains {
        let Some(conclusion) = resolve(&chain.conclusion, &mapping, &existing_ids) else {
            continue; // unresolvable endpoint — skip silently
        };
        // Dedupe resolved premises (first occurrence), drop unresolved
        // and any equal to the conclusion. Stored order is kept.
        let mut premises: Vec<String> = Vec::new();
        for premise in &chain.premises {
            let Some(resolved) = resolve(premise, &mapping, &existing_ids) else {
                continue;
            };
            if resolved == conclusion || premises.contains(&resolved) {
                continue;
            }
            premises.push(resolved);
        }
        if premises.is_empty() {
            continue; // a chain IS an argument — bare propositions ride alone
        }
        let key = chain_key(&premises, &conclusion);
        if asserted_by_chat.contains(&key) {
            continue; // this source already asserted this argument
        }
        let id = id_of_key
            .get(&key)
            .cloned()
            .unwrap_or_else(|| id_source("arg_"));
        let line = GraphChain {
            id: id.clone(),
            premises: premises.clone(),
            conclusion: conclusion.clone(),
            created_at: now_iso.to_string(),
            provenance: vec![ProvenancePoint::chat_level(source_id)],
            extra: Map::new(),
        };
        ops.push(LedgerOp::AppendChain(line.clone()));
        appended_chains.push(line);
        id_of_key.insert(key.clone(), id);
        asserted_by_chat.insert(key);
        if let Some(chains) = stats.chains.as_mut() {
            *chains += 1;
        }
    }

    // Simplification over existing + appended, simulated in-plan.
    let mut simulated: Vec<GraphChain> = existing_chain_lines.to_vec();
    simulated.extend(appended_chains);
    let (kept_chains, dropped) = simplify_chains(&simulated);
    if dropped > 0 {
        ops.push(LedgerOp::RewriteChains(kept_chains));
        stats.dropped_chains = Some(dropped as u64);
    }

    // Checkpoint last, after every append (and the rewrite).
    match coverage_entries {
        Some(entries) => {
            for entry in entries {
                ops.push(LedgerOp::AppendCoverage(entry.clone()));
            }
        }
        None => {
            ops.push(LedgerOp::AppendCheckpoint(SessionCheckpoint {
                chat_id: source_id.to_string(),
                folded_at: folded_at.to_string(),
                extra: Map::new(),
            }));
        }
    }

    MergePlan { ops, stats }
}

// ─── BM25 proposition candidates ─────────────────────────────────────────────

/// TS: `CANDIDATE_PAGE_SIZE` (`proposition-candidates.ts:35`).
pub const CANDIDATE_PAGE_SIZE: usize = 5;

/// One proposed proposition handed to the candidate search. TS:
/// `CandidateProposition` (`proposition-candidates.ts:4-9`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateProposition {
    pub id: String,
    pub name: String,
    pub statement: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

impl From<&ExtractedProposition> for CandidateProposition {
    fn from(p: &ExtractedProposition) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            statement: p.statement.clone(),
            aliases: p.aliases.clone(),
        }
    }
}

/// One page request. TS: `CandidateRequest`
/// (`proposition-candidates.ts:11-15`); `offset` is an f64 so invalid
/// offsets (fractional, infinite, beyond the safe-integer bound) are
/// representable and rejected with the TS error, as in TS.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateRequest {
    pub id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
    #[serde(default)]
    pub offset: f64,
}

/// One ranked hit. TS: the element type of the search closure's return
/// (`proposition-candidates.ts:100,120`).
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateHit {
    pub node: GraphNode,
    pub score: f64,
    pub matched_alias: Option<String>,
}

/// One match row of a batch page. TS: `CandidateBatch["matches"]`
/// (`proposition-candidates.ts:18-25`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateMatch {
    pub proposition_id: String,
    pub candidate_ids: Vec<String>,
    pub offset: usize,
    pub total_candidates: usize,
    pub has_more: bool,
    pub next_offset: Option<usize>,
}

/// One deduplicated candidate body. TS: `CandidateBatch["candidates"]`
/// (`proposition-candidates.ts:26-32`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateRecord {
    pub id: String,
    pub name: String,
    pub statement: String,
    pub matched_aliases: Vec<String>,
    pub sessions: Vec<String>,
}

/// A page of candidate matches plus the deduplicated bodies.
/// TS: `CandidateBatch` (`proposition-candidates.ts:17-33`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateBatch {
    pub matches: Vec<CandidateMatch>,
    pub candidates: Vec<CandidateRecord>,
}

/// The auditor-batch match shape (tools layer): the proposition id, its
/// candidate ids, and an opaque continuation cursor. TS:
/// `AuditorCandidateBatch["matches"]` (`tools/graph.ts:103-106`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditorCandidateMatch {
    pub proposition_id: String,
    pub candidate_ids: Vec<String>,
    pub next_cursor: Option<String>,
}

/// The auditor's first-page batch shape. TS: `AuditorCandidateBatch`
/// (`tools/graph.ts:103-106`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditorCandidateBatch {
    pub matches: Vec<AuditorCandidateMatch>,
    pub candidates: Vec<CandidateRecord>,
}

/// The exact 50-word stop set. TS: `STOP_WORDS`
/// (`proposition-candidates.ts:40-45`) — negation and domain words stay.
fn is_stop_word(word: &str) -> bool {
    matches!(
        word,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "of"
            | "to"
            | "in"
            | "on"
            | "at"
            | "by"
            | "for"
            | "from"
            | "with"
            | "as"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "been"
            | "being"
            | "it"
            | "its"
            | "this"
            | "that"
            | "these"
            | "those"
            | "which"
            | "who"
            | "whose"
            | "their"
            | "them"
            | "they"
            | "we"
            | "our"
            | "you"
            | "your"
            | "can"
            | "could"
            | "may"
            | "might"
            | "must"
            | "will"
            | "would"
            | "should"
            | "has"
            | "have"
            | "had"
            | "does"
            | "do"
            | "did"
            | "such"
            | "than"
            | "then"
            | "when"
            | "where"
            | "each"
            | "every"
            | "any"
            | "all"
            | "also"
            | "into"
            | "through"
    )
}

fn word_regex() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"[\p{L}\p{N}]+").expect("static word pattern"))
}

/// `words(text)` (`proposition-candidates.ts:47-50`): NFKC, lowercase,
/// `[\p{L}\p{N}]+` runs (regex crate unicode tables — exact `\p{L}`/
/// `\p{N}`, unlike `char::is_alphanumeric`, which also admits Nl,
/// Other_Alphabetic marks, and numeric-value characters), minus the
/// stop set.
fn candidate_words(text: &str) -> Vec<String> {
    use unicode_normalization::UnicodeNormalization;
    let normalized: String = text.nfkc().collect();
    let lowered = normalized.to_lowercase();
    word_regex()
        .find_iter(&lowered)
        .map(|m| m.as_str().to_string())
        .filter(|word| !is_stop_word(word))
        .collect()
}

struct TextIndex {
    terms: HashMap<String, usize>,
    length: usize,
    alias: Option<String>,
}

fn index_text(text: &str, alias: Option<String>) -> TextIndex {
    let tokens = candidate_words(text);
    let mut terms: HashMap<String, usize> = HashMap::new();
    for token in tokens {
        *terms.entry(token).or_insert(0) += 1;
    }
    TextIndex {
        length: terms.values().sum(),
        alias,
        terms,
    }
}

struct IndexedNode {
    node: GraphNode,
    texts: Vec<TextIndex>,
}

/// An immutable in-memory BM25 index over the graph's nodes, built once
/// per audit. Each canonical/alias phrasing is scored separately so a
/// node is not penalized for accumulating aliases; document frequency
/// counts NODES, not texts. TS: `createPropositionCandidateSearch`
/// (`proposition-candidates.ts:75-124`).
pub struct PropositionCandidateSearch {
    indexed: Vec<IndexedNode>,
    frequency: HashMap<String, usize>,
    average_length: f64,
}

impl PropositionCandidateSearch {
    pub fn new(nodes: &[GraphNode]) -> Self {
        let indexed: Vec<IndexedNode> = nodes
            .iter()
            .map(|node| {
                let mut texts = vec![index_text(
                    &format!("{} {}", node.name, node.statement),
                    None,
                )];
                let mut seen_aliases: HashSet<&str> = HashSet::new();
                for alias in &node.aliases {
                    if alias == &node.statement || !seen_aliases.insert(alias.as_str()) {
                        continue;
                    }
                    texts.push(index_text(
                        &format!("{} {}", node.name, alias),
                        Some(alias.clone()),
                    ));
                }
                IndexedNode {
                    node: node.clone(),
                    texts,
                }
            })
            .collect();

        let mut frequency: HashMap<String, usize> = HashMap::new();
        let (mut total_length, mut text_count) = (0usize, 0usize);
        for entry in &indexed {
            let mut node_terms: HashSet<&str> = HashSet::new();
            for text in &entry.texts {
                total_length += text.length;
                text_count += 1;
                node_terms.extend(text.terms.keys().map(String::as_str));
            }
            for term in node_terms {
                *frequency.entry(term.to_string()).or_insert(0) += 1;
            }
        }
        // `totalLength / textCount || 1` (a zero/NaN average reads as 1).
        let average_length = if text_count == 0 || total_length == 0 {
            1.0
        } else {
            total_length as f64 / text_count as f64
        };
        Self {
            indexed,
            frequency,
            average_length,
        }
    }

    /// Rank nodes for one proposed proposition plus optional hints.
    /// Query = union of words from name+statement+aliases+hints, in
    /// first-appearance order (the JS Set order, which the f64 sum
    /// follows). Node score = best text score (strict `>`, so the
    /// earlier text keeps ties — deciding `matched_alias`); hits have
    /// score > 0. Sort: score desc, then node id asc (byte order;
    /// JS compares UTF-16 code units — ids are ASCII).
    pub fn search(
        &self,
        proposition: &CandidateProposition,
        hints: &[String],
    ) -> Vec<CandidateHit> {
        let joined = std::iter::once(&proposition.name)
            .chain(std::iter::once(&proposition.statement))
            .chain(proposition.aliases.iter())
            .chain(hints.iter())
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let mut query: Vec<String> = Vec::new();
        let mut query_set: HashSet<String> = HashSet::new();
        for word in candidate_words(&joined) {
            if query_set.insert(word.clone()) {
                query.push(word);
            }
        }

        let node_count = self.indexed.len() as f64;
        let mut hits: Vec<CandidateHit> = Vec::new();
        for entry in &self.indexed {
            let mut best_score = 0.0f64;
            let mut matched_alias: Option<String> = None;
            for text in &entry.texts {
                let mut score = 0.0f64;
                for term in &query {
                    let tf = text.terms.get(term).copied().unwrap_or(0);
                    if tf == 0 {
                        continue;
                    }
                    let df = *self
                        .frequency
                        .get(term)
                        .expect("a term in a text is in the node frequency");
                    let idf = (1.0 + (node_count - df as f64 + 0.5) / (df as f64 + 0.5)).ln();
                    let tf = tf as f64;
                    score += idf * (tf * 2.2)
                        / (tf + 1.2 * (0.25 + 0.75 * text.length as f64 / self.average_length));
                }
                if score > best_score {
                    best_score = score;
                    // An alias counts only when its OWN words matched —
                    // not when just the repeated canonical name did.
                    matched_alias = text.alias.as_ref().and_then(|alias| {
                        candidate_words(alias)
                            .iter()
                            .any(|word| query_set.contains(word))
                            .then(|| alias.clone())
                    });
                }
            }
            if best_score > 0.0 {
                hits.push(CandidateHit {
                    node: entry.node.clone(),
                    score: best_score,
                    matched_alias,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.node.id.cmp(&b.node.id))
        });
        hits
    }
}

/// Index `nodes` for [`PropositionCandidateSearch`]. TS:
/// `createPropositionCandidateSearch` (`proposition-candidates.ts:75`).
pub fn create_proposition_candidate_search(nodes: &[GraphNode]) -> PropositionCandidateSearch {
    PropositionCandidateSearch::new(nodes)
}

/// Validate and page a batch of candidate requests. Stateless:
/// repeating a request returns the same page. Errors carry the exact
/// TS messages. TS: `propositionCandidateBatch`
/// (`proposition-candidates.ts:128-169`).
pub fn proposition_candidate_batch(
    search: &PropositionCandidateSearch,
    propositions: &[CandidateProposition],
    requests: &[CandidateRequest],
) -> Result<CandidateBatch, String> {
    // Accepted repeated ids refer to their FIRST finding.
    let mut by_id: HashMap<&str, &CandidateProposition> = HashMap::new();
    for proposition in propositions {
        by_id.entry(proposition.id.as_str()).or_insert(proposition);
    }
    let mut seen: HashSet<&str> = HashSet::new();
    for request in requests {
        if !by_id.contains_key(request.id.as_str()) {
            return Err(format!(
                "Unknown proposition id \"{}\". Use an id from the proposed findings.",
                request.id
            ));
        }
        if seen.contains(request.id.as_str()) {
            return Err(format!(
                "Repeated proposition id \"{}\". Combine its hints in one request.",
                request.id
            ));
        }
        // Number.isSafeInteger(offset ?? 0) && offset >= 0.
        let offset = request.offset;
        const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
        if !offset.is_finite() || offset.fract() != 0.0 || !(0.0..=MAX_SAFE).contains(&offset) {
            return Err("offset must be a nonnegative safe integer.".to_string());
        }
        seen.insert(request.id.as_str());
    }

    let mut candidates: Vec<CandidateRecord> = Vec::new();
    let mut candidate_index: HashMap<String, usize> = HashMap::new();
    let mut matches: Vec<CandidateMatch> = Vec::with_capacity(requests.len());
    for request in requests {
        let proposition = by_id[request.id.as_str()];
        let hits = search.search(proposition, &request.hints);
        let offset = request.offset as usize;
        let page: &[CandidateHit] = if offset >= hits.len() {
            &[]
        } else {
            let end = (offset + CANDIDATE_PAGE_SIZE).min(hits.len());
            &hits[offset..end]
        };
        for hit in page {
            let idx = match candidate_index.get(&hit.node.id) {
                Some(&i) => i,
                None => {
                    let mut sessions: Vec<String> = Vec::new();
                    for point in &hit.node.provenance {
                        if !sessions.contains(&point.chat_id) {
                            sessions.push(point.chat_id.clone());
                        }
                    }
                    candidate_index.insert(hit.node.id.clone(), candidates.len());
                    candidates.push(CandidateRecord {
                        id: hit.node.id.clone(),
                        name: hit.node.name.clone(),
                        statement: hit.node.statement.clone(),
                        matched_aliases: Vec::new(),
                        sessions,
                    });
                    candidates.len() - 1
                }
            };
            if let Some(alias) = &hit.matched_alias {
                if !candidates[idx].matched_aliases.contains(alias) {
                    candidates[idx].matched_aliases.push(alias.clone());
                }
            }
        }
        let has_more = offset + page.len() < hits.len();
        matches.push(CandidateMatch {
            proposition_id: request.id.clone(),
            candidate_ids: page.iter().map(|hit| hit.node.id.clone()).collect(),
            offset,
            total_candidates: hits.len(),
            has_more,
            next_offset: has_more.then_some(offset + page.len()),
        });
    }
    Ok(CandidateBatch {
        matches,
        candidates,
    })
}

/// The auditor's first page, computed in code: one request per distinct
/// proposition id (first-occurrence order), hints-less at offset 0.
/// TS: the `initialCandidates` computation in `prepareAuditorReview`
/// (`tools/graph.ts:160`). The per-audit cursor-token minting itself
/// (stable tokens, continuation binding) is tool-session state and
/// belongs to the auditor tools layer.
pub fn compute_initial_candidates(
    search: &PropositionCandidateSearch,
    propositions: &[CandidateProposition],
) -> Result<CandidateBatch, String> {
    let mut ids: Vec<String> = Vec::new();
    for proposition in propositions {
        if !ids.contains(&proposition.id) {
            ids.push(proposition.id.clone());
        }
    }
    let requests: Vec<CandidateRequest> = ids
        .into_iter()
        .map(|id| CandidateRequest {
            id,
            hints: Vec::new(),
            offset: 0.0,
        })
        .collect();
    proposition_candidate_batch(search, propositions, &requests)
}

/// Reshape a batch into the auditor's match shape, minting a fresh
/// cursor per match that has a next page. TS: the `lookup` mapping in
/// `prepareAuditorReview` (`tools/graph.ts:145-158`) — there the minted
/// token is memoized per (id, hints, offset) key within one audit; this
/// pure reshape mints through the injected source instead.
pub fn auditor_candidate_batch(
    batch: &CandidateBatch,
    token_source: &mut dyn FnMut() -> String,
) -> AuditorCandidateBatch {
    AuditorCandidateBatch {
        matches: batch
            .matches
            .iter()
            .map(|m| AuditorCandidateMatch {
                proposition_id: m.proposition_id.clone(),
                candidate_ids: m.candidate_ids.clone(),
                next_cursor: m.next_offset.map(|_| token_source()),
            })
            .collect(),
        candidates: batch.candidates.clone(),
    }
}

// ─── digest, notes chunking, prose view ──────────────────────────────────────

/// Collapse every JS-whitespace run to one space — NOT trimmed
/// (`/\s+/g → " "`, `extraction.ts:480`).
fn collapse_js_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for c in text.chars() {
        if js_is_space(c) {
            if !in_run {
                out.push(' ');
                in_run = true;
            }
        } else {
            out.push(c);
            in_run = false;
        }
    }
    out
}

/// The same-source digest: nodes and chains whose provenance includes
/// this source (any point), ids verbatim; empty when the source owns
/// nothing. TS: `sourceDigest` (`extraction.ts:473-489`).
pub fn source_digest(graph: &DerivedGraph, source_id: &str) -> String {
    let name_of: HashMap<&str, &str> = graph
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.name.as_str()))
        .collect();
    let ours: Vec<&GraphNode> = graph
        .nodes
        .iter()
        .filter(|n| n.provenance.iter().any(|pt| pt.chat_id == source_id))
        .collect();
    let our_chains: Vec<&GraphChain> = graph
        .chains
        .iter()
        .filter(|c| c.provenance.iter().any(|pt| pt.chat_id == source_id))
        .collect();
    if ours.is_empty() && our_chains.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = vec![
        "THE GRAPH SO FAR — everything already extracted from this source (reference these ids verbatim):"
            .to_string(),
    ];
    for n in ours {
        lines.push(format!(
            "  {} | {} | {}",
            n.id,
            n.name,
            collapse_js_whitespace(&n.statement)
        ));
    }
    if !our_chains.is_empty() {
        lines.push(
            "DERIVATIONS ALREADY RECORDED (build on these; do not re-derive them):".to_string(),
        );
        for c in our_chains {
            let names = c
                .premises
                .iter()
                .map(|p| name_of.get(p.as_str()).copied().unwrap_or(p.as_str()))
                .collect::<Vec<_>>()
                .join(" ∧ ");
            lines.push(format!(
                "  [{} ⇒ {}]  {} ⇒ {}",
                c.premises.join(" + "),
                c.conclusion,
                names,
                name_of
                    .get(c.conclusion.as_str())
                    .copied()
                    .unwrap_or(c.conclusion.as_str())
            ));
        }
    }
    lines.join("\n")
}

/// Chunk notes text under a token budget, greedily by line — the loop
/// ported literally (`extraction.ts:1465-1480`): split on `"\n"`
/// (`\r` retained), flush the current chunk when it is non-empty and
/// the candidate's `ceil(utf16Len/4)` exceeds the budget; a single
/// over-budget line rides alone; the tail is pushed only when its JS
/// trim is non-empty (leading blank lines are lost, trailing ones ride
/// the last chunk). Whitespace-only text yields no chunks.
pub fn chunk_notes(text: &str, budget_tokens: u64) -> Vec<String> {
    if trim_js(text).is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.split('\n') {
        let candidate = if current.is_empty() {
            line.to_string()
        } else {
            format!("{current}\n{line}")
        };
        let candidate_tokens = (utf16_len(&candidate) as u64).div_ceil(4);
        if !current.is_empty() && candidate_tokens > budget_tokens {
            out.push(std::mem::take(&mut current));
            current = line.to_string();
        } else {
            current = candidate;
        }
    }
    if !trim_js(&current).is_empty() {
        out.push(current);
    }
    out
}

/// The message-id tag as coverage renders it (mirrors the private
/// `mid_of` in `coverage.rs`): a string id verbatim, absent →
/// `"undefined"`, other scalars via their JS spellings.
fn message_id_tag(message: &Value) -> String {
    match message.get("id") {
        None => "undefined".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

/// The extraction view: teacher-prose lines only (`TEACHER [<id>] …`),
/// joined with blank lines, under an `# <title>` head when the title
/// is non-empty. `failed_output_calls` defaults to
/// `coverage::failed_output_call_ids(messages)` when `None`.
/// TS: `proseView` (`extraction.ts:137-145`).
pub fn prose_view(
    messages: &[Value],
    title: Option<&str>,
    failed_output_calls: Option<&HashSet<String>>,
) -> String {
    let owned;
    let failed = match failed_output_calls {
        Some(set) => set,
        None => {
            owned = coverage::failed_output_call_ids(messages);
            &owned
        }
    };
    let mut lines: Vec<String> = Vec::new();
    for message in messages {
        lines.extend(coverage::message_view_lines(
            message,
            &message_id_tag(message),
            Some(failed),
        ));
    }
    let head = match title {
        Some(title) if !title.is_empty() => format!("# {title}\n\n"),
        _ => String::new(),
    };
    format!("{head}{}", lines.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NOW: &str = "2026-09-30T03:00:00.000Z";

    fn point(chat_id: &str, message_id: &str) -> ProvenancePoint {
        ProvenancePoint {
            chat_id: chat_id.into(),
            message_id: message_id.into(),
            extra: Map::new(),
        }
    }

    fn node_line(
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

    fn chain_line(
        id: &str,
        premises: &[&str],
        conclusion: &str,
        created_at: &str,
        chat_id: &str,
    ) -> GraphChain {
        GraphChain {
            id: id.into(),
            premises: premises.iter().map(|p| p.to_string()).collect(),
            conclusion: conclusion.into(),
            created_at: created_at.into(),
            provenance: vec![point(chat_id, "")],
            extra: Map::new(),
        }
    }

    fn prop(id: &str, name: &str, statement: &str, aliases: &[&str]) -> ExtractedProposition {
        ExtractedProposition {
            id: id.into(),
            name: name.into(),
            statement: statement.into(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            message_id: None,
        }
    }

    fn counter_ids() -> impl FnMut(&str) -> String {
        let mut n = 0u32;
        move |prefix: &str| {
            n += 1;
            format!("{prefix}{n:012x}")
        }
    }

    // parity: learnharness/src/core/graph.ts:92-94 chainKey
    #[test]
    fn chain_key_sorts_premises_and_joins() {
        assert_eq!(
            chain_key(&["n_b".into(), "n_a".into()], "n_c"),
            "n_a+n_b>n_c"
        );
        assert_eq!(chain_key(&["n_a".into()], "n_b"), "n_a>n_b");
        // chainKey itself does not dedupe — resolution does that upstream.
        assert_eq!(
            chain_key(&["n_a".into(), "n_a".into()], "n_b"),
            "n_a+n_a>n_b"
        );
    }

    // parity: learnharness/tests/graph.test.ts:281-309 — merger creates.
    #[test]
    fn merge_creates_nodes_and_chains_with_chat_level_provenance() {
        let findings = SessionFindings {
            propositions: vec![
                prop("p1", "Alpha", "Alpha intuition", &["alpha feel"]),
                prop("p2", "Beta rule", "Beta rule", &[]),
                prop("p3", "Gamma", "Gamma application", &[]),
            ],
            chains: vec![ExtractedChain {
                premises: vec!["p1".into()],
                conclusion: "p2".into(),
            }],
        };
        let mut ids = counter_ids();
        let plan = merge_findings_plan(
            &[],
            &[],
            &findings,
            &[],
            "chat_1",
            "2026-09-29T00:00:00.000Z",
            None,
            NOW,
            &mut ids,
        );
        assert_eq!(
            plan.stats,
            EmissionStats {
                nodes: 3,
                chains: Some(1),
                dropped_chains: None,
                extra: Map::new(),
            }
        );
        // Write order: node appends → chain appends → checkpoint last.
        assert_eq!(plan.ops.len(), 5);
        let node_ids: Vec<String> = plan
            .ops
            .iter()
            .filter_map(|op| match op {
                LedgerOp::AppendNode(n) => Some(n.id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            node_ids,
            ["n_000000000001", "n_000000000002", "n_000000000003"]
        );
        for op in &plan.ops[..3] {
            let LedgerOp::AppendNode(node) = op else {
                panic!("node op")
            };
            assert_eq!(node.created_at, NOW);
            assert_eq!(node.provenance, vec![point("chat_1", "")]);
        }
        let LedgerOp::AppendChain(chain) = &plan.ops[3] else {
            panic!("chain op");
        };
        assert_eq!(chain.id, "arg_000000000004");
        assert_eq!(chain.premises, ["n_000000000001"]);
        assert_eq!(chain.conclusion, "n_000000000002");
        assert_eq!(chain.provenance, vec![point("chat_1", "")]);
        assert_eq!(
            plan.ops[4],
            LedgerOp::AppendCheckpoint(SessionCheckpoint {
                chat_id: "chat_1".into(),
                folded_at: "2026-09-29T00:00:00.000Z".into(),
                extra: Map::new(),
            })
        );
    }

    // parity: learnharness/tests/graph.test.ts:391-402 — duplicate id in
    // one submit resolves once; :652-675 — no string matching without a
    // verdict (identical statement still creates).
    #[test]
    fn merge_skips_duplicate_submitted_ids_and_never_string_matches() {
        let findings = SessionFindings {
            propositions: vec![
                prop("p1", "Dup", "Dup statement", &[]),
                prop("p1", "Dup", "Dup statement", &[]),
            ],
            chains: vec![],
        };
        let mut ids = counter_ids();
        let plan =
            merge_findings_plan(&[], &[], &findings, &[], "chat_d", "f", None, NOW, &mut ids);
        assert_eq!(plan.stats.nodes, 1);
        assert_eq!(
            plan.ops
                .iter()
                .filter(|op| matches!(op, LedgerOp::AppendNode(_)))
                .count(),
            1
        );

        let existing = vec![node_line(
            "n_existing",
            "Alpha",
            "Alpha intuition",
            &[],
            "t0",
            vec![point("chat_1", "")],
        )];
        let findings = SessionFindings {
            propositions: vec![prop("r1", "Alpha", "Alpha intuition", &[])],
            chains: vec![],
        };
        let mut ids = counter_ids();
        let plan = merge_findings_plan(
            &existing,
            &[],
            &findings,
            &[],
            "chat_3",
            "f",
            None,
            NOW,
            &mut ids,
        );
        assert_eq!(
            plan.stats.nodes, 1,
            "identical statement without linkTo creates"
        );
        let LedgerOp::AppendNode(created) = &plan.ops[0] else {
            panic!("create op");
        };
        assert_ne!(created.id, "n_existing");
    }

    // parity: learnharness/tests/graph.test.ts:365-389 — merges are
    // INDEPENDENT per call: no cross-run identity is remembered (the
    // second identical merge re-creates everything under fresh ids;
    // only the checkpoint log grows by one line per merge).
    #[test]
    fn merge_is_independent_per_call() {
        let findings = SessionFindings {
            propositions: vec![
                prop("p1", "Rep one", "Independence one statement", &[]),
                prop("p2", "Rep two", "Independence two statement", &[]),
            ],
            chains: vec![ExtractedChain {
                premises: vec!["p1".into()],
                conclusion: "p2".into(),
            }],
        };
        let apply = |nodes: &mut Vec<GraphNode>,
                     chains: &mut Vec<GraphChain>,
                     checkpoints: &mut Vec<SessionCheckpoint>,
                     plan: &MergePlan| {
            for op in &plan.ops {
                match op {
                    LedgerOp::AppendNode(n) => nodes.push(n.clone()),
                    LedgerOp::AppendChain(c) => chains.push(c.clone()),
                    LedgerOp::RewriteChains(kept) => *chains = kept.clone(),
                    LedgerOp::AppendCheckpoint(cp) => checkpoints.push(cp.clone()),
                    LedgerOp::AppendCoverage(_) => {}
                }
            }
        };
        let mut ids = counter_ids();
        let mut nodes: Vec<GraphNode> = Vec::new();
        let mut chains: Vec<GraphChain> = Vec::new();
        let mut checkpoints: Vec<SessionCheckpoint> = Vec::new();
        let first = merge_findings_plan(
            &nodes,
            &chains,
            &findings,
            &[],
            "chat_rep",
            "folded-1",
            None,
            NOW,
            &mut ids,
        );
        assert_eq!(
            first.stats,
            EmissionStats {
                nodes: 2,
                chains: Some(1),
                dropped_chains: None,
                extra: Map::new(),
            }
        );
        apply(&mut nodes, &mut chains, &mut checkpoints, &first);
        let first_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();

        let second = merge_findings_plan(
            &nodes,
            &chains,
            &findings,
            &[],
            "chat_rep",
            "folded-2",
            None,
            NOW,
            &mut ids,
        );
        assert_eq!(second.stats, first.stats, "nothing remembered");
        apply(&mut nodes, &mut chains, &mut checkpoints, &second);

        let graph = get_graph(&nodes, &chains);
        assert_eq!(
            graph.nodes.len(),
            4,
            "propositions re-created as fresh nodes"
        );
        assert_eq!(graph.chains.len(), 2, "fresh endpoints — fresh assertions");
        assert!(
            graph.nodes[2..].iter().all(|n| !first_ids.contains(&n.id)),
            "second-run ids are all fresh"
        );
        assert_eq!(
            checkpoints.len(),
            2,
            "exactly one checkpoint line per merge"
        );
        assert_eq!(checkpoints[1].folded_at, "folded-2");
    }

    // parity: learnharness/tests/graph.test.ts:311-363 — messageId
    // anchors ride creates AND link-appends; chains stay chat-level.
    // Also :404-449 — link verdict appends a phrasing line, no new node.
    #[test]
    fn merge_link_appends_anchor_and_never_creates() {
        let existing = vec![node_line(
            "n_alpha",
            "Alpha",
            "Alpha intuition",
            &["alpha feel"],
            "t0",
            vec![point("chat_1", "")],
        )];
        let mut q1 = prop("q1", "Anchored again", "Anchored statement, rephrased", &[]);
        q1.message_id = Some("t2".into());
        let mut q2 = prop("q2", "Follows", "Follows the anchored claim", &[]);
        q2.message_id = Some("t2".into());
        let findings = SessionFindings {
            propositions: vec![q1, q2],
            chains: vec![ExtractedChain {
                premises: vec!["q1".into()],
                conclusion: "q2".into(),
            }],
        };
        let verdicts = vec![IdentityLink {
            id: "q1".into(),
            link_to: "n_alpha".into(),
        }];
        let mut ids = counter_ids();
        let plan = merge_findings_plan(
            &existing,
            &[],
            &findings,
            &verdicts,
            "chat_2",
            "f",
            None,
            NOW,
            &mut ids,
        );
        assert_eq!(plan.stats.nodes, 1, "q1 linked (no create), q2 created");
        assert_eq!(plan.stats.chains, Some(1));
        let LedgerOp::AppendNode(link_line) = &plan.ops[0] else {
            panic!("link op");
        };
        assert_eq!(link_line.id, "n_alpha");
        assert_eq!(link_line.name, "Anchored again");
        assert_eq!(link_line.provenance, vec![point("chat_2", "t2")]);
        assert_eq!(link_line.created_at, NOW);
        let LedgerOp::AppendChain(chain) = &plan.ops[2] else {
            panic!("chain op");
        };
        assert_eq!(chain.premises, ["n_alpha"]);
        assert_eq!(
            chain.provenance,
            vec![point("chat_2", "")],
            "chains stay chat-level"
        );

        // An anchor on a plain create stamps the passage id.
        let mut anchored = prop("p1", "Anchored", "Anchored statement", &[]);
        anchored.message_id = Some("t1".into());
        let findings = SessionFindings {
            propositions: vec![anchored],
            chains: vec![],
        };
        let mut ids = counter_ids();
        let plan =
            merge_findings_plan(&[], &[], &findings, &[], "chat_2", "f", None, NOW, &mut ids);
        let LedgerOp::AppendNode(created) = &plan.ops[0] else {
            panic!("create op");
        };
        assert_eq!(created.provenance, vec![point("chat_2", "t1")]);
    }

    // parity: graph.ts:169 (linkOf last wins), :182 (unknown linkTo
    // silently creates).
    #[test]
    fn merge_link_map_last_wins_and_unknown_link_creates() {
        let existing = vec![
            node_line("n_a", "A", "stmt a", &[], "t0", vec![point("c0", "")]),
            node_line("n_b", "B", "stmt b", &[], "t0", vec![point("c0", "")]),
        ];
        let findings = SessionFindings {
            propositions: vec![
                prop("p1", "X", "stmt x", &[]),
                prop("p2", "Y", "stmt y", &[]),
            ],
            chains: vec![],
        };
        let verdicts = vec![
            IdentityLink {
                id: "p1".into(),
                link_to: "n_a".into(),
            },
            IdentityLink {
                id: "p1".into(),
                link_to: "n_b".into(),
            },
            IdentityLink {
                id: "p2".into(),
                link_to: "n_missing".into(),
            },
        ];
        let mut ids = counter_ids();
        let plan = merge_findings_plan(
            &existing,
            &[],
            &findings,
            &verdicts,
            "chat_1",
            "f",
            None,
            NOW,
            &mut ids,
        );
        let LedgerOp::AppendNode(first) = &plan.ops[0] else {
            panic!("first op");
        };
        assert_eq!(first.id, "n_b", "the last verdict for p1 wins");
        assert_eq!(plan.stats.nodes, 1, "p2's unknown linkTo silently creates");
    }

    // parity: graph.ts:225-256 — assertedByChat dedupe, cross-chat reuse
    // of the arg id; unresolvable endpoints skip; premise dedupe +
    // conclusion-drop; stored premise order preserved.
    #[test]
    fn merge_chains_dedupe_reuse_and_resolve() {
        let existing_nodes = vec![
            node_line("n_a", "A", "a", &[], "t0", vec![point("chat_1", "")]),
            node_line("n_b", "B", "b", &[], "t0", vec![point("chat_2", "")]),
            node_line("n_c", "C", "c", &[], "t0", vec![point("chat_1", "")]),
        ];
        // chat_1 already asserted [n_a]⇒n_c; chat_2 asserted [n_b]⇒n_c.
        let existing_chains = vec![
            chain_line("arg_11", &["n_a"], "n_c", "t1", "chat_1"),
            chain_line("arg_22", &["n_b"], "n_c", "t2", "chat_2"),
        ];
        let findings = SessionFindings {
            propositions: vec![],
            chains: vec![
                // Same key as chat_1's (order differs from nothing here):
                // already asserted by THIS chat -> skip.
                ExtractedChain {
                    premises: vec!["n_a".into()],
                    conclusion: "n_c".into(),
                },
                // Known key from another chat -> reuse arg_22, count it.
                ExtractedChain {
                    premises: vec!["n_b".into()],
                    conclusion: "n_c".into(),
                },
                // Unresolvable conclusion -> skip silently.
                ExtractedChain {
                    premises: vec!["n_a".into()],
                    conclusion: "n_nope".into(),
                },
                // New key, premises stored in resolution order (n_c, n_a),
                // not sorted.
                ExtractedChain {
                    premises: vec!["n_c".into(), "n_a".into()],
                    conclusion: "n_b".into(),
                },
                // Premise == conclusion drops; then empty -> skip.
                ExtractedChain {
                    premises: vec!["n_a".into()],
                    conclusion: "n_a".into(),
                },
            ],
        };
        let mut ids = counter_ids();
        let plan = merge_findings_plan(
            &existing_nodes,
            &existing_chains,
            &findings,
            &[],
            "chat_1",
            "f",
            None,
            NOW,
            &mut ids,
        );
        assert_eq!(plan.stats.chains, Some(2));
        let appended: Vec<&GraphChain> = plan
            .ops
            .iter()
            .filter_map(|op| match op {
                LedgerOp::AppendChain(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(appended.len(), 2);
        assert_eq!(
            appended[0].id, "arg_22",
            "known key from another chat reuses its id"
        );
        assert_eq!(appended[0].provenance, vec![point("chat_1", "")]);
        assert_eq!(
            appended[1].premises,
            ["n_c", "n_a"],
            "stored order kept, not sorted"
        );
        assert_eq!(appended[1].id, "arg_000000000001");
    }

    // parity: graph.ts:242-246 — duplicate local ids resolving to one
    // node collapse in the premises.
    #[test]
    fn merge_chain_premises_dedupe_after_resolution() {
        let existing = vec![node_line(
            "n_shared",
            "S",
            "s",
            &[],
            "t0",
            vec![point("chat_1", "")],
        )];
        let findings = SessionFindings {
            propositions: vec![
                prop("p1", "One", "one phrasing", &[]),
                prop("p2", "Two", "two phrasing", &[]),
                prop("p3", "End", "end", &[]),
            ],
            chains: vec![ExtractedChain {
                premises: vec!["p1".into(), "p2".into()],
                conclusion: "p3".into(),
            }],
        };
        let verdicts = vec![
            IdentityLink {
                id: "p1".into(),
                link_to: "n_shared".into(),
            },
            IdentityLink {
                id: "p2".into(),
                link_to: "n_shared".into(),
            },
        ];
        let mut ids = counter_ids();
        let plan = merge_findings_plan(
            &existing,
            &[],
            &findings,
            &verdicts,
            "chat_1",
            "f",
            None,
            NOW,
            &mut ids,
        );
        let chain = plan
            .ops
            .iter()
            .find_map(|op| match op {
                LedgerOp::AppendChain(c) => Some(c),
                _ => None,
            })
            .expect("chain appended");
        assert_eq!(
            chain.premises,
            ["n_shared"],
            "two phrasings of one premise collapse"
        );
    }

    // parity: graph.ts:284-288 — chat path appends coverage entries
    // (no checkpoint); notes path appends the sessions checkpoint.
    #[test]
    fn merge_checkpoint_kinds_follow_the_door() {
        let findings = SessionFindings::default();
        let entries = vec![
            CoverageEntry {
                chat_id: "chat_1".into(),
                fp: "aa".into(),
                tokens: 3,
                folded_at: NOW.into(),
            },
            CoverageEntry {
                chat_id: "chat_1".into(),
                fp: "bb".into(),
                tokens: 4,
                folded_at: NOW.into(),
            },
        ];
        let mut ids = counter_ids();
        let plan = merge_findings_plan(
            &[],
            &[],
            &findings,
            &[],
            "chat_1",
            "folded",
            Some(&entries),
            NOW,
            &mut ids,
        );
        assert_eq!(
            plan.ops,
            vec![
                LedgerOp::AppendCoverage(entries[0].clone()),
                LedgerOp::AppendCoverage(entries[1].clone()),
            ],
            "coverage entries only — no sessions checkpoint on the chat door"
        );

        let mut ids = counter_ids();
        let plan = merge_findings_plan(
            &[],
            &[],
            &findings,
            &[],
            "src_x",
            "imported-at",
            None,
            NOW,
            &mut ids,
        );
        assert_eq!(
            plan.ops,
            vec![LedgerOp::AppendCheckpoint(SessionCheckpoint {
                chat_id: "src_x".into(),
                folded_at: "imported-at".into(),
                extra: Map::new(),
            })],
            "notes door: whole-file checkpoint stamped with the import time"
        );

        // Some(empty) mirrors TS `coverage !== undefined`: nothing at all.
        let mut ids = counter_ids();
        let plan = merge_findings_plan(
            &[],
            &[],
            &findings,
            &[],
            "chat_1",
            "folded",
            Some(&[]),
            NOW,
            &mut ids,
        );
        assert!(plan.ops.is_empty());
    }

    // parity: learnharness/tests/extraction.test.ts:2480-2526 — a
    // redundant arrival appends (stats count it), then simplification
    // drops it in-plan (droppedChains counts lines).
    #[test]
    fn merge_plan_simplifies_over_existing_plus_appended() {
        let existing_nodes = vec![
            node_line("n_a", "A", "a", &[], "t0", vec![point("chat_1", "")]),
            node_line("n_b", "B", "b", &[], "t0", vec![point("chat_1", "")]),
            node_line("n_c", "C", "c", &[], "t0", vec![point("chat_1", "")]),
            node_line("n_x", "X", "x", &[], "t0", vec![point("chat_1", "")]),
            node_line("n_y", "Y", "y", &[], "t0", vec![point("chat_1", "")]),
        ];
        let existing_chains = vec![
            chain_line(
                "arg_1",
                &["n_a", "n_b"],
                "n_x",
                "2026-09-30T01:00:00.000Z",
                "chat_1",
            ),
            chain_line(
                "arg_2",
                &["n_x", "n_c"],
                "n_y",
                "2026-09-30T02:00:00.000Z",
                "chat_1",
            ),
        ];
        let findings = SessionFindings {
            propositions: vec![],
            chains: vec![ExtractedChain {
                premises: vec!["n_a".into(), "n_b".into(), "n_c".into()],
                conclusion: "n_y".into(),
            }],
        };
        let mut ids = counter_ids();
        let plan = merge_findings_plan(
            &existing_nodes,
            &existing_chains,
            &findings,
            &[],
            "chat_1",
            "f",
            None,
            NOW,
            &mut ids,
        );
        assert_eq!(plan.stats.chains, Some(1), "the append happened");
        assert_eq!(
            plan.stats.dropped_chains,
            Some(1),
            "then simplification removed it"
        );
        // op order: append -> rewrite -> checkpoint.
        assert!(matches!(plan.ops[0], LedgerOp::AppendChain(_)));
        let LedgerOp::RewriteChains(kept) = &plan.ops[1] else {
            panic!("rewrite op");
        };
        assert_eq!(
            kept.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["arg_1", "arg_2"]
        );
        assert!(matches!(plan.ops[2], LedgerOp::AppendCheckpoint(_)));
    }

    // parity: learnharness/tests/extraction.test.ts:2434-2479 — the
    // simplify rules (owner example, fewest-premises, independent
    // routes, transitive ancestry, whole-key drops).
    #[test]
    fn simplify_rules_match_the_ts_cases() {
        let owner_example = vec![
            chain_line(
                "arg_3",
                &["n_a", "n_b", "n_c"],
                "n_y",
                "2026-09-30T03:00:00.000Z",
                "s",
            ),
            chain_line(
                "arg_1",
                &["n_a", "n_b"],
                "n_x",
                "2026-09-30T01:00:00.000Z",
                "s",
            ),
            chain_line(
                "arg_2",
                &["n_x", "n_c"],
                "n_y",
                "2026-09-30T02:00:00.000Z",
                "s",
            ),
        ];
        let (kept, dropped) = simplify_chains(&owner_example);
        let mut ids: Vec<&str> = kept.iter().map(|c| c.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["arg_1", "arg_2"]);
        assert_eq!(dropped, 1);

        let fewest = vec![
            chain_line("arg_1", &["n_a"], "n_z", "2026-09-30T01:00:00.000Z", "s"),
            chain_line(
                "arg_2",
                &["n_a", "n_b"],
                "n_z",
                "2026-09-30T02:00:00.000Z",
                "s",
            ),
        ];
        let (kept, dropped) = simplify_chains(&fewest);
        assert_eq!(
            kept.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["arg_1"]
        );
        assert_eq!(dropped, 1);

        let routes = vec![
            chain_line("arg_1", &["n_a"], "n_y", "2026-09-30T01:00:00.000Z", "s"),
            chain_line("arg_2", &["n_b"], "n_y", "2026-09-30T02:00:00.000Z", "s"),
            chain_line(
                "arg_3",
                &["n_c", "n_d"],
                "n_y",
                "2026-09-30T03:00:00.000Z",
                "s",
            ),
            chain_line(
                "arg_4",
                &["n_a", "n_c"],
                "n_y",
                "2026-09-30T04:00:00.000Z",
                "s",
            ),
        ];
        let (kept, dropped) = simplify_chains(&routes);
        let mut ids: Vec<&str> = kept.iter().map(|c| c.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["arg_1", "arg_2", "arg_3"]);
        assert_eq!(dropped, 1);

        let transitive = vec![
            chain_line("arg_1", &["n_w"], "n_a", "2026-09-30T01:00:00.000Z", "s"),
            chain_line(
                "arg_2",
                &["n_a", "n_b"],
                "n_x",
                "2026-09-30T02:00:00.000Z",
                "s",
            ),
            chain_line(
                "arg_3",
                &["n_x", "n_c"],
                "n_y",
                "2026-09-30T03:00:00.000Z",
                "s",
            ),
            chain_line(
                "arg_4",
                &["n_w", "n_b", "n_c"],
                "n_y",
                "2026-09-30T04:00:00.000Z",
                "s",
            ),
        ];
        let (kept, dropped) = simplify_chains(&transitive);
        let mut ids: Vec<&str> = kept.iter().map(|c| c.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["arg_1", "arg_2", "arg_3"]);
        assert_eq!(dropped, 1);

        // Same-key lines drop together — every provenance line of a
        // dropped key dies, the kept key's lines all stay.
        let mk = |id: &str, premises: &[&str], created: &str, chat: &str| {
            chain_line(id, premises, "n_z", created, chat)
        };
        let lines = vec![
            mk("arg_1", &["n_a"], "2026-09-30T01:00:00.000Z", "s1"),
            mk("arg_1", &["n_a"], "2026-09-30T01:00:00.000Z", "s2"),
            mk("arg_2", &["n_a", "n_b"], "2026-09-30T02:00:00.000Z", "s1"),
            mk("arg_2", &["n_a", "n_b"], "2026-09-30T02:00:00.000Z", "s2"),
        ];
        let (kept, dropped) = simplify_chains(&lines);
        assert_eq!(
            kept.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["arg_1", "arg_1"]
        );
        assert_eq!(dropped, 2, "dropped count is LINES, not keys");

        // Fewer than 2 lines: unchanged.
        let single = vec![chain_line("arg_1", &["n_a"], "n_z", "t", "s")];
        assert_eq!(simplify_chains(&single), (single.clone(), 0));
        assert_eq!(simplify_chains(&[]), (vec![], 0));
    }

    // parity: graph.ts:324-340 — the ancestry walk is cycle-guarded
    // (visiting set returns empty; the cycle member is not memoized).
    #[test]
    fn simplify_ancestry_survives_cycles() {
        // n_a => n_x and n_x => n_a form a cycle; [n_x]=>n_y is kept and
        // makes [n_a]=>n_y redundant by ancestry-cover through the cycle.
        let lines = vec![
            chain_line("arg_1", &["n_a"], "n_x", "2026-09-30T01:00:00.000Z", "s"),
            chain_line("arg_2", &["n_x"], "n_a", "2026-09-30T02:00:00.000Z", "s"),
            chain_line("arg_3", &["n_x"], "n_y", "2026-09-30T03:00:00.000Z", "s"),
            chain_line("arg_4", &["n_a"], "n_y", "2026-09-30T04:00:00.000Z", "s"),
        ];
        let (kept, dropped) = simplify_chains(&lines);
        assert_eq!(
            kept.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["arg_1", "arg_2", "arg_3"]
        );
        assert_eq!(dropped, 1);
    }

    // parity: graph.ts:406-442 getGraph; graph.test.ts:735-752 raw
    // lines + merge (first line defines; later phrasings join aliases).
    #[test]
    fn get_graph_merges_lines_first_line_wins() {
        let nodes = vec![
            node_line(
                "n_1",
                "First",
                "Phrasing m1",
                &["dup", "dup", ""],
                "t1",
                vec![point("c", "m1")],
            ),
            node_line(
                "n_1",
                "Later name ignored",
                "Phrasing m2",
                &["dup", "new alias", "Phrasing m2", ""],
                "t2",
                vec![point("c", "m1"), point("c", "m2")],
            ),
            node_line("n_2", "Other", "", &[], "t3", vec![]),
            // Empty later statement never joins aliases.
            node_line("n_2", "Other", "", &["x"], "t4", vec![point("c", "m9")]),
        ];
        let chains = vec![
            chain_line("arg_1", &["n_2", "n_1"], "n_1", "t1", "c1"),
            // Same key (premise order differs) — provenance unions only.
            {
                let mut c = chain_line("arg_9", &["n_1", "n_2"], "n_1", "t9", "c2");
                c.provenance.push(point("c1", ""));
                c
            },
        ];
        let graph = get_graph(&nodes, &chains);
        assert_eq!(graph.nodes.len(), 2);
        let merged = &graph.nodes[0];
        assert_eq!(merged.name, "First");
        assert_eq!(merged.statement, "Phrasing m1");
        assert_eq!(merged.created_at, "t1");
        assert_eq!(
            merged.aliases,
            ["dup", "dup", "", "Phrasing m2", "new alias"],
            "first line's aliases verbatim (dups/empty kept); later phrasings appended once"
        );
        assert_eq!(merged.provenance, vec![point("c", "m1"), point("c", "m2")]);
        assert_eq!(graph.nodes[1].aliases, ["x"]);

        assert_eq!(graph.chains.len(), 1);
        assert_eq!(graph.chains[0].id, "arg_1", "first line's id stands");
        assert_eq!(
            graph.chains[0].premises,
            ["n_2", "n_1"],
            "first line's stored order"
        );
        assert_eq!(graph.chains[0].created_at, "t1");
        assert_eq!(
            graph.chains[0].provenance,
            vec![point("c1", ""), point("c2", "")]
        );
    }

    // parity: graph.ts:457-505 deriveView; graph.test.ts:1243-1310.
    #[test]
    fn derive_view_collapses_single_and_mints_implication_nodes() {
        let graph = DerivedGraph {
            nodes: vec![
                node_line("n_a", "Alpha", "a", &[], "t", vec![point("c", "")]),
                node_line("n_b", "Beta", "b", &[], "t", vec![point("c", "")]),
                node_line("n_c", "Gamma", "g", &[], "t", vec![point("c", "")]),
            ],
            chains: vec![
                chain_line("arg_single", &["n_a"], "n_b", "t1", "c"),
                chain_line("arg_multi", &["n_b", "n_a"], "n_c", "t2", "c"),
                // Dangling: missing member drops everywhere.
                chain_line("arg_dangling", &["n_missing"], "n_b", "t3", "c"),
                // A second direct arrow already implied — logical dedupe.
                chain_line("arg_dup", &["n_a"], "n_b", "t4", "c2"),
            ],
        };
        let view = derive_view(&graph);
        // View nodes: propositions + the one multi-premise imp node.
        assert_eq!(view.nodes.len(), 4);
        let imp = &view.nodes[3];
        assert_eq!(imp.id, "arg_multi");
        assert_eq!(imp.name, "⟹");
        // Premise names sorted by id (n_a before n_b), joined ", ".
        assert_eq!(imp.statement, "Alpha, Beta → Gamma");
        assert_eq!(
            view.logical_edges,
            vec![
                GraphEdge {
                    from: "n_a".into(),
                    to: "n_b".into()
                },
                GraphEdge {
                    from: "n_b".into(),
                    to: "n_c".into()
                },
                GraphEdge {
                    from: "n_a".into(),
                    to: "n_c".into()
                },
            ]
        );
        assert_eq!(
            view.edges,
            vec![
                GraphEdge {
                    from: "n_a".into(),
                    to: "n_b".into()
                },
                GraphEdge {
                    from: "n_b".into(),
                    to: "arg_multi".into()
                },
                GraphEdge {
                    from: "n_a".into(),
                    to: "arg_multi".into()
                },
                GraphEdge {
                    from: "arg_multi".into(),
                    to: "n_c".into()
                },
                GraphEdge {
                    from: "n_a".into(),
                    to: "n_b".into()
                },
            ],
            "single-premise direct (twice: two chains), multi fans through the imp node, dangling dropped"
        );
        assert_eq!(
            view.imp_links,
            vec![ImpLink {
                id: "arg_multi".into(),
                premises: vec!["n_b".into(), "n_a".into()],
                conclusion: "n_c".into(),
            }]
        );
    }

    fn candidate_node(id: &str, name: &str, statement: &str, aliases: &[&str]) -> GraphNode {
        node_line(
            id,
            name,
            statement,
            aliases,
            "2026-01-01T00:00:00Z",
            vec![point("source", "")],
        )
    }

    fn candidate_prop(id: &str, statement: &str) -> CandidateProposition {
        CandidateProposition {
            id: id.into(),
            name: String::new(),
            statement: statement.into(),
            aliases: vec![],
        }
    }

    fn req(id: &str) -> CandidateRequest {
        CandidateRequest {
            id: id.into(),
            hints: vec![],
            offset: 0.0,
        }
    }

    // parity: proposition-candidates.test.ts:19-33 — ranking, full words.
    #[test]
    fn bm25_ranks_word_overlap_and_matches_full_words() {
        let search = create_proposition_candidate_search(&[
            candidate_node(
                "specific",
                "Metric",
                "Distances obey the triangle inequality.",
                &[],
            ),
            candidate_node("generic", "Triangle", "A triangle has three corners.", &[]),
        ]);
        let hits = search.search(&candidate_prop("p", "inequality * triangle [metric]"), &[]);
        assert_eq!(
            hits.iter().map(|h| h.node.id.as_str()).collect::<Vec<_>>(),
            ["specific", "generic"]
        );

        let search = create_proposition_candidate_search(&[
            candidate_node("yes", "Form", "A form consumes vectors.", &[]),
            candidate_node(
                "no",
                "Information",
                "Transformation preserves information.",
                &[],
            ),
        ]);
        let hits = search.search(&candidate_prop("p", "form"), &[]);
        assert_eq!(
            hits.iter().map(|h| h.node.id.as_str()).collect::<Vec<_>>(),
            ["yes"]
        );
    }

    // parity: proposition-candidates.test.ts:35-38 — NFKC + case +
    // non-Latin retention.
    #[test]
    fn bm25_normalizes_unicode_and_case() {
        let search = create_proposition_candidate_search(&[candidate_node(
            "n",
            "ＡＬＰＨＡ",
            "Σχήμα αβγ",
            &[],
        )]);
        let hits = search.search(&candidate_prop("p", "alpha ΑΒΓ"), &[]);
        assert_eq!(hits[0].node.id, "n");
    }

    // parity: proposition-candidates.test.ts:40-60 — matched alias with
    // canonical statement; hints add; finding aliases auto-search.
    #[test]
    fn bm25_matched_alias_hints_and_finding_aliases() {
        let nodes = vec![candidate_node(
            "n",
            "Legacy label",
            "The original assertion remains canonical.",
            &["An amber canoe travels upstream."],
        )];
        let proposed = vec![candidate_prop("p", "An amber canoe travels upstream.")];
        let out = proposition_candidate_batch(
            &create_proposition_candidate_search(&nodes),
            &proposed,
            &[req("p")],
        )
        .unwrap();
        assert_eq!(out.candidates[0].statement, nodes[0].statement);
        assert_eq!(out.candidates[0].matched_aliases, nodes[0].aliases);
        assert_eq!(out.candidates[0].sessions, ["source"]);

        let search = create_proposition_candidate_search(&[
            candidate_node("base", "Amber", "Canoe", &[]),
            candidate_node("hint", "Violet", "Kayak", &[]),
        ]);
        let hits = search.search(&candidate_prop("p", "amber"), &["violet".into()]);
        let mut ids: Vec<&str> = hits.iter().map(|h| h.node.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["base", "hint"]);

        let proposed = CandidateProposition {
            aliases: vec!["amber canoe".into()],
            ..candidate_prop("p", "Other words")
        };
        let hits =
            create_proposition_candidate_search(&[candidate_node("n", "Amber", "Canoe", &[])])
                .search(&proposed, &[]);
        assert_eq!(hits[0].node.id, "n");
    }

    // parity: proposition-candidates.ts:117 — an alias whose own words
    // do not intersect the query never reports as matched, even when
    // its text wins on the repeated canonical name.
    #[test]
    fn bm25_alias_matched_only_when_its_own_words_match() {
        let filler = "one two three four five six seven eight nine ten eleven twelve";
        let nodes = vec![candidate_node("n", "Amber", filler, &["Violet kayak"])];
        let out = proposition_candidate_batch(
            &create_proposition_candidate_search(&nodes),
            &[candidate_prop("p", "amber")],
            &[req("p")],
        )
        .unwrap();
        assert_eq!(out.candidates.len(), 1);
        assert!(
            out.candidates[0].matched_aliases.is_empty(),
            "the alias won on the name alone — not a match"
        );
    }

    // parity: proposition-candidates.test.ts:62-83 — batch dedupe and
    // deterministic pagination at page size 5.
    #[test]
    fn bm25_batch_dedupes_bodies_and_paginates() {
        let nodes = vec![candidate_node(
            "n",
            "Legacy",
            "Original wording.",
            &["Amber canoe", "Violet kayak"],
        )];
        let out = proposition_candidate_batch(
            &create_proposition_candidate_search(&nodes),
            &[
                candidate_prop("p1", "amber canoe"),
                candidate_prop("p2", "violet kayak"),
            ],
            &[req("p1"), req("p2")],
        )
        .unwrap();
        assert_eq!(
            out.matches
                .iter()
                .map(|m| m.candidate_ids.clone())
                .collect::<Vec<_>>(),
            [["n".to_string()], ["n".to_string()]]
        );
        assert_eq!(out.candidates.len(), 1);
        assert_eq!(
            out.candidates[0].matched_aliases,
            ["Amber canoe", "Violet kayak"]
        );

        assert_eq!(CANDIDATE_PAGE_SIZE, 5);
        let nodes: Vec<GraphNode> = (0..12)
            .map(|i| candidate_node(&format!("n{i:02}"), "Amber", "Canoe", &[]))
            .collect();
        let search = create_proposition_candidate_search(&nodes);
        let proposed = vec![candidate_prop("p", "amber")];
        let first = proposition_candidate_batch(&search, &proposed, &[req("p")]).unwrap();
        assert_eq!(
            first.matches[0],
            CandidateMatch {
                proposition_id: "p".into(),
                candidate_ids: ["n00", "n01", "n02", "n03", "n04"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                offset: 0,
                total_candidates: 12,
                has_more: true,
                next_offset: Some(5),
            }
        );
        let second = proposition_candidate_batch(
            &search,
            &proposed,
            &[CandidateRequest {
                id: "p".into(),
                hints: vec![],
                offset: 5.0,
            }],
        )
        .unwrap();
        assert_eq!(
            second.matches[0].candidate_ids,
            ["n05", "n06", "n07", "n08", "n09"]
        );
        let third = proposition_candidate_batch(
            &search,
            &proposed,
            &[CandidateRequest {
                id: "p".into(),
                hints: vec![],
                offset: 10.0,
            }],
        )
        .unwrap();
        assert_eq!(third.matches[0].candidate_ids, ["n10", "n11"]);
        assert!(!third.matches[0].has_more);
        assert_eq!(third.matches[0].next_offset, None);
    }

    // parity: proposition-candidates.test.ts:85-135 — repeat stability,
    // no-match vs exhausted page, empty graph/stopword query, first-id
    // wins, validation errors, duplicate-alias score invariance.
    #[test]
    fn bm25_batch_edges_and_validation() {
        let search =
            create_proposition_candidate_search(&[candidate_node("n", "Amber", "Canoe", &[])]);
        let proposed = vec![candidate_prop("p", "amber")];
        let a = proposition_candidate_batch(&search, &proposed, &[req("p")]).unwrap();
        let b = proposition_candidate_batch(&search, &proposed, &[req("p")]).unwrap();
        assert_eq!(a, b, "repeating a request suppresses nothing");

        let no_match =
            proposition_candidate_batch(&search, &[candidate_prop("p", "violet")], &[req("p")])
                .unwrap();
        assert_eq!(no_match.matches[0].total_candidates, 0);
        let beyond = proposition_candidate_batch(
            &search,
            &[candidate_prop("p", "violet")],
            &[CandidateRequest {
                id: "p".into(),
                hints: vec!["amber".into()],
                offset: 10.0,
            }],
        )
        .unwrap();
        assert_eq!(beyond.matches[0].total_candidates, 1);
        assert!(!beyond.matches[0].has_more);
        assert!(
            beyond.candidates.is_empty(),
            "an exhausted page returns no bodies"
        );

        assert!(create_proposition_candidate_search(&[])
            .search(&candidate_prop("p", "amber"), &[])
            .is_empty());
        assert!(search
            .search(&candidate_prop("p", "the and of"), &[])
            .is_empty());

        // Conflicting duplicate ids search the FIRST occurrence.
        let search = create_proposition_candidate_search(&[
            candidate_node("canoe", "Amber", "Canoe", &[]),
            candidate_node("kayak", "Violet", "Kayak", &[]),
        ]);
        let out = proposition_candidate_batch(
            &search,
            &[
                candidate_prop("p1", "Amber canoe"),
                candidate_prop("p1", "Violet kayak"),
            ],
            &[req("p1")],
        )
        .unwrap();
        assert_eq!(out.matches[0].candidate_ids, ["canoe"]);
        assert_eq!(
            out.candidates
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            ["canoe"]
        );

        // Validation errors, exact TS messages.
        let empty_search = create_proposition_candidate_search(&[]);
        let proposed = vec![candidate_prop("p", "amber")];
        assert_eq!(
            proposition_candidate_batch(&empty_search, &proposed, &[req("invented")]).unwrap_err(),
            "Unknown proposition id \"invented\". Use an id from the proposed findings."
        );
        assert_eq!(
            proposition_candidate_batch(&empty_search, &proposed, &[req("p"), req("p")])
                .unwrap_err(),
            "Repeated proposition id \"p\". Combine its hints in one request."
        );
        for offset in [-1.0, 0.5, f64::INFINITY, 9_007_199_254_740_992.0] {
            assert_eq!(
                proposition_candidate_batch(
                    &empty_search,
                    &proposed,
                    &[CandidateRequest {
                        id: "p".into(),
                        hints: vec![],
                        offset,
                    }],
                )
                .unwrap_err(),
                "offset must be a nonnegative safe integer.",
                "offset {offset}"
            );
        }

        // Duplicate aliases do not inflate the score (Set-deduped texts).
        let dup = create_proposition_candidate_search(&[candidate_node(
            "n",
            "Legacy",
            "Canonical",
            &["Amber canoe", "Amber canoe"],
        )]);
        let single = create_proposition_candidate_search(&[candidate_node(
            "n",
            "Legacy",
            "Canonical",
            &["Amber canoe"],
        )]);
        let proposed = candidate_prop("p", "amber canoe");
        assert_eq!(
            dup.search(&proposed, &[])[0].score,
            single.search(&proposed, &[])[0].score
        );
    }

    // parity: tools/graph.ts:160 — initial candidates: distinct ids in
    // first-occurrence order, first page of 5.
    #[test]
    fn compute_initial_candidates_pages_distinct_ids() {
        let nodes: Vec<GraphNode> = (0..7)
            .map(|i| candidate_node(&format!("n{i}"), "Amber", "Canoe", &[]))
            .collect();
        let search = create_proposition_candidate_search(&nodes);
        let proposed = vec![
            candidate_prop("p2", "amber"),
            candidate_prop("p1", "amber"),
            candidate_prop("p2", "amber"),
        ];
        let batch = compute_initial_candidates(&search, &proposed).unwrap();
        assert_eq!(
            batch
                .matches
                .iter()
                .map(|m| m.proposition_id.as_str())
                .collect::<Vec<_>>(),
            ["p2", "p1"]
        );
        assert_eq!(batch.matches[0].candidate_ids.len(), 5);
        assert_eq!(batch.matches[0].next_offset, Some(5));

        let mut minted = 0;
        let auditor = auditor_candidate_batch(&batch, &mut || {
            minted += 1;
            format!("cursor-{minted}")
        });
        assert_eq!(auditor.matches[0].next_cursor.as_deref(), Some("cursor-1"));
        assert_eq!(
            auditor.candidates.len(),
            5,
            "bodies deduped across the batch"
        );
    }

    // parity: learnharness/tests/extraction.test.ts:2162-2190 —
    // sourceDigest renders the same-source truth and stays empty for a
    // barren source. Statement whitespace collapses untrimmed.
    #[test]
    fn source_digest_renders_only_the_sources_material() {
        let graph = DerivedGraph {
            nodes: vec![
                node_line(
                    "n_a",
                    "Self-ownership",
                    "  statement\n\tof  Self-ownership  ",
                    &[],
                    "t",
                    vec![point("src_1", "")],
                ),
                node_line(
                    "n_x",
                    "Foreign key",
                    "statement of Foreign key",
                    &[],
                    "t",
                    vec![point("src_2", "")],
                ),
            ],
            chains: vec![
                chain_line("arg_1", &["n_a"], "n_x", "t", "src_1"),
                chain_line("arg_2", &["n_x"], "n_a", "t", "src_2"),
            ],
        };
        assert_eq!(source_digest(&graph, "src_9"), "");
        let digest = source_digest(&graph, "src_1");
        let expected = concat!(
            "THE GRAPH SO FAR — everything already extracted from this source (reference these ids verbatim):\n",
            "  n_a | Self-ownership |  statement of Self-ownership \n",
            "DERIVATIONS ALREADY RECORDED (build on these; do not re-derive them):\n",
            "  [n_a ⇒ n_x]  Self-ownership ⇒ Foreign key",
        );
        assert_eq!(digest, expected);
        assert!(!digest.contains("n_x |"), "other sources' nodes never leak");

        // Unknown chain members fall back to raw ids; names resolve
        // through the whole graph (n_x's name above came from src_2's node).
        let graph = DerivedGraph {
            nodes: vec![],
            chains: vec![chain_line(
                "arg_1",
                &["n_gone"],
                "n_also_gone",
                "t",
                "src_1",
            )],
        };
        assert_eq!(
            source_digest(&graph, "src_1"),
            concat!(
                "THE GRAPH SO FAR — everything already extracted from this source (reference these ids verbatim):\n",
                "DERIVATIONS ALREADY RECORDED (build on these; do not re-derive them):\n",
                "  [n_gone ⇒ n_also_gone]  n_gone ⇒ n_also_gone",
            )
        );
    }

    // parity: extraction.ts:1465-1480 chunkNotes — the literal loop.
    #[test]
    fn chunk_notes_matches_the_literal_loop() {
        assert_eq!(chunk_notes("", 4096), Vec::<String>::new());
        assert_eq!(chunk_notes("  \n\t \n", 4096), Vec::<String>::new());
        assert_eq!(chunk_notes("one line", 4096), ["one line"]);

        // Greedy flush: "aaaa\nbbbb" is 9 units -> ceil(9/4)=3 > 2.
        assert_eq!(chunk_notes("aaaa\nbbbb\ncccc", 2), ["aaaa", "bbbb", "cccc"]);
        // Exact fit stays: "aaaa\nbbbb" = 3 tokens == budget 3.
        assert_eq!(chunk_notes("aaaa\nbbbb", 3), ["aaaa\nbbbb"]);

        // A single over-budget line rides alone (never split).
        let long = "x".repeat(40);
        assert_eq!(chunk_notes(&format!("{long}\nb"), 1), [long.as_str(), "b"]);

        // \r is retained at line ends (split on \n only).
        assert_eq!(chunk_notes("ab\r\ncd", 4096), ["ab\r\ncd"]);

        // Leading blank lines are lost; a trailing newline rides the
        // tail chunk (the loop joins verbatim, trim only gates the push).
        assert_eq!(chunk_notes("\n\naaaa\n", 4096), ["aaaa\n"]);

        // UTF-16 length: two astral chars = 4 units = 1 token; joining
        // "\n💡💡" makes 5 units = 2 tokens > budget 1 -> flush.
        assert_eq!(chunk_notes("💡💡\n💡💡", 1), ["💡💡", "💡💡"]);
    }

    // parity: extraction.ts:137-145 proseView; extraction.test.ts:341-390.
    #[test]
    fn prose_view_renders_teacher_prose_with_title_head() {
        let messages = vec![
            json!({"id": "u1", "role": "user", "content": "teach me"}),
            json!({"id": "a1", "role": "assistant", "content": [
                {"type": "text", "text": "  First passage.  "},
                {"type": "thinking", "thinking": "hidden"},
                {"type": "toolCall", "id": "s1", "name": "send_to_user", "arguments": {"message": "Second passage."}}
            ]}),
            json!({"id": "a2", "role": "assistant", "content": [
                {"type": "text", "text": "Kept text."},
                {"type": "toolCall", "id": "s2", "name": "send_to_user", "arguments": {"message": "Failed output."}}
            ]}),
            json!({"id": "r2", "role": "toolResult", "toolCallId": "s2", "toolName": "send_to_user", "isError": true}),
        ];
        // Default failed set: the errored send_to_user drops, text stays.
        assert_eq!(
            prose_view(&messages, Some("My Title"), None),
            "# My Title\n\nTEACHER [a1] First passage.\n\nTEACHER [a1] Second passage.\n\nTEACHER [a2] Kept text."
        );
        // An explicit empty failed set keeps every block.
        let none_failed: HashSet<String> = HashSet::new();
        assert_eq!(
            prose_view(&messages, None, Some(&none_failed)),
            "TEACHER [a1] First passage.\n\nTEACHER [a1] Second passage.\n\nTEACHER [a2] Kept text.\n\nTEACHER [a2] Failed output."
        );
        // Empty title -> no head (TS checks length only, no trim).
        assert_eq!(
            prose_view(&messages, Some(""), None),
            "TEACHER [a1] First passage.\n\nTEACHER [a1] Second passage.\n\nTEACHER [a2] Kept text."
        );
        // A missing message id tags as "undefined" (TS template).
        let anonymous =
            vec![json!({"role": "assistant", "content": [{"type": "text", "text": "hi"}]})];
        assert_eq!(prose_view(&anonymous, None, None), "TEACHER [undefined] hi");
    }

    // parity: contracts/graph.ts key order on the wire (nodes) and
    // graph.ts:251 (chains: createdAt before provenance).
    #[test]
    fn ledger_types_serialize_in_ts_key_order() {
        let node = node_line(
            "n_1",
            "Name",
            "Statement",
            &["a"],
            "t",
            vec![point("c", "m")],
        );
        assert_eq!(
            serde_json::to_string(&node).unwrap(),
            r#"{"id":"n_1","name":"Name","statement":"Statement","aliases":["a"],"createdAt":"t","provenance":[{"chatId":"c","messageId":"m"}]}"#
        );
        let chain = chain_line("arg_1", &["n_1"], "n_2", "t", "c");
        assert_eq!(
            serde_json::to_string(&chain).unwrap(),
            r#"{"id":"arg_1","premises":["n_1"],"conclusion":"n_2","createdAt":"t","provenance":[{"chatId":"c","messageId":""}]}"#
        );
        // Unknown keys survive, after the known fields.
        let with_extra: GraphNode = serde_json::from_str(
            r#"{"future":1,"id":"n_1","name":"N","statement":"S","aliases":[],"createdAt":"t","provenance":[]}"#,
        )
        .unwrap();
        assert_eq!(with_extra.extra.get("future"), Some(&json!(1)));
        assert_eq!(
            serde_json::to_string(&with_extra).unwrap(),
            r#"{"id":"n_1","name":"N","statement":"S","aliases":[],"createdAt":"t","provenance":[],"future":1}"#
        );
        // EmissionStats optionals are omitted, never null.
        assert_eq!(
            serde_json::to_string(&EmissionStats {
                nodes: 2,
                chains: None,
                dropped_chains: None,
                extra: Map::new(),
            })
            .unwrap(),
            r#"{"nodes":2}"#
        );
        // Minted id shape: prefix + 12 lowercase hex from 6 bytes.
        assert_eq!(
            mint_prefixed_id("n_", &[0xde, 0xad, 0xbe, 0xef, 0x00, 0x1a]),
            "n_deadbeef001a"
        );
    }

    #[test]
    fn simplify_chains_deep_chain_does_not_overflow_stack() {
        // A 10,000-link linear chain plus a second candidate for the
        // final conclusion whose redundancy can only be decided by
        // walking ancestry 9,999 deep (rule 2). The recursive walk
        // overflowed the call stack here; the explicit-stack walk
        // must complete.
        let mut lines: Vec<GraphChain> = Vec::new();
        for i in 0..10_000 {
            lines.push(chain_line(
                &format!("arg_{i}"),
                &[&format!("n_{i}")],
                &format!("n_{}", i + 1),
                "2026-01-01T00:00:00.000Z",
                "c",
            ));
        }
        // Later-created alternative derivation of n_10000 from n_5000:
        // covered by ancestry(n_9999), so it is the one dropped line.
        lines.push(chain_line(
            "arg_alt",
            &["n_5000"],
            "n_10000",
            "2026-01-02T00:00:00.000Z",
            "c",
        ));
        let (kept, dropped) = simplify_chains(&lines);
        assert_eq!(dropped, 1);
        assert_eq!(kept.len(), lines.len() - 1);
    }
}
