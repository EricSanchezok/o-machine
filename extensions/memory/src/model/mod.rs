// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Local CPU ONNX Runtime inference providers, pinned multilingual INT8 model registries, and
//! zero-config Hugging Face mirror probing + atomic SHA-256 weight downloading.

pub mod backfill;
pub mod hub;
pub mod onnx;

pub use backfill::{
    BackfillRunSummary, DEFAULT_BACKFILL_BATCH_SIZE, DEFAULT_BACKFILL_YIELD,
    ModelRuntimeCoordinator, run_embedding_backfill,
};
pub use hub::{
    CachedModelPaths, HF_CHINA_MIRROR_ENDPOINT, HF_GLOBAL_ENDPOINT, HF_PROBE_DEGRADED_THRESHOLD_MS,
    HF_PROBE_FAST_THRESHOLD_MS, HF_PROBE_TIMEOUT_MS, build_artifact_url, ensure_model_bundle,
    normalize_hf_endpoint, resolve_hf_endpoint, select_hf_endpoint,
};
pub use onnx::{
    LocalOnnxEmbedder, LocalOnnxReranker, extract_reranker_logits, mean_pool_and_normalize,
    sigmoid_score,
};

/// Immutable specification for a single Hugging Face model artifact verified via SHA-256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelArtifactSpec {
    /// Repository-relative path passed to `/resolve/<revision>/<repo_path>`.
    pub repo_path: &'static str,
    /// Flat filename saved inside `<models_dir>/<bundle.slug>/`.
    pub local_filename: &'static str,
    /// Expected lowercase hexadecimal SHA-256 digest of the complete file.
    pub sha256: &'static str,
    /// Expected file length in bytes (`0` disables exact byte-length enforcement for test stubs).
    pub expected_bytes: u64,
}

/// Immutable specification for a paired ONNX model + `tokenizer.json` bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelBundleSpec {
    /// Canonical model identifier persisted in `memory_meta` and surfaced in `memory.status`.
    pub model_id: &'static str,
    /// Stable filesystem directory slug under `<data-dir>/models/`.
    pub slug: &'static str,
    /// Upstream Hugging Face repository identifier (`"<org>/<repo>"`).
    pub repo_id: &'static str,
    /// Upstream Git revision/branch passed to `/resolve/<revision>/...`.
    pub revision: &'static str,
    /// Quantized ONNX graph file.
    pub model_file: ModelArtifactSpec,
    /// Paired Hugging Face `tokenizer.json`.
    pub tokenizer_file: ModelArtifactSpec,
}

/// Canonical identifier for the default INT8 multilingual E5 small embedder (`384`-dim, MIT).
pub const E5_SMALL_MODEL_ID: &str = "intfloat/multilingual-e5-small:int8";
/// Output dimensionality of [`E5_SMALL_INT8_BUNDLE`].
pub const E5_SMALL_DIM: usize = 384;

/// Pinned universal INT8 ONNX bundle for `intfloat/multilingual-e5-small` (`Xenova/multilingual-e5-small`, MIT).
///
/// Uses `Xenova/multilingual-e5-small`'s cross-CPU `onnx/model_int8.onnx` (compatible with Apple
/// Silicon `aarch64`, Linux `aarch64`, and non-AVX512 `x86_64`) paired with the byte-identical
/// upstream `tokenizer.json`.
pub const E5_SMALL_INT8_BUNDLE: ModelBundleSpec = ModelBundleSpec {
    model_id: E5_SMALL_MODEL_ID,
    slug: "multilingual-e5-small-int8",
    repo_id: "Xenova/multilingual-e5-small",
    revision: "main",
    model_file: ModelArtifactSpec {
        repo_path: "onnx/model_int8.onnx",
        local_filename: "model_int8.onnx",
        sha256: "4d24e2bc01a447951524466ef533e52944bf48509e6552810bcee1a2711cb02c",
        expected_bytes: 118_054_593,
    },
    tokenizer_file: ModelArtifactSpec {
        repo_path: "tokenizer.json",
        local_filename: "tokenizer.json",
        sha256: "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
        expected_bytes: 17_082_730,
    },
};

/// Canonical identifier for the optional INT8 multilingual cross-encoder reranker (Apache-2.0).
pub const MMARCO_MINILM_MODEL_ID: &str = "cross-encoder/mmarco-mMiniLMv2-L12-H384-v1:int8";

/// Pinned official INT8 ONNX bundle for `cross-encoder/mmarco-mMiniLMv2-L12-H384-v1` (Apache-2.0),
/// selecting the target-architecture quantized ONNX graph (`avx2` on `x86_64`, `arm64` elsewhere).
pub const MMARCO_MINILM_INT8_BUNDLE: ModelBundleSpec = ModelBundleSpec {
    model_id: MMARCO_MINILM_MODEL_ID,
    slug: "mmarco-mminilmv2-l12-h384-int8",
    repo_id: "cross-encoder/mmarco-mMiniLMv2-L12-H384-v1",
    revision: "main",
    #[cfg(target_arch = "x86_64")]
    model_file: ModelArtifactSpec {
        repo_path: "onnx/model_quint8_avx2.onnx",
        local_filename: "model_quint8_avx2.onnx",
        sha256: "6c2513767fb63d008a4377bef7a7a3555433d9436342bb53e35a3a72ffc52d4b",
        expected_bytes: 118_620_016,
    },
    #[cfg(not(target_arch = "x86_64"))]
    model_file: ModelArtifactSpec {
        repo_path: "onnx/model_qint8_arm64.onnx",
        local_filename: "model_qint8_arm64.onnx",
        sha256: "1825907d6c1a9001ff78124780bbde20a614a8c3df3b63409cf3c72c6fe5c8b4",
        expected_bytes: 118_620_017,
    },
    tokenizer_file: ModelArtifactSpec {
        repo_path: "tokenizer.json",
        local_filename: "tokenizer.json",
        sha256: "62c24cdc13d4c9952d63718d6c9fa4c287974249e16b7ade6d5a85e7bbb75626",
        expected_bytes: 17_082_660,
    },
};
