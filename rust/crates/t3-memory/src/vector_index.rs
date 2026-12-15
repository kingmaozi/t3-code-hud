//! In-memory pre-normalized contiguous `f32` vector index with 8-wide unrolled
//! SIMD-friendly dot-product search and zero-allocation scan loops.

use crate::schema::{StoredVectorRow, load_all_vector_rows};
use rusqlite::Connection;
use std::collections::HashMap;
use t3_core::T3Result;
use t3_protocol::memory::{MemoryScope, ScopeFilter};

/// Legacy embedding model IDs compatible with `mlx-community/embeddinggemma-2-8bit` at dim=768.
pub const LEGACY_GEMMA_MODEL_ID: &str = "mlx-community/embeddinggemma-2-8bit";
/// All compatible legacy model aliases for 768-dim Gemma embeddings.
pub const LEGACY_GEMMA_ALIASES: [&str; 3] = [
    "mlx-community/embeddinggemma-2-8bit",
    "local",
    "powercontext-legacy",
];
/// Legacy Gemma vector dimensionality.
pub const LEGACY_GEMMA_DIM: usize = 768;

#[derive(Clone, Copy)]
pub(crate) struct VectorFilter<'a> {
    pub scope: ScopeFilter,
    pub worktree: &'a str,
    pub allowed_ids: Option<&'a std::collections::HashSet<String>>,
}

/// Bucket key partitioning vectors by `(project_slug, model_id, dim)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BucketKey {
    /// Owning project slug.
    pub project_slug: String,
    /// Embedding model identifier.
    pub model_id: String,
    /// Vector dimensionality.
    pub dim: usize,
}

/// Scored vector search hit returned by [`VectorIndex::top_k`].
#[derive(Debug, Clone, PartialEq)]
pub struct VectorHit {
    /// Memory record ID.
    pub id: String,
    /// Cosine similarity in `[-1.0, 1.0]`.
    pub score: f32,
}

#[derive(Debug)]
struct VectorBucket {
    dim: usize,
    /// Contiguous pre-normalized `f32` vectors (`data.len() == ids.len() * dim`).
    data: Vec<f32>,
    /// Memory IDs aligned with `data` slots.
    ids: Vec<String>,
    /// Visibility scope aligned with `data` slots.
    scopes: Vec<MemoryScope>,
    /// Owning worktree ID aligned with `data` slots (empty for shared records).
    worktree_ids: Vec<String>,
    /// O(1) map from memory ID to slot index.
    id_to_slot: HashMap<String, usize>,
}

impl VectorBucket {
    fn new(dim: usize) -> Self {
        Self {
            dim,
            data: Vec::new(),
            ids: Vec::new(),
            scopes: Vec::new(),
            worktree_ids: Vec::new(),
            id_to_slot: HashMap::new(),
        }
    }

    fn len(&self) -> usize {
        self.ids.len()
    }

    fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    fn upsert_normalized(
        &mut self,
        id: String,
        scope: MemoryScope,
        worktree_id: String,
        unit_vec: &[f32],
    ) {
        if unit_vec.len() != self.dim || self.dim == 0 {
            return;
        }
        if let Some(&slot) = self.id_to_slot.get(&id) {
            let start = slot * self.dim;
            let end = start + self.dim;
            if let Some(dst) = self.data.get_mut(start..end) {
                dst.copy_from_slice(unit_vec);
            }
            if let Some(sc) = self.scopes.get_mut(slot) {
                *sc = scope;
            }
            if let Some(wid) = self.worktree_ids.get_mut(slot) {
                *wid = worktree_id;
            }
            return;
        }
        let slot = self.ids.len();
        self.data.extend_from_slice(unit_vec);
        self.ids.push(id.clone());
        self.scopes.push(scope);
        self.worktree_ids.push(worktree_id);
        self.id_to_slot.insert(id, slot);
    }

    fn remove(&mut self, id: &str) -> bool {
        let Some(slot) = self.id_to_slot.remove(id) else {
            return false;
        };
        let last_slot = self.ids.len().saturating_sub(1);
        let dim = self.dim;
        if slot != last_slot {
            let src_start = last_slot * dim;
            let dst_start = slot * dim;
            self.data.copy_within(src_start..src_start + dim, dst_start);
            let moved_id = self.ids.swap_remove(slot);
            let _ = self.scopes.swap_remove(slot);
            let _ = self.worktree_ids.swap_remove(slot);
            // `swap_remove(slot)` moved `last_slot` into `slot` and returned old `slot`.
            let _ = moved_id;
            if let Some(new_id_at_slot) = self.ids.get(slot) {
                self.id_to_slot.insert(new_id_at_slot.clone(), slot);
            }
        } else {
            self.ids.pop();
            self.scopes.pop();
            self.worktree_ids.pop();
        }
        self.data.truncate(self.ids.len() * dim);
        true
    }

