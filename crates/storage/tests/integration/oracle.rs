// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deterministic inference for storage recovery and composition tests.

use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use kernel::CancelToken;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use proto::event::{AssistantTurn, Part};

pub(crate) struct ScriptedOracle {
    turns: Mutex<VecDeque<(AssistantTurn, FinishReason)>>,
}

impl ScriptedOracle {
    pub(crate) fn new(turns: Vec<(AssistantTurn, FinishReason)>) -> Self {
        Self {
            turns: Mutex::new(VecDeque::from(turns)),
        }
    }
}

#[async_trait]
impl Oracle for ScriptedOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(name))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("fg-smoke")]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let (turn, finish_reason) = self
            .turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .unwrap_or((
                AssistantTurn {
                    parts: vec![Part::text("done")],
                    reasoning: Vec::new(),
                    calls: Vec::new(),
                },
                FinishReason::Stop,
            ));
        for part in &turn.parts {
            if let Part::Text { text } = part {
                on_delta(InferDelta::Text(text));
            }
        }
        Ok(InferOutcome {
            turn,
            usage: Usage {
                model: req.model.to_owned(),
                vendor: "scripted".to_owned(),
                input_tokens: 20,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 10,
                reasoning_tokens: 0,
                cost_usd: Some(0.01),
                ttft_ms: Some(1),
                latency_ms: 5,
            },
            finish_reason,
        })
    }
}
