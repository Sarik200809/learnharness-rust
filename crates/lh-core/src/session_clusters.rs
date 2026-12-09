//! Birth-session clustering: a proposition's cluster is the session that
//! created it, derived deterministically from provenance on every read.
//!
//! TS: `src/core/session-clusters.ts` (100% of the module: `birthSessionOf`,
//! `birthSessionPartition`, `impClusterKey`, `attachImpToCommunities`).
//! Spec 04 (knowledge graph) and PORT-PLAN "Layout design" (settle is
//! off-mode only; communities feed the layout's cluster centroid pull).
//!
//! Determinism discipline (PORT-PLAN layout section): hash maps are
//! lookup-only. Where TS iterates a `Map` in insertion order and that
//! order could matter, the Rust port keeps an insertion-ordered `Vec`
//! (`imp_cluster_key`'s counts) or sorts the result.
//!
//! Deviation note on [`BirthSessionCluster::id`]: the TS type is
//! `id: string` because `birthSessionPartition` never emits the
//! no-provenance group (such nodes are simply unclustered). The Rust
//! field is `Option<String>` so a caller-constructed null-birth group is
//! representable; the partition itself only ever produces `Some(..)` —
//! see [`birth_session_partition`].

use std::collections::{HashMap, HashSet};

use crate::graph::{GraphChain, GraphNode};

/// One birth-session cluster: the birth session's id (`None` only for a
/// caller-constructed null-birth group — the partition never emits one)
/// plus the member node ids born in it, sorted. TS:
/// `BirthSessionCluster` (`session-clusters.ts:41-46`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BirthSessionCluster {
    /// The birth session's id — a chatId or a notes source id (`src_…`).
    pub id: Option<String>,
    /// Node ids born in this session, sorted (UTF-16 code-unit order in
    /// JS; ids are ASCII, where Rust byte order agrees).
    pub members: Vec<String>,
}

/// A node's birth session: its first surviving provenance point's
/// chatId; `None` when the node carries no provenance at all (legacy
/// data). TS: `birthSessionOf` (`session-clusters.ts:50-52`):
/// `node.provenance[0]?.chatId ?? null`.
pub fn birth_session_of(node: &GraphNode) -> Option<String> {
    node.provenance.first().map(|pt| pt.chat_id.clone())
}

/// The birth-session partition over the given node lines: dedupes by id
/// (first line defines — the `getGraph` rule; note the id is claimed
/// BEFORE the null-birth skip, so a provenance-less first line still
/// blocks later lines for that id), groups by birth session, and
/// returns the groups size-desc with members sorted (ties break by
/// session id ascending, per the TS comparator
/// `b.members.length - a.members.length || (a.id < b.id ? -1 : 1)`).
/// A node with no provenance is left unclustered. TS:
/// `birthSessionPartition` (`session-clusters.ts:61-76`).
pub fn birth_session_partition(nodes: &[GraphNode]) -> Vec<BirthSessionCluster> {
    let mut members: HashMap<String, Vec<String>> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    for node in nodes {
        if !seen.insert(node.id.clone()) {
            continue;
        }
        let Some(birth) = birth_session_of(node) else {
            continue;
        };
        members.entry(birth).or_default().push(node.id.clone());
    }
    let mut clusters: Vec<BirthSessionCluster> = members
        .into_iter()
        .map(|(id, mut list)| {
            list.sort();
            BirthSessionCluster {
                id: Some(id),
                members: list,
            }
        })
        .collect();
    // TS comparator verbatim: size desc, then `a.id < b.id ? -1 : 1` —
    // note it never returns 0, which is unobservable here because the
    // partition's ids are unique. `None` ids never occur in the
    // partition; they order before `Some` by `Option`'s `Ord`.
    clusters.sort_by(|a, b| {
        b.members
            .len()
            .cmp(&a.members.len())
            .then_with(|| match (&a.id, &b.id) {
                (Some(x), Some(y)) => {
                    if x < y {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    }
                }
                _ => a.id.cmp(&b.id),
            })
    });
    clusters
}