    fn get_slice(&self, id: &str) -> Option<&[f32]> {
        let &slot = self.id_to_slot.get(id)?;
        let start = slot * self.dim;
        self.data.get(start..start + self.dim)
    }

    #[inline]
    fn slot_visible(&self, slot: usize, scope_filter: ScopeFilter, active_worktree: &str) -> bool {
        let Some(&scope) = self.scopes.get(slot) else {
            return false;
        };
        match scope_filter {
            ScopeFilter::Shared => scope == MemoryScope::Shared,
            ScopeFilter::Worktree => {
                scope == MemoryScope::Worktree
                    && self
                        .worktree_ids
                        .get(slot)
                        .is_some_and(|wid| wid == active_worktree)
            }
            ScopeFilter::Auto | ScopeFilter::All => {
                scope == MemoryScope::Shared
                    || (scope == MemoryScope::Worktree
                        && self
                            .worktree_ids
                            .get(slot)
                            .is_some_and(|wid| wid == active_worktree))
            }
        }
    }

    /// Scans contiguous pre-normalized vectors in this bucket with zero heap
    /// allocations during the scan loop, applying optional scope/worktree
    /// visibility filtering BEFORE ranking and Top-K truncation.
    fn scan_top_k_into(
        &self,
        unit_query: &[f32],
        limit: usize,
        min_cosine: f32,
        visibility: Option<VectorFilter<'_>>,
        top: &mut Vec<(usize, f32)>,
    ) {
        if self.dim == 0 || unit_query.len() != self.dim || limit == 0 || self.ids.is_empty() {
            return;
        }
        let dim = self.dim;
        let mut threshold = min_cosine;

        for (slot, vec_slice) in self.data.chunks_exact(dim).enumerate() {
            if let Some(filter) = visibility
                && (!self.slot_visible(slot, filter.scope, filter.worktree)
                    || filter
                        .allowed_ids
                        .is_some_and(|ids| !ids.contains(&self.ids[slot])))
            {
                continue;
            }
            let score = dot_product_f32_8wide(unit_query, vec_slice);
            if !score.is_finite() || score <= 0.0 || score < threshold {
                continue;
            }
            if top.len() < limit {
                insert_descending(top, (slot, score));
                if top.len() == limit
                    && let Some(&(_, worst)) = top.last()
                    && worst > threshold
                {
                    threshold = worst;
                }
            } else if let Some(&(_, worst)) = top.last()
                && score > worst
            {
                top.pop();
                insert_descending(top, (slot, score));
                if let Some(&(_, new_worst)) = top.last()
                    && new_worst > threshold
                {
                    threshold = new_worst;
                }
            }
        }
    }
}

#[inline]
fn insert_descending<T>(top: &mut Vec<(T, f32)>, item: (T, f32)) {
    let mut pos = top.len();
    while pos > 0 && top[pos - 1].1 < item.1 {
        pos -= 1;
    }
    top.insert(pos, item);
}

/// Validates and L2-normalizes a raw `f32` vector into unit length.
///
/// Returns `None` if the slice is empty, contains non-finite values, or has zero norm.
#[must_use]
pub fn normalize_f32(raw: &[f32]) -> Option<Vec<f32>> {
    if raw.is_empty() {
        return None;
    }
    let mut norm_sq = 0.0_f64;
    for &v in raw {
        if !v.is_finite() {
            return None;
        }
        let vf = f64::from(v);
        norm_sq += vf * vf;
    }
    if !norm_sq.is_finite() || norm_sq <= 0.0 {
        return None;
    }
    let inv_norm = (1.0_f64 / norm_sq.sqrt()) as f32;
    if !inv_norm.is_finite() || inv_norm == 0.0 {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len());
    for &v in raw {
        out.push(v * inv_norm);
    }
    Some(out)
}

