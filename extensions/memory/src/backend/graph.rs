// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compact in-memory associative memory graph implementing dual-seeded, hub-damped spreading
//! activation with hard bank-ACL pruning at every hop.
//!
//! Source: Spreading activation decay & 4-edge associative traversal derived from Vectorize
//! Hindsight (MIT, `arXiv:2512.12818`) and Zep/Graphiti (Apache-2.0, `arXiv:2501.13956`), adapted
//! with inverse-square-root hub damping (`act * weight * kind_decay / deg^0.5`) and per-hop bank
//! boundary pruning so cross-bank graph leakage is structurally impossible.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::backend::is_hub_entity;
use crate::backend::tokenize::normalize_alias;
use crate::contract::EdgeKind;

/// Default spreading activation depth (`2` hops balances multi-hop discovery and precision).
pub const DEFAULT_SPREAD_HOPS: usize = 2;
const MAX_ENTITY_SEEDS_PER_MATCH: usize = 32;
const MAX_ENTITY_SEEDS_TOTAL: usize = 64;
/// Upper saturation bound on accumulated spreading activation per node.
pub const MAX_GRAPH_ACTIVATION: f32 = 2.0;

#[derive(Debug, Clone)]
struct AdjNeighbor {
    target_id: String,
    edge_kind: EdgeKind,
    weight: f32,
}

/// Pure safe-Rust adjacency list and alias lookup index for `<1 ms` spreading activation.
#[derive(Debug, Default)]
pub struct GraphCache {
    /// Active memory ID -> bank path (historical/forgotten memories are omitted).
    active_bank: HashMap<String, String>,
    /// Undirected/bidirectional traversal neighbors per memory ID.
    adj: HashMap<String, Vec<AdjNeighbor>>,
    /// Normalized entity alias -> canonical entity ID.
    alias_to_entity: HashMap<String, String>,
    /// Canonical entity ID -> set of active memory IDs linked to that entity.
    entity_to_memories: HashMap<String, BTreeSet<String>>,
    /// Active memory ID -> linked entity IDs (for clean eviction on forget).
    memory_to_entities: HashMap<String, BTreeSet<String>>,
}

impl GraphCache {
    /// Constructs an empty [`GraphCache`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all cached graph topology.
    pub fn clear(&mut self) {
        self.active_bank.clear();
        self.adj.clear();
        self.alias_to_entity.clear();
        self.entity_to_memories.clear();
        self.memory_to_entities.clear();
    }

    /// Registers an active memory node in `bank`.
    pub fn register_memory(&mut self, memory_id: String, bank: String) {
        self.active_bank.insert(memory_id, bank);
    }

    /// Registers an entity alias and links `entity_id` to `memory_id`.
    pub fn link_entity(&mut self, memory_id: &str, entity_id: &str, aliases: &[String]) {
        for raw in aliases {
            let norm = normalize_alias(raw);
            if !norm.is_empty() {
                self.alias_to_entity.insert(norm, entity_id.to_owned());
            }
        }
        self.entity_to_memories
            .entry(entity_id.to_owned())
            .or_default()
            .insert(memory_id.to_owned());
        self.memory_to_entities
            .entry(memory_id.to_owned())
            .or_default()
            .insert(entity_id.to_owned());
    }

    /// Inserts a graph edge into the bidirectional traversal index (`Supersedes` edges are stored
    /// in SQLite for auditability but excluded from active spreading activation).
    pub fn add_edge(&mut self, src_id: &str, dst_id: &str, edge_kind: EdgeKind, weight: f32) {
        if src_id == dst_id || edge_kind == EdgeKind::Supersedes {
            return;
        }
        let clamped_weight = weight.clamp(0.05, 1.0);
        push_neighbor(
            self.adj.entry(src_id.to_owned()).or_default(),
            dst_id,
            edge_kind,
            clamped_weight,
        );
        push_neighbor(
            self.adj.entry(dst_id.to_owned()).or_default(),
            src_id,
            edge_kind,
            clamped_weight,
        );
    }

    /// Removes all cached edges matching `edge_kind` (used when clearing stale `Semantic` bridges
    /// across an embedding model upgrade).
    pub fn remove_edges_of_kind(&mut self, edge_kind: EdgeKind) {
        for neighbors in self.adj.values_mut() {
            neighbors.retain(|e| e.edge_kind != edge_kind);
        }
        self.adj.retain(|_, neighbors| !neighbors.is_empty());
    }

