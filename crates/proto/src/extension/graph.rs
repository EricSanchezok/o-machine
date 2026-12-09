// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure deterministic extension dependency graph (`ExtensionDependencyGraph`) shared across `oms`
//! supervision, `om ext tree`, and install/remove/disable/upgrade/rollback guardrails.
//!
//! Resolves `[contracts].{provides, requires, optional}` strictly over versioned [`ContractId`]s
//! (never concrete package pins):
//! - Cycle detection returns the exact lexicographically deterministic cycle path.
//! - Topological boot order uses Kahn's algorithm with deterministic [`ExtensionId`] tie-breaking.
//! - Reverse-dependency queries identify enabled dependents that would lose their last provider
//!   when an extension is removed, disabled, upgraded, or rolled back.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::contract::ContractId;
use crate::id::{ExtensionId, PackageId};

/// Input descriptor for one installed or external extension participating in dependency resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionDependencyNode {
    /// Local mount identifier (`ExtensionId`).
    pub id: ExtensionId,
    /// Optional global package identifier (`Some` for supervised bundles, `None` for anonymous peers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<PackageId>,
    /// Whether this extension is enabled (external peers count as enabled).
    pub enabled: bool,
    /// Whether this extension is currently running / connected and advertising its contracts.
    pub running: bool,
    /// Versioned interface and signal contracts provided by this extension.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub provides: BTreeSet<ContractId>,
    /// Hard versioned contracts required before starting and protected against unsafe removal.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub requires: BTreeSet<ContractId>,
    /// Soft optional versioned contracts (surfaced in `ext.graph` / `om ext tree`; never block).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub optional: BTreeSet<ContractId>,
}

/// Resolved directed dependency edge (`consumer` depends on `provider` for `contract`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ExtensionDependencyEdge {
    /// Dependent extension ID.
    pub from: ExtensionId,
    /// Satisfying provider extension ID.
    pub to: ExtensionId,
    /// Required or optional contract satisfied by `to`.
    pub contract: ContractId,
    /// `true` when this edge comes from `[contracts].optional` rather than `requires`.
    #[serde(default)]
    pub optional: bool,
}

/// Serializable graph snapshot returned by Control Plane `"ext.graph"` and rendered by `om ext tree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionDependencyGraphView {
    /// All participating extension nodes sorted by `ExtensionId`.
    pub nodes: Vec<ExtensionDependencyNode>,
    /// Resolved dependency edges sorted deterministically.
    pub edges: Vec<ExtensionDependencyEdge>,
    /// Deterministic topological boot order (providers before dependents), if acyclic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boot_order: Vec<ExtensionId>,
    /// Unsatisfied hard `requires` contracts grouped by dependent `ExtensionId`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub missing_requires: BTreeMap<ExtensionId, Vec<ContractId>>,
    /// Detected cycle path (if any); normally empty on healthy hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<Vec<ExtensionId>>,
}

/// Deterministic dependency graph over installed and external extensions.
#[derive(Debug, Clone, Default)]
pub struct ExtensionDependencyGraph {
    nodes: BTreeMap<ExtensionId, ExtensionDependencyNode>,
}

impl ExtensionDependencyGraph {
    /// Builds an [`ExtensionDependencyGraph`] from `nodes` (last node wins on duplicate `id`).
    #[must_use]
    pub fn build(nodes: impl IntoIterator<Item = ExtensionDependencyNode>) -> Self {
        let mut map = BTreeMap::new();
        for node in nodes {
            map.insert(node.id.clone(), node);
        }
        Self { nodes: map }
    }

    /// Inserts or replaces a single node (used to simulate candidate installs/upgrades).
    pub fn upsert(&mut self, node: ExtensionDependencyNode) {
        self.nodes.insert(node.id.clone(), node);
    }

    /// Removes `id` from the graph (used to simulate removals).
    pub fn remove(&mut self, id: &ExtensionId) -> Option<ExtensionDependencyNode> {
        self.nodes.remove(id)
    }

    /// Returns all nodes matching `req` among enabled (or optionally running-only) peers other than
    /// `consumer`.
    #[must_use]
    pub fn matching_providers(
        &self,
        consumer: &ExtensionId,
        req: &ContractId,
        only_running: bool,
    ) -> Vec<ExtensionId> {
        self.nodes
            .values()
            .filter(|cand| {
                &cand.id != consumer
                    && cand.enabled
                    && (!only_running || cand.running)
                    && cand.provides.iter().any(|p| p.satisfies(req))
            })
            .map(|cand| cand.id.clone())
            .collect()
    }