/// Validates and L2-normalizes a raw `f32` vector into a caller-provided buffer
/// to allow zero-allocation reuse across queries.
#[must_use]
pub fn normalize_f32_into(raw: &[f32], out: &mut Vec<f32>) -> bool {
    out.clear();
    if raw.is_empty() {
        return false;
    }
    let mut norm_sq = 0.0_f64;
    for &v in raw {
        if !v.is_finite() {
            return false;
        }
        let vf = f64::from(v);
        norm_sq += vf * vf;
    }
    if !norm_sq.is_finite() || norm_sq <= 0.0 {
        return false;
    }
    let inv_norm = (1.0_f64 / norm_sq.sqrt()) as f32;
    if !inv_norm.is_finite() || inv_norm == 0.0 {
        return false;
    }
    out.reserve(raw.len());
    for &v in raw {
        out.push(v * inv_norm);
    }
    true
}

/// Decodes a little-endian `f32` BLOB from SQLite `memory_vectors.vec_f32` into
/// a pre-normalized unit vector.
#[must_use]
pub fn decode_and_normalize_le_f32(blob: &[u8], expected_dim: usize) -> Option<Vec<f32>> {
    if expected_dim == 0 || blob.len() != expected_dim.saturating_mul(4) {
        return None;
    }
    let mut raw = Vec::with_capacity(expected_dim);
    for &chunk in blob.as_chunks::<4>().0 {
        let val = f32::from_le_bytes(chunk);
        if !val.is_finite() {
            return None;
        }
        raw.push(val);
    }
    normalize_f32(&raw)
}

/// Computes the dot product of two equal-length `f32` slices using an 8-wide
/// unrolled accumulator loop that LLVM auto-vectorizes cleanly on NEON/AVX2.
#[inline]
#[must_use]
pub fn dot_product_f32_8wide(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let a = &a[..n];
    let b = &b[..n];

    let mut s0 = 0.0_f32;
    let mut s1 = 0.0_f32;
    let mut s2 = 0.0_f32;
    let mut s3 = 0.0_f32;
    let mut s4 = 0.0_f32;
    let mut s5 = 0.0_f32;
    let mut s6 = 0.0_f32;
    let mut s7 = 0.0_f32;

    let mut i = 0;
    let limit = n & !7;
    while i < limit {
        s0 += a[i] * b[i];
        s1 += a[i + 1] * b[i + 1];
        s2 += a[i + 2] * b[i + 2];
        s3 += a[i + 3] * b[i + 3];
        s4 += a[i + 4] * b[i + 4];
        s5 += a[i + 5] * b[i + 5];
        s6 += a[i + 6] * b[i + 6];
        s7 += a[i + 7] * b[i + 7];
        i += 8;
    }

    let mut rem = 0.0_f32;
    while i < n {
        rem += a[i] * b[i];
        i += 1;
    }

    ((s0 + s1) + (s2 + s3)) + ((s4 + s5) + (s6 + s7)) + rem
}

/// Computes cosine similarity between two unnormalized `f32` vectors.
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> Option<f64> {
    if a.is_empty() || a.len() != b.len() {
        return None;
    }
    let mut dot = 0.0_f64;
    let mut na = 0.0_f64;
    let mut nb = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    if na <= 0.0 || nb <= 0.0 {
        return None;
    }
    let sim = dot / (na.sqrt() * nb.sqrt());
    sim.is_finite().then_some(sim)
}

/// In-memory pre-normalized vector cache partitioned by `(project_slug, model_id, dim)`.
#[derive(Debug, Default)]
pub struct VectorIndex {
    buckets: HashMap<BucketKey, VectorBucket>,
    pub(crate) generations: HashMap<String, Option<String>>,
    id_locations: HashMap<String, BucketKey>,
}

impl VectorIndex {
    /// Creates an empty [`VectorIndex`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Bulk-loads and pre-normalizes all vectors joined with `memories` from SQLite.
    pub fn load_from_db(conn: &Connection) -> T3Result<Self> {
        let rows = load_all_vector_rows(conn)?;
        Ok(Self::from_stored_rows(rows))
    }

    /// Builds a [`VectorIndex`] from raw [`StoredVectorRow`] entries.
    #[must_use]
    pub fn from_stored_rows(rows: Vec<StoredVectorRow>) -> Self {
        let mut index = Self::new();
        for row in rows {
            if let Some(unit) = decode_and_normalize_le_f32(&row.vec_f32, row.dim) {
                index.upsert_normalized_scoped(
                    row.project_slug,
                    row.model_id,
                    row.id,
                    row.scope,
                    row.worktree_id,
                    &unit,
                );
            }
        }
        index
    }