/// `imp_cluster_key` over an explicit birth lookup. The counts keep JS
/// `Map` insertion order (first premise occurrence of each birth), which
/// is the order the TS winner scan walks; the result itself is
/// order-independent except for the final alphabetical fallback, which
/// sorts. TS: `impClusterKey` (`session-clusters.ts:85-104`).
fn imp_cluster_key_with(
    chain: &GraphChain,
    birth_of: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for premise in &chain.premises {
        if let Some(birth) = birth_of(premise) {
            match counts.iter_mut().find(|(key, _)| *key == birth) {
                Some((_, n)) => *n += 1,
                None => counts.push((birth, 1)),
            }
        }
    }
    let own = chain.provenance.first().map(|pt| pt.chat_id.clone());
    if counts.is_empty() {
        return own;
    }
    let max = counts.iter().map(|(_, n)| *n).max().unwrap_or(0);
    let mut winners: Vec<String> = counts
        .iter()
        .filter(|(_, n)| *n == max)
        .map(|(key, _)| key.clone())
        .collect();
    if winners.len() == 1 {
        return winners.pop();
    }
    // Tie → the chain's own birth, unconditionally (even when it is not
    // itself a winner); if even that is missing, the alphabetically
    // first winner (last-resort determinism).
    match own {
        Some(own) => Some(own),
        None => {
            winners.sort();
            winners.into_iter().next()
        }
    }
}

/// The cluster key a derived implication node takes: MAJORITY among its
/// premises' birth sessions (per premise occurrence, missing premises
/// and null births skipped), ties to the chain's own birth (its
/// provenance's first point). `nodes_by_id` maps premise id → node;
/// a premise absent from the map counts as no birth info. TS:
/// `impClusterKey` (`session-clusters.ts:85-104`).
pub fn imp_cluster_key(
    chain: &GraphChain,
    nodes_by_id: &HashMap<String, GraphNode>,
) -> Option<String> {
    imp_cluster_key_with(chain, |id| nodes_by_id.get(id).and_then(birth_session_of))
}

