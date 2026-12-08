// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure safe-Rust in-memory cache of active L2-normalized `f32` embeddings for sub-2 ms cosine
//! similarity scanning, write-time near-duplicate detection, and automatic same-bank `semantic`
//! edge discovery.

use std::collections::HashMap;

use crate::embed::{dot_product, l2_normalize};

#[derive(Debug, Clone)]
struct VectorEntry {
    memory_id: String,
    bank: String,
    unit_vec: Vec<f32>,
}

/// Compact contiguous vector cache holding active (`valid_to_ms IS NULL`) normalized embeddings.
#[derive(Debug, Default)]
pub struct VectorCache {
    dim: usize,
    entries: Vec<VectorEntry>,
    index_by_id: HashMap<String, usize>,
}

impl VectorCache {
    /// Constructs an empty [`VectorCache`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of active vectors currently indexed.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when zero vectors are cached.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the active embedding dimensionality (`0` if empty).
    #[inline]
    #[must_use]
    pub const fn dim(&self) -> usize {
        self.dim
    }

    /// Clears all entries and resets dimensionality.
    pub fn clear(&mut self) {
        self.dim = 0;
        self.entries.clear();
        self.index_by_id.clear();
    }

    /// Inserts or replaces an active memory's normalized vector. Returns `false` if the vector is
    /// invalid (zero norm / non-finite) or mismatches an established non-zero dimensionality.
    pub fn upsert(&mut self, memory_id: String, bank: String, mut raw_vec: Vec<f32>) -> bool {
        if !l2_normalize(&mut raw_vec) {
            return false;
        }
        if self.dim == 0 {
            self.dim = raw_vec.len();
        } else if raw_vec.len() != self.dim {
            return false;
        }

        if let Some(&idx) = self.index_by_id.get(&memory_id) {
            self.entries[idx].bank = bank;
            self.entries[idx].unit_vec = raw_vec;
        } else {
            let idx = self.entries.len();
            self.index_by_id.insert(memory_id.clone(), idx);
            self.entries.push(VectorEntry {
                memory_id,
                bank,
                unit_vec: raw_vec,
            });
        }
        true
    }

    /// Removes `memory_id` in `O(1)` using swap-remove (used on bi-temporal `forget` / supersession).
    pub fn remove(&mut self, memory_id: &str) -> bool {
        let Some(idx) = self.index_by_id.remove(memory_id) else {
            return false;
        };
        let last_idx = self.entries.len() - 1;
        self.entries.swap_remove(idx);
        if idx < last_idx {
            let moved_id = self.entries[idx].memory_id.clone();
            self.index_by_id.insert(moved_id, idx);
        }
        if self.entries.is_empty() {
            self.dim = 0;
        }
        true
    }

    /// Returns the cached normalized vector for `memory_id`, if present.
    #[must_use]
    pub fn get_vector(&self, memory_id: &str) -> Option<&[f32]> {
        let idx = *self.index_by_id.get(memory_id)?;
        Some(self.entries[idx].unit_vec.as_slice())
    }

    /// Scans active vectors whose `bank` satisfies `bank_filter`, admitting only cosine similarities
    /// `>= min_sim` and returning up to `top_k` `(memory_id, cosine_sim)` pairs ordered descending.
    #[must_use]
    pub fn search<F>(
        &self,
        query_vec: &[f32],
        bank_filter: F,
        min_sim: f32,
        top_k: usize,
    ) -> Vec<(String, f32)>
    where
        F: Fn(&str) -> bool,
    {
        if self.entries.is_empty() || query_vec.len() != self.dim || top_k == 0 {
            return Vec::new();
        }
        let mut q = query_vec.to_vec();
        if !l2_normalize(&mut q) {
            return Vec::new();
        }

        let mut scored: Vec<(String, f32)> = self
            .entries
            .iter()
            .filter(|entry| bank_filter(&entry.bank))
            .filter_map(|entry| {
                let sim = dot_product(&q, &entry.unit_vec);
                (sim >= min_sim).then(|| (entry.memory_id.clone(), sim))
            })
            .collect();

        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(top_k);
        scored
    }

    /// Finds the highest-similarity active memory inside `bank` meeting `threshold` for write-time
    /// near-duplicate reinforcement.
    #[must_use]
    pub fn find_near_duplicate(
        &self,
        bank: &str,
        vec: &[f32],
        threshold: f32,
    ) -> Option<(String, f32)> {
        self.search(vec, |b| b == bank, threshold, 1)
            .into_iter()
            .next()
    }

    /// Finds up to `top_k` same-bank semantic neighbors (excluding `exclude_id`) whose cosine
    /// similarity meets `threshold` for automatic `EdgeKind::Semantic` edge weaving.
    #[must_use]
    pub fn find_semantic_neighbors(
        &self,
        bank: &str,
        exclude_id: &str,
        vec: &[f32],
        threshold: f32,
        top_k: usize,
    ) -> Vec<(String, f32)> {
        let mut hits = self.search(vec, |b| b == bank, threshold, top_k.saturating_add(1));
        hits.retain(|(id, _)| id != exclude_id);
        hits.truncate(top_k);
        hits
    }
}