    pub(crate) fn replace_project(&mut self, slug: &str, generation: Option<String>, fresh: Self) {
        self.buckets.retain(|key, bucket| {
            if key.project_slug != slug {
                return true;
            }
            for id in &bucket.ids {
                self.id_locations.remove(id);
            }
            false
        });
        for id in fresh.id_locations.keys() {
            self.remove(id);
        }
        self.buckets.extend(fresh.buckets);
        self.id_locations.extend(fresh.id_locations);
        self.generations.insert(slug.to_owned(), generation);
    }

    /// Returns total number of indexed vectors across all buckets.
    #[must_use]
    pub fn total_vectors(&self) -> usize {
        self.id_locations.len()
    }

    /// Returns the number of vectors in a specific `(project_slug, model_id, dim)` bucket.
    #[must_use]
    pub fn bucket_len(&self, slug: &str, model_id: &str, dim: usize) -> usize {
        let key = BucketKey {
            project_slug: slug.to_owned(),
            model_id: model_id.to_owned(),
            dim,
        };
        self.buckets.get(&key).map_or(0, VectorBucket::len)
    }

    /// Pre-normalizes `raw_vec` and inserts or updates it in the index as `Shared`.
    ///
    /// Automatically removes any previous vector stored for `id` in another bucket.
    /// Returns `true` if `raw_vec` was valid and inserted.
    pub fn upsert(
        &mut self,
        project_slug: impl Into<String>,
        model_id: impl Into<String>,
        id: impl Into<String>,
        raw_vec: &[f32],
    ) -> bool {
        self.upsert_scoped(
            project_slug,
            model_id,
            id,
            MemoryScope::Shared,
            String::new(),
            raw_vec,
        )
    }

    /// Pre-normalizes `raw_vec` and inserts or updates it with explicit `scope` and `worktree_id`.
    pub fn upsert_scoped(
        &mut self,
        project_slug: impl Into<String>,
        model_id: impl Into<String>,
        id: impl Into<String>,
        scope: MemoryScope,
        worktree_id: impl Into<String>,
        raw_vec: &[f32],
    ) -> bool {
        let Some(unit) = normalize_f32(raw_vec) else {
            return false;
        };
        self.upsert_normalized_scoped(
            project_slug.into(),
            model_id.into(),
            id.into(),
            scope,
            worktree_id.into(),
            &unit,
        );
        true
    }

    /// Inserts an already-normalized unit vector into the index as `Shared`.
    pub fn upsert_normalized(
        &mut self,
        project_slug: String,
        model_id: String,
        id: String,
        unit_vec: &[f32],
    ) {
        self.upsert_normalized_scoped(
            project_slug,
            model_id,
            id,
            MemoryScope::Shared,
            String::new(),
            unit_vec,
        );
    }

    /// Inserts an already-normalized unit vector with explicit `scope` and `worktree_id`.
    pub fn upsert_normalized_scoped(
        &mut self,
        project_slug: String,
        model_id: String,
        id: String,
        scope: MemoryScope,
        worktree_id: String,
        unit_vec: &[f32],
    ) {
        let dim = unit_vec.len();
        if dim == 0 {
            return;
        }
        let new_key = BucketKey {
            project_slug,
            model_id,
            dim,
        };

        if let Some(old_key) = self.id_locations.get(&id)
            && old_key != &new_key
        {
            let old_key_owned = old_key.clone();
            if let Some(old_bucket) = self.buckets.get_mut(&old_key_owned) {
                old_bucket.remove(&id);
                if old_bucket.is_empty() {
                    self.buckets.remove(&old_key_owned);
                }
            }
        }

        let bucket = self
            .buckets
            .entry(new_key.clone())
            .or_insert_with(|| VectorBucket::new(dim));
        bucket.upsert_normalized(id.clone(), scope, worktree_id, unit_vec);
        self.id_locations.insert(id, new_key);
    }

    /// Updates the visibility scope and worktree ID for an already-indexed memory ID
    /// (used after promoting a worktree-private memory to project-shared).
    pub fn update_scope(&mut self, id: &str, scope: MemoryScope, worktree_id: String) -> bool {
        let Some(key) = self.id_locations.get(id) else {
            return false;
        };
        let Some(bucket) = self.buckets.get_mut(key) else {
            return false;
        };
        let Some(&slot) = bucket.id_to_slot.get(id) else {
            return false;
        };
        if let Some(sc) = bucket.scopes.get_mut(slot) {
            *sc = scope;
        }
        if let Some(wid) = bucket.worktree_ids.get_mut(slot) {
            *wid = worktree_id;
        }
        true
    }