/// Attach derived imp nodes to communities IN PLACE: only multi-premise
/// (≥ 2 premises) fully-live chains mint imp nodes (all endpoints in
/// `nodes` — the conclusion and every premise); the imp id joins its
/// [`imp_cluster_key`] community only when that community is present in
/// the list. Every community's members are re-sorted afterwards, even
/// untouched ones. TS: `attachImpToCommunities`
/// (`session-clusters.ts:114-130`). Mirrors the TS map construction:
/// duplicate ids in `nodes` resolve last-wins for the birth lookup.
pub fn attach_imp_to_communities(
    communities: &mut [BirthSessionCluster],
    nodes: &[GraphNode],
    chains: &[GraphChain],
) {
    let mut node_by_id: HashMap<&str, &GraphNode> = HashMap::new();
    for node in nodes {
        node_by_id.insert(node.id.as_str(), node);
    }
    let live: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    for chain in chains {
        if chain.premises.len() < 2 {
            continue;
        }
        if !live.contains(chain.conclusion.as_str())
            || !chain.premises.iter().all(|p| live.contains(p.as_str()))
        {
            continue;
        }
        let key = imp_cluster_key_with(chain, |id| {
            node_by_id.get(id).and_then(|n| birth_session_of(n))
        });
        let Some(key) = key else { continue };
        if let Some(community) = communities
            .iter_mut()
            .find(|c| c.id.as_deref() == Some(key.as_str()))
        {
            community.members.push(chain.id.clone());
        }
    }
    for community in communities.iter_mut() {
        community.members.sort();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::*;
    use crate::graph::{GraphChain, GraphNode, ProvenancePoint};

    fn pt(chat_id: &str) -> ProvenancePoint {
        ProvenancePoint {
            chat_id: chat_id.to_string(),
            message_id: "m1".to_string(),
            extra: Map::new(),
        }
    }

    fn node(id: &str, provenance: &[&str]) -> GraphNode {
        GraphNode {
            id: id.to_string(),
            name: id.to_string(),
            statement: format!("{id} statement"),
            aliases: Vec::new(),
            created_at: "2026-09-23T00:00:00.000Z".to_string(),
            provenance: provenance.iter().map(|c| pt(c)).collect(),
            extra: Map::new(),
        }
    }

    fn chain(id: &str, premises: &[&str], conclusion: &str, provenance: &[&str]) -> GraphChain {
        GraphChain {
            id: id.to_string(),
            premises: premises.iter().map(|s| s.to_string()).collect(),
            conclusion: conclusion.to_string(),
            created_at: "2026-09-30T00:00:00.000Z".to_string(),
            provenance: provenance.iter().map(|c| pt(c)).collect(),
            extra: Map::new(),
        }
    }

    fn cluster(id: &str, members: &[&str]) -> BirthSessionCluster {
        BirthSessionCluster {
            id: Some(id.to_string()),
            members: members.iter().map(|s| s.to_string()).collect(),
        }
    }

    // parity: learnharness/tests/session-clusters.test.ts:75-87 — spec 04
    #[test]
    fn partition_groups_dedupes_and_sorts() {
        let nodes = vec![
            node("a", &["chat1"]),
            node("b", &["chat1"]),
            node("c", &["chat2"]),
            node("a", &["chat2"]), // link-append line for "a": ignored (first defines)
            node("d", &["chat1"]),
        ];
        assert_eq!(
            birth_session_partition(&nodes),
            vec![cluster("chat1", &["a", "b", "d"]), cluster("chat2", &["c"]),]
        );
    }

    // parity: learnharness/tests/session-clusters.test.ts:89-99 — spec 04
    #[test]
    fn shared_node_belongs_to_birth_session_only() {
        let nodes = vec![
            node("born-1", &["chat1"]),
            node("born-1", &["chat2"]), // chat2 re-encountered it
            node("born-2", &["chat2"]),
        ];
        assert_eq!(
            birth_session_partition(&nodes),
            vec![cluster("chat1", &["born-1"]), cluster("chat2", &["born-2"]),],
            "chat2 holds only what it BIRTHED — sizes tie (1/1), id order breaks it"
        );
    }

    // parity: learnharness/tests/session-clusters.test.ts:101-110 — spec 04
    #[test]
    fn deletion_reattribution_and_naked_nodes() {
        // What delete-nodes leaves behind: the birth session's points are
        // stripped from surviving lines — the merged provenance walks forward.
        let reattributed = node("survivor", &["chat2", "chat3"]);
        assert_eq!(birth_session_of(&reattributed).as_deref(), Some("chat2"));
        let naked = node("naked", &[]);
        assert_eq!(birth_session_of(&naked), None);
        let partition = birth_session_partition(&[reattributed, naked]);
        assert_eq!(
            partition,
            vec![cluster("chat2", &["survivor"])],
            "the naked node joins nothing"
        );
    }

    fn nodes_by_id(nodes: &[GraphNode]) -> HashMap<String, GraphNode> {
        nodes.iter().map(|n| (n.id.clone(), n.clone())).collect()
    }

    // parity: learnharness/tests/session-clusters.test.ts:261-264 — spec 04
    #[test]
    fn imp_key_unanimous_premises() {
        let nodes = vec![
            node("p1", &["chatA"]),
            node("p2", &["chatA"]),
            node("p3", &["chatA"]),
        ];
        let key = imp_cluster_key(
            &chain("arg_t", &["p1", "p2", "p3"], "c", &[]),
            &nodes_by_id(&nodes),
        );
        assert_eq!(key.as_deref(), Some("chatA"));
    }

    // parity: learnharness/tests/session-clusters.test.ts:266-270 — spec 04
    #[test]
    fn imp_key_cross_session_majority_wins() {
        let nodes = vec![
            node("p1", &["chatA"]),
            node("p2", &["chatA"]),
            node("p3", &["chatB"]),
        ];
        let key = imp_cluster_key(
            &chain("arg_t", &["p1", "p2", "p3"], "c", &[]),
            &nodes_by_id(&nodes),
        );
        assert_eq!(key.as_deref(), Some("chatA"));
    }

    // parity: learnharness/tests/session-clusters.test.ts:272-276 — spec 04
    #[test]
    fn imp_key_tie_goes_to_chain_own_birth() {
        let nodes = vec![
            node("p1", &["chatA"]),
            node("p2", &["chatB"]),
            node("c", &["chatC"]),
        ];
        let key = imp_cluster_key(
            &chain("arg_t", &["p1", "p2"], "c", &["chatT"]),
            &nodes_by_id(&nodes),
        );
        assert_eq!(
            key.as_deref(),
            Some("chatT"),
            "the chain's first provenance point breaks the tie, not the conclusion's"
        );
    }

    // parity: learnharness/tests/session-clusters.test.ts:278-280 — spec 04
    #[test]
    fn imp_key_no_birth_info_is_null() {
        let nodes = vec![node("p1", &[]), node("p2", &[])];
        let key = imp_cluster_key(
            &chain("arg_t", &["p1", "p2"], "c", &[]),
            &nodes_by_id(&nodes),
        );
        assert_eq!(key, None);
    }

    // parity: learnharness/src/core/session-clusters.ts:101-103 — spec 04
    // (the TS test suite does not pin this leg; the source does)
    #[test]
    fn imp_key_tie_without_own_birth_takes_alphabetically_first_winner() {
        let nodes = vec![node("p1", &["chatB"]), node("p2", &["chatA"])];
        let key = imp_cluster_key(
            &chain("arg_t", &["p1", "p2"], "c", &[]),
            &nodes_by_id(&nodes),
        );
        assert_eq!(key.as_deref(), Some("chatA"));
    }

    // parity: learnharness/src/core/session-clusters.ts:90-92 — spec 04
    #[test]
    fn imp_key_counts_duplicate_premise_occurrences_and_skips_missing() {
        // p1 twice + p2 once: occurrence counting makes chatA the
        // majority; a premise absent from the map is skipped like a null.
        let nodes = vec![node("p1", &["chatA"]), node("p2", &["chatB"])];
        let key = imp_cluster_key(
            &chain("arg_t", &["p1", "p1", "p2", "ghost"], "c", &[]),
            &nodes_by_id(&nodes),
        );
        assert_eq!(key.as_deref(), Some("chatA"));
    }

    // parity: learnharness/tests/session-clusters.test.ts:284-291 — spec 04
    #[test]
    fn attach_multi_premise_live_chain_joins_home_community() {
        let props = vec![
            node("p1", &["chatA"]),
            node("p2", &["chatA"]),
            node("p3", &["chatA"]),
        ];
        let mut communities = birth_session_partition(&props);
        attach_imp_to_communities(
            &mut communities,
            &props,
            &[chain("arg_t", &["p1", "p2"], "p3", &["chatA"])],
        );
        assert_eq!(
            communities[0].members,
            vec![
                "arg_t".to_string(),
                "p1".to_string(),
                "p2".to_string(),
                "p3".to_string()
            ]
        );
    }

    // parity: learnharness/tests/session-clusters.test.ts:293-300 — spec 04
    #[test]
    fn attach_single_premise_chain_attaches_nothing() {
        let props = vec![node("p1", &["chatA"]), node("p2", &["chatA"])];
        let mut communities = birth_session_partition(&props);
        attach_imp_to_communities(
            &mut communities,
            &props,
            &[chain("arg_t", &["p1"], "p2", &["chatA"])],
        );
        assert_eq!(
            communities[0].members,
            vec!["p1".to_string(), "p2".to_string()]
        );
    }

    // parity: learnharness/tests/session-clusters.test.ts:302-321 — spec 04
    #[test]
    fn attach_dangling_and_absent_home_stay_unattached() {
        let props = vec![
            node("p1", &["chatA"]),
            node("p1b", &["chatA"]),
            node("p1c", &["chatA"]),
        ];
        let mut elsewhere = vec![cluster("chatB", &["q1"])];
        attach_imp_to_communities(
            &mut elsewhere,
            &props,
            &[
                // dangling conclusion — no imp node is minted, nothing to attach
                chain("arg_gone", &["p1", "p1b"], "ghost", &["chatA"]),
                // fully live, but its home community (chatA) is not in the
                // list — the post-hull-filter case: stays unclustered
                chain("arg_home", &["p1", "p1b"], "p1c", &["chatA"]),
            ],
        );
        assert_eq!(elsewhere[0].members, vec!["q1".to_string()]);
    }
}