    /// Returns all hard `requires` contracts of `id` that currently have zero satisfying providers.
    ///
    /// When `only_running` is `true`, only currently `running` providers satisfy a contract
    /// (used for boot-time `NeedsDependencies` gating). When `false`, any `enabled` installed
    /// extension counts (used for install-time static satisfaction checks).
    #[must_use]
    pub fn unsatisfied_requires(&self, id: &ExtensionId, only_running: bool) -> Vec<ContractId> {
        let Some(node) = self.nodes.get(id) else {
            return Vec::new();
        };
        node.requires
            .iter()
            .filter(|req| self.matching_providers(id, req, only_running).is_empty())
            .cloned()
            .collect()
    }

    /// Builds directed `provider -> dependent` adjacency over enabled nodes' hard `requires` edges.
    fn hard_provider_edges(&self) -> BTreeMap<ExtensionId, BTreeSet<ExtensionId>> {
        let mut adj: BTreeMap<ExtensionId, BTreeSet<ExtensionId>> = BTreeMap::new();
        for (id, node) in &self.nodes {
            if !node.enabled {
                continue;
            }
            adj.entry(id.clone()).or_default();
            for req in &node.requires {
                for provider in self.matching_providers(id, req, false) {
                    adj.entry(provider).or_default().insert(id.clone());
                }
            }
        }
        adj
    }

    /// Detects a directed cycle among enabled nodes' hard `requires` dependencies, returning the
    /// exact closed cycle path `[a, b, ..., a]` if one exists.
    #[must_use]
    pub fn detect_cycle(&self) -> Option<Vec<ExtensionId>> {
        // Build `consumer -> providers` adjacency so the reported cycle reads naturally
        // (`ext-a -> ext-b -> ext-a`).
        let mut deps: BTreeMap<ExtensionId, BTreeSet<ExtensionId>> = BTreeMap::new();
        for (id, node) in &self.nodes {
            if !node.enabled {
                continue;
            }
            let entry = deps.entry(id.clone()).or_default();
            for req in &node.requires {
                for provider in self.matching_providers(id, req, false) {
                    entry.insert(provider);
                }
            }
        }

        // 0 = unvisited, 1 = visiting (on stack), 2 = finished
        let mut color: BTreeMap<ExtensionId, u8> = BTreeMap::new();
        let mut stack: Vec<ExtensionId> = Vec::new();

        for start in deps.keys() {
            if color.get(start).copied().unwrap_or(0) != 0 {
                continue;
            }
            if let Some(cycle) = dfs_cycle(start, &deps, &mut color, &mut stack) {
                return Some(cycle);
            }
        }
        None
    }

    /// Computes a deterministic topological boot order (`providers` before `dependents`) over all
    /// enabled nodes using Kahn's algorithm. Returns `Err(cycle_path)` when a cycle exists.
    pub fn topological_order(&self) -> Result<Vec<ExtensionId>, Vec<ExtensionId>> {
        if let Some(cycle) = self.detect_cycle() {
            return Err(cycle);
        }
        let adj = self.hard_provider_edges();
        let mut indegree: BTreeMap<ExtensionId, usize> =
            adj.keys().map(|id| (id.clone(), 0)).collect();
        for dependents in adj.values() {
            for dep in dependents {
                if let Some(deg) = indegree.get_mut(dep) {
                    *deg += 1;
                }
            }
        }

        let mut ready: BTreeSet<ExtensionId> = indegree
            .iter()
            .filter_map(|(id, deg)| (*deg == 0).then_some(id.clone()))
            .collect();
        let mut order = Vec::with_capacity(indegree.len());
        while let Some(next) = ready.pop_first() {
            order.push(next.clone());
            if let Some(dependents) = adj.get(&next) {
                for dep in dependents {
                    if let Some(deg) = indegree.get_mut(dep) {
                        *deg = deg.saturating_sub(1);
                        if *deg == 0 {
                            ready.insert(dep.clone());
                        }
                    }
                }
            }
        }
        Ok(order)
    }