    /// Removes a memory ID from whichever bucket currently owns it.
    pub fn remove(&mut self, id: &str) -> bool {
        let Some(key) = self.id_locations.remove(id) else {
            return false;
        };
        if let Some(bucket) = self.buckets.get_mut(&key) {
            let removed = bucket.remove(id);
            if bucket.is_empty() {
                self.buckets.remove(&key);
            }
            return removed;
        }
        false
    }

    /// Returns the pre-normalized unit vector for `id` if present in the requested
    /// `(slug, model_id, dim)` bucket (or legacy Gemma compatible buckets).
    #[must_use]
    pub fn get_unit_vector(&self, id: &str) -> Option<(&BucketKey, &[f32])> {
        let key = self.id_locations.get(id)?;
        let bucket = self.buckets.get(key)?;
        let slice = bucket.get_slice(id)?;
        Some((key, slice))
    }

    /// Computes top-K nearest vectors in `(slug, model_id, query_vec.len())`
    /// without worktree visibility filtering (for bucket-level diagnostics/benchmarks).
    #[must_use]
    pub fn top_k(
        &self,
        slug: &str,
        model_id: &str,
        query_vec: &[f32],
        limit: usize,
        min_cosine: Option<f32>,
    ) -> Vec<VectorHit> {
        let Some(unit_query) = normalize_f32(query_vec) else {
            return Vec::new();
        };
        self.top_k_normalized(slug, model_id, &unit_query, limit, min_cosine)
    }

    /// Computes top-K nearest vectors applying `(scope_filter, worktree_id)`
    /// visibility filtering **before** ranking and Top-K truncation so invisible
    /// worktree records can never crowd out visible results.
    #[must_use]
    pub fn top_k_filtered(
        &self,
        slug: &str,
        model_id: &str,
        query_vec: &[f32],
        limit: usize,
        min_cosine: Option<f32>,
        visibility: (ScopeFilter, &str),
    ) -> Vec<VectorHit> {
        let Some(unit_query) = normalize_f32(query_vec) else {
            return Vec::new();
        };
        self.top_k_normalized_filtered(slug, model_id, &unit_query, limit, min_cosine, visibility)
    }

    /// Computes top-K nearest vectors using an already unit-normalized `unit_query`.
    #[must_use]
    pub fn top_k_normalized(
        &self,
        slug: &str,
        model_id: &str,
        unit_query: &[f32],
        limit: usize,
        min_cosine: Option<f32>,
    ) -> Vec<VectorHit> {
        self.top_k_normalized_internal(slug, model_id, unit_query, limit, min_cosine, None)
    }

    /// Computes top-K nearest vectors using an already unit-normalized `unit_query`
    /// with pre-ranking `(scope_filter, worktree_id)` visibility filtering.
    #[must_use]
    pub fn top_k_normalized_filtered(
        &self,
        slug: &str,
        model_id: &str,
        unit_query: &[f32],
        limit: usize,
        min_cosine: Option<f32>,
        visibility: (ScopeFilter, &str),
    ) -> Vec<VectorHit> {
        self.top_k_normalized_internal(
            slug,
            model_id,
            unit_query,
            limit,
            min_cosine,
            Some(VectorFilter {
                scope: visibility.0,
                worktree: visibility.1,
                allowed_ids: None,
            }),
        )
    }

    pub(crate) fn top_k_matching(
        &self,
        slug: &str,
        model_id: &str,
        query: &[f32],
        limit: usize,
        filter: VectorFilter<'_>,
    ) -> Vec<VectorHit> {
        let Some(unit) = normalize_f32(query) else {
            return Vec::new();
        };
        self.top_k_normalized_internal(slug, model_id, &unit, limit, None, Some(filter))
    }