    /// Rebinds all cached aliases and memory memberships from `duplicate_id` into `canonical_id`
    /// after reversible entity alias consolidation in SQLite, also registering `extra_aliases`
    /// loaded from SQLite (covering aliases belonging to previously historical-only entities).
    pub fn merge_entity(
        &mut self,
        canonical_id: &str,
        duplicate_id: &str,
        extra_aliases: &[String],
    ) {
        if canonical_id == duplicate_id {
            return;
        }
        for target in self.alias_to_entity.values_mut() {
            if target == duplicate_id {
                canonical_id.clone_into(target);
            }
        }
        for raw in extra_aliases {
            let norm = normalize_alias(raw);
            if !norm.is_empty() {
                self.alias_to_entity.insert(norm, canonical_id.to_owned());
            }
        }
        if let Some(moved_mems) = self.entity_to_memories.remove(duplicate_id) {
            let dest = self
                .entity_to_memories
                .entry(canonical_id.to_owned())
                .or_default();
            for mem_id in moved_mems {
                dest.insert(mem_id.clone());
                if let Some(ents) = self.memory_to_entities.get_mut(&mem_id) {
                    ents.remove(duplicate_id);
                    ents.insert(canonical_id.to_owned());
                }
            }
        }
    }

    /// Evicts a forgotten or superseded memory from active traversal and entity indices, pruning
    /// orphaned adjacency lists and entities that no longer reference any active memory.
    pub fn evict_memory(&mut self, memory_id: &str) {
        self.active_bank.remove(memory_id);
        if let Some(neighbors) = self.adj.remove(memory_id) {
            for nbr in neighbors {
                let mut became_empty = false;
                if let Some(back) = self.adj.get_mut(&nbr.target_id) {
                    back.retain(|e| e.target_id != memory_id);
                    became_empty = back.is_empty();
                }
                if became_empty {
                    self.adj.remove(&nbr.target_id);
                }
            }
        }
        if let Some(entities) = self.memory_to_entities.remove(memory_id) {
            let mut orphaned_entities = HashSet::new();
            for ent in entities {
                let mut became_empty = false;
                if let Some(mems) = self.entity_to_memories.get_mut(&ent) {
                    mems.remove(memory_id);
                    became_empty = mems.is_empty();
                }
                if became_empty {
                    self.entity_to_memories.remove(&ent);
                    orphaned_entities.insert(ent);
                }
            }
            if !orphaned_entities.is_empty() {
                self.alias_to_entity
                    .retain(|_, entity_id| !orphaned_entities.contains(entity_id));
            }
        }
    }

    /// Returns `true` when `query_text` matches at least one known normalized entity alias.
    #[must_use]
    pub fn matches_any_entity(&self, query_text: &str) -> bool {
        !self.find_matched_entities(query_text).is_empty()
    }

    /// Returns canonical entity IDs whose normalized alias appears in `query_text` (case-insensitive
    /// substring match for CJK/multi-word aliases and word-bounded match for short ASCII aliases).
    #[must_use]
    pub fn find_matched_entities(&self, query_text: &str) -> BTreeSet<String> {
        let norm_query = normalize_alias(query_text);
        if norm_query.is_empty() {
            return BTreeSet::new();
        }
        let mut matched = BTreeSet::new();
        for (alias, entity_id) in &self.alias_to_entity {
            if alias_matches_query(&norm_query, alias) {
                matched.insert(entity_id.clone());
            }
        }
        matched
    }

    /// Collects IDF-weighted, hub-pruned entity-matched seed memories strictly inside banks
    /// satisfying `bank_filter`.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn entity_seed_memories<F>(&self, query_text: &str, bank_filter: &F) -> Vec<(String, f32)>
    where
        F: Fn(&str) -> bool,
    {
        let entities = self.find_matched_entities(query_text);
        let total_active = self.active_bank.len();
        let mut seeds: HashMap<String, f32> = HashMap::new();
        for entity_id in entities {
            let Some(mem_ids) = self.entity_to_memories.get(&entity_id) else {
                continue;
            };
            if is_hub_entity(mem_ids.len(), total_active) {
                continue;
            }
            let idf = if total_active <= 1 {
                1.0_f32
            } else {
                let denom = (total_active as f32 + 1.0).ln();
                let ratio = (total_active as f32 + 1.0) / (mem_ids.len() as f32 + 1.0);
                (ratio.ln() / denom).clamp(0.35, 1.0)
            };
            for mem_id in mem_ids
                .iter()
                .filter(|id| {
                    self.active_bank
                        .get(*id)
                        .is_some_and(|bank| bank_filter(bank))
                })
                .take(MAX_ENTITY_SEEDS_PER_MATCH)
            {
                let entry = seeds.entry(mem_id.clone()).or_insert(0.0);
                *entry = (*entry + idf).min(MAX_GRAPH_ACTIVATION);
            }
        }
        let mut ranked: Vec<(String, f32)> = seeds.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(MAX_ENTITY_SEEDS_TOTAL);
        ranked
    }