    /// Computes enabled reverse dependents that would have unsatisfied `requires` contracts if `id`
    /// were removed or disabled (accounting for any remaining alternative enabled providers).
    #[must_use]
    pub fn reverse_dependents_if_removed(
        &self,
        id: &ExtensionId,
    ) -> Vec<(ExtensionId, Vec<ContractId>)> {
        let empty = BTreeSet::new();
        self.reverse_dependents_if_provides_changed(id, &empty)
    }

    /// Computes enabled reverse dependents that would become unsatisfied if `id`'s `provides` set
    /// were replaced with `next_provides` (used for breaking upgrades and rollbacks).
    #[must_use]
    pub fn reverse_dependents_if_provides_changed(
        &self,
        id: &ExtensionId,
        next_provides: &BTreeSet<ContractId>,
    ) -> Vec<(ExtensionId, Vec<ContractId>)> {
        let Some(current) = self.nodes.get(id) else {
            return Vec::new();
        };
        if !current.enabled || current.provides.is_empty() {
            return Vec::new();
        }

        let mut broken = Vec::new();
        for (dep_id, dep) in &self.nodes {
            if dep_id == id || !dep.enabled {
                continue;
            }
            let mut lost = Vec::new();
            for req in &dep.requires {
                let was_provided_by_target = current.provides.iter().any(|p| p.satisfies(req));
                if !was_provided_by_target {
                    continue;
                }
                let still_provided_by_target = next_provides.iter().any(|p| p.satisfies(req));
                if still_provided_by_target {
                    continue;
                }
                let has_alternative = self.nodes.values().any(|other| {
                    &other.id != id
                        && &other.id != dep_id
                        && other.enabled
                        && other.provides.iter().any(|p| p.satisfies(req))
                });
                if !has_alternative {
                    lost.push(req.clone());
                }
            }
            if !lost.is_empty() {
                broken.push((dep_id.clone(), lost));
            }
        }
        broken
    }

    /// Materializes a complete serializable [`ExtensionDependencyGraphView`] for `"ext.graph"`
    /// and `om ext tree`.
    #[must_use]
    pub fn to_view(&self) -> ExtensionDependencyGraphView {
        let mut edges = Vec::new();
        let mut missing_requires = BTreeMap::new();
        for (id, node) in &self.nodes {
            for req in &node.requires {
                let providers = self.matching_providers(id, req, false);
                if providers.is_empty() {
                    missing_requires
                        .entry(id.clone())
                        .or_insert_with(Vec::new)
                        .push(req.clone());
                } else {
                    for provider in providers {
                        edges.push(ExtensionDependencyEdge {
                            from: id.clone(),
                            to: provider,
                            contract: req.clone(),
                            optional: false,
                        });
                    }
                }
            }
            for opt in &node.optional {
                for provider in self.matching_providers(id, opt, false) {
                    edges.push(ExtensionDependencyEdge {
                        from: id.clone(),
                        to: provider,
                        contract: opt.clone(),
                        optional: true,
                    });
                }
            }
        }
        edges.sort();
        let (boot_order, cycle) = match self.topological_order() {
            Ok(order) => (order, None),
            Err(path) => (Vec::new(), Some(path)),
        };
        ExtensionDependencyGraphView {
            nodes: self.nodes.values().cloned().collect(),
            edges,
            boot_order,
            missing_requires,
            cycle,
        }
    }
}

fn dfs_cycle(
    node: &ExtensionId,
    deps: &BTreeMap<ExtensionId, BTreeSet<ExtensionId>>,
    color: &mut BTreeMap<ExtensionId, u8>,
    stack: &mut Vec<ExtensionId>,
) -> Option<Vec<ExtensionId>> {
    color.insert(node.clone(), 1);
    stack.push(node.clone());
    if let Some(neighbors) = deps.get(node) {
        for next in neighbors {
            match color.get(next).copied().unwrap_or(0) {
                0 => {
                    if let Some(cycle) = dfs_cycle(next, deps, color, stack) {
                        return Some(cycle);
                    }
                }
                1 => {
                    if let Some(pos) = stack.iter().position(|id| id == next) {
                        let mut path = stack[pos..].to_vec();
                        path.push(next.clone());
                        return Some(path);
                    }
                }
                _ => {}
            }
        }
    }
    stack.pop();
    color.insert(node.clone(), 2);
    None
}