    fn top_k_normalized_internal(
        &self,
        slug: &str,
        model_id: &str,
        unit_query: &[f32],
        limit: usize,
        min_cosine: Option<f32>,
        visibility: Option<VectorFilter<'_>>,
    ) -> Vec<VectorHit> {
        if limit == 0 || unit_query.is_empty() {
            return Vec::new();
        }
        let dim = unit_query.len();
        let min_sim = min_cosine.unwrap_or(0.0).max(0.0);

        if model_id == LEGACY_GEMMA_MODEL_ID && dim == LEGACY_GEMMA_DIM {
            return self.top_k_models_normalized(
                slug,
                &LEGACY_GEMMA_ALIASES,
                unit_query,
                limit,
                min_sim,
                visibility,
            );
        }

        let key = BucketKey {
            project_slug: slug.to_owned(),
            model_id: model_id.to_owned(),
            dim,
        };
        let Some(bucket) = self.buckets.get(&key) else {
            return Vec::new();
        };

        let cap = limit.min(bucket.len());
        let mut top_slots: Vec<(usize, f32)> = Vec::with_capacity(cap);
        bucket.scan_top_k_into(unit_query, limit, min_sim, visibility, &mut top_slots);

        let mut hits = Vec::with_capacity(top_slots.len());
        for (slot, score) in top_slots {
            if let Some(id) = bucket.ids.get(slot) {
                hits.push(VectorHit {
                    id: id.clone(),
                    score,
                });
            }
        }
        hits
    }

    fn top_k_models_normalized(
        &self,
        slug: &str,
        model_ids: &[&str],
        unit_query: &[f32],
        limit: usize,
        min_sim: f32,
        visibility: Option<VectorFilter<'_>>,
    ) -> Vec<VectorHit> {
        let dim = unit_query.len();
        let mut combined: Vec<(String, f32)> = Vec::with_capacity(limit.saturating_mul(2));
        let mut local_slots: Vec<(usize, f32)> = Vec::with_capacity(limit);

        for &mid in model_ids {
            let key = BucketKey {
                project_slug: slug.to_owned(),
                model_id: mid.to_owned(),
                dim,
            };
            let Some(bucket) = self.buckets.get(&key) else {
                continue;
            };
            local_slots.clear();
            bucket.scan_top_k_into(unit_query, limit, min_sim, visibility, &mut local_slots);
            for &(slot, score) in &local_slots {
                if let Some(id) = bucket.ids.get(slot) {
                    combined.push((id.clone(), score));
                }
            }
        }

        combined.sort_by(|a, b| b.1.total_cmp(&a.1));
        combined.truncate(limit);
        combined
            .into_iter()
            .map(|(id, score)| VectorHit { id, score })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn dot_product_8wide_matches_scalar_reference() {
        for dim in [1, 7, 8, 9, 15, 16, 768, 773] {
            let a: Vec<f32> = (0..dim).map(|i| ((i % 19) as f32 - 9.0) * 0.13).collect();
            let b: Vec<f32> = (0..dim).map(|i| ((i % 23) as f32 - 11.0) * 0.07).collect();
            let expected: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
            let actual = dot_product_f32_8wide(&a, &b);
            assert!(
                (expected - actual).abs() < 1e-3,
                "dim={dim}: expected={expected} actual={actual}"
            );
        }
    }

    #[test]
    fn upsert_update_remove_and_bucket_isolation() {
        let mut idx = VectorIndex::new();
        assert!(idx.upsert("proj-a", "m1", "mem_1", &[1.0, 0.0, 0.0, 0.0]));
        assert!(idx.upsert("proj-a", "m1", "mem_2", &[0.0, 1.0, 0.0, 0.0]));
        assert!(idx.upsert("proj-b", "m1", "mem_3", &[1.0, 0.0, 0.0, 0.0]));

        let hits = idx.top_k("proj-a", "m1", &[1.0, 0.1, 0.0, 0.0], 5, Some(0.5));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "mem_1");
        assert!(hits[0].score > 0.99);

        // Re-upsert mem_1 under a new model_id migrates buckets cleanly.
        assert!(idx.upsert("proj-a", "m2", "mem_1", &[0.0, 0.0, 1.0, 0.0]));
        assert_eq!(idx.bucket_len("proj-a", "m1", 4), 1);
        assert_eq!(idx.bucket_len("proj-a", "m2", 4), 1);

        assert!(idx.remove("mem_2"));
        assert_eq!(idx.bucket_len("proj-a", "m1", 4), 0);
        assert_eq!(idx.total_vectors(), 2);
    }