    /// Executes dual-seeded, hub-damped spreading activation over allowed active memories.
    ///
    /// Returns `(memory_id, activation, propagated)` tuples where `propagated` is `true` iff the
    /// node received activation across at least one graph edge (distinguishing multi-hop graph
    /// support from isolated seed self-weight).
    ///
    /// At each hop, activation transfers along edges via:
    /// `delta = frontier_act * edge.weight * edge_kind_decay(edge.edge_kind) / sqrt(degree)`
    /// while skipping any destination node outside `bank_filter`.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn spread_activation<F>(
        &self,
        seeds: &[(String, f32)],
        bank_filter: F,
        max_hops: usize,
        top_k: usize,
    ) -> Vec<(String, f32, bool)>
    where
        F: Fn(&str) -> bool,
    {
        if seeds.is_empty() || top_k == 0 {
            return Vec::new();
        }

        let mut scores: HashMap<String, f32> = HashMap::new();
        // Track `(activation, single_seed_origin)` per frontier node so a single seed cannot
        // echo back onto itself over a 2-hop undirected edge (`seed -> neighbor -> seed`), while
        // genuine cross-seed corroboration (`seed_a -> ... -> seed_b`) still propagates cleanly.
        let mut frontier: HashMap<String, (f32, Option<String>)> = HashMap::new();
        let mut propagated: HashSet<String> = HashSet::new();

        for (mem_id, weight) in seeds {
            if *weight <= 0.0 {
                continue;
            }
            if !self
                .active_bank
                .get(mem_id)
                .is_some_and(|bank| bank_filter(bank))
            {
                continue;
            }
            let clamped = weight.min(MAX_GRAPH_ACTIVATION);
            frontier
                .entry(mem_id.clone())
                .and_modify(|(cur, _)| *cur = cur.max(clamped))
                .or_insert((clamped, Some(mem_id.clone())));
            let total = scores.entry(mem_id.clone()).or_insert(0.0);
            *total = total.max(clamped).min(MAX_GRAPH_ACTIVATION);
        }

        for _hop in 0..max_hops {
            let mut next_frontier: HashMap<String, (f32, Option<String>)> = HashMap::new();
            for (node_id, (act, origin)) in &frontier {
                let Some(neighbors) = self.adj.get(node_id) else {
                    continue;
                };
                let allowed_degree = neighbors
                    .iter()
                    .filter(|n| {
                        self.active_bank
                            .get(&n.target_id)
                            .is_some_and(|bank| bank_filter(bank))
                    })
                    .count();
                if allowed_degree == 0 {
                    continue;
                }
                let hub_damp = (allowed_degree as f32).sqrt();
                for nbr in neighbors {
                    if origin.as_deref() == Some(nbr.target_id.as_str()) {
                        continue;
                    }
                    if !self
                        .active_bank
                        .get(&nbr.target_id)
                        .is_some_and(|bank| bank_filter(bank))
                    {
                        continue;
                    }
                    let delta = *act * nbr.weight * edge_kind_decay(nbr.edge_kind) / hub_damp;
                    if delta < 0.02 {
                        continue;
                    }
                    propagated.insert(nbr.target_id.clone());
                    let total = scores.entry(nbr.target_id.clone()).or_insert(0.0);
                    *total = (*total + delta).min(MAX_GRAPH_ACTIVATION);
                    next_frontier
                        .entry(nbr.target_id.clone())
                        .and_modify(|(nf_act, nf_origin)| {
                            *nf_act = nf_act.max(delta);
                            if nf_origin != origin {
                                *nf_origin = None;
                            }
                        })
                        .or_insert_with(|| (delta, origin.clone()));
                }
            }
            if next_frontier.is_empty() {
                break;
            }
            frontier = next_frontier;
        }

        let mut ranked: Vec<(String, f32, bool)> = scores
            .into_iter()
            .map(|(id, score)| {
                let was_prop = propagated.contains(&id);
                (id, score, was_prop)
            })
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(top_k);
        ranked
    }
}

const fn edge_kind_decay(kind: EdgeKind) -> f32 {
    match kind {
        EdgeKind::Causal => 0.85,
        EdgeKind::Derived => 0.80,
        EdgeKind::Entity => 0.75,
        EdgeKind::Semantic => 0.65,
        EdgeKind::Temporal => 0.50,
        EdgeKind::Supersedes => 0.0,
    }
}

fn push_neighbor(list: &mut Vec<AdjNeighbor>, target_id: &str, edge_kind: EdgeKind, weight: f32) {
    if let Some(existing) = list
        .iter_mut()
        .find(|e| e.target_id == target_id && e.edge_kind == edge_kind)
    {
        existing.weight = existing.weight.max(weight);
    } else {
        list.push(AdjNeighbor {
            target_id: target_id.to_owned(),
            edge_kind,
            weight,
        });
    }
}

fn alias_matches_query(norm_query: &str, alias: &str) -> bool {
    if alias.is_empty() {
        return false;
    }
    if alias.is_ascii() && alias.len() <= 3 {
        // Short ASCII aliases require token boundaries to avoid false hits like "ai" in "said".
        norm_query
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            .any(|word| word == alias)
    } else {
        norm_query.contains(alias)
    }
}