    #[test]
    fn pre_ranking_worktree_filter_prevents_other_worktrees_from_crowding_out_top_k() {
        let mut idx = VectorIndex::new();
        // Insert 50 exact-match vectors belonging to worktree_b.
        for i in 0..50 {
            assert!(idx.upsert_scoped(
                "proj",
                "m1",
                format!("wt_b_{i}"),
                MemoryScope::Worktree,
                "~wt_b",
                &[1.0, 0.0, 0.0, 0.0],
            ));
        }
        // Insert 1 slightly lower-scoring Shared record and 1 worktree_a record.
        assert!(idx.upsert_scoped(
            "proj",
            "m1",
            "shared_1",
            MemoryScope::Shared,
            "",
            &[0.8, 0.6, 0.0, 0.0],
        ));
        assert!(idx.upsert_scoped(
            "proj",
            "m1",
            "wt_a_1",
            MemoryScope::Worktree,
            "~wt_a",
            &[0.9, 0.435, 0.0, 0.0],
        ));

        // Request top-2 for worktree_a (Auto): MUST return wt_a_1 and shared_1, never crowded out by wt_b!
        let hits = idx.top_k_filtered(
            "proj",
            "m1",
            &[1.0, 0.0, 0.0, 0.0],
            2,
            None,
            (ScopeFilter::Auto, "~wt_a"),
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].id, "wt_a_1");
        assert_eq!(hits[1].id, "shared_1");

        // Request top-2 with ScopeFilter::Shared: only shared_1.
        let shared_hits = idx.top_k_filtered(
            "proj",
            "m1",
            &[1.0, 0.0, 0.0, 0.0],
            2,
            None,
            (ScopeFilter::Shared, "~wt_a"),
        );
        assert_eq!(shared_hits.len(), 1);
        assert_eq!(shared_hits[0].id, "shared_1");

        // Verify remove keeps parallel scope/worktree arrays aligned after swap_remove.
        assert!(idx.remove("wt_b_0"));
        let hits_after = idx.top_k_filtered(
            "proj",
            "m1",
            &[1.0, 0.0, 0.0, 0.0],
            2,
            None,
            (ScopeFilter::Worktree, "~wt_a"),
        );
        assert_eq!(hits_after.len(), 1);
        assert_eq!(hits_after[0].id, "wt_a_1");
    }

    #[test]
    fn benchmark_1000x768_simd_dot_product_under_5ms() {
        const COUNT: usize = 1_000;
        const DIM: usize = 768;

        let mut idx = VectorIndex::new();
        let mut raw = vec![0.0_f32; DIM];
        for i in 0..COUNT {
            for (d, slot) in raw.iter_mut().enumerate() {
                let seed = ((i.wrapping_mul(31).wrapping_add(d.wrapping_mul(17))) % 997) as f32;
                *slot = (seed - 498.0) * 0.002;
            }
            // Make item 777 strongly aligned with query direction.
            if i == 777 {
                for (d, slot) in raw.iter_mut().enumerate() {
                    *slot = if d % 2 == 0 { 1.0 } else { -0.5 };
                }
            }
            assert!(idx.upsert("bench-proj", "qwen3-embed", format!("mem_{i:04}"), &raw));
        }

        let query: Vec<f32> = (0..DIM)
            .map(|d| if d % 2 == 0 { 1.0 } else { -0.5 })
            .collect();
        let unit_query = normalize_f32(&query).unwrap();

        // Warmup run.
        let warm = idx.top_k_normalized("bench-proj", "qwen3-embed", &unit_query, 10, None);
        assert_eq!(warm[0].id, "mem_0777");

        // Timed runs (take best-of-5 to reduce OS scheduling jitter while printing median & min).
        let mut timings_us = Vec::with_capacity(5);
        let mut last_hits = Vec::new();
        for _ in 0..5 {
            let t0 = Instant::now();
            last_hits = idx.top_k_normalized("bench-proj", "qwen3-embed", &unit_query, 10, None);
            timings_us.push(t0.elapsed().as_micros());
        }
        timings_us.sort_unstable();
        let min_us = timings_us[0];
        let median_us = timings_us[timings_us.len() / 2];

        assert_eq!(last_hits.len(), 10);
        assert_eq!(last_hits[0].id, "mem_0777");
        assert!(last_hits[0].score > 0.999);

        eprintln!(
            "[t3-memory bench] 1000x768 SIMD top_k: min={min_us}us median={median_us}us all={timings_us:?}"
        );
        assert!(
            min_us < 5_000,
            "1000x768 top_k took {min_us}us (median {median_us}us), exceeding 5000us budget"
        );
    }
}
