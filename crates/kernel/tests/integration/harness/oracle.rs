// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Programmable scripted and streaming `Oracle` double for deterministic multi-step tests.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kernel::oracle::{
    Context, FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle,
};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use kernel::{CancelToken, KernelError, OracleErrorKind};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, Part, ReasoningBlock};
use tokio::sync::Notify;

pub(crate) enum ScriptedStep {
    Immediate {
        text_chunks: Vec<String>,
        turn: AssistantTurn,
        output_tokens: u64,
    },
    Dynamic(Box<dyn Fn(&Context) -> AssistantTurn + Send + Sync>),
    WaitUntilPreempted {
        started: Arc<Notify>,
        reasoning_prefix: Option<String>,
        text_prefix: Option<String>,
        uncommitted_calls: Vec<CapabilityCall>,
        output_tokens: u64,
    },
    Gated {
        release: Arc<Notify>,
        turn: AssistantTurn,
    },
    Outcome {
        turn: AssistantTurn,
        output_tokens: u64,
        finish_reason: FinishReason,
    },
    Fail(KernelError),
}

fn natural_finish_reason(turn: &AssistantTurn) -> FinishReason {
    if turn.calls.is_empty() {
        FinishReason::Stop
    } else {
        FinishReason::ToolCalls
    }
}

impl ScriptedStep {
    async fn execute(
        self,
        model: &str,
        context: &Context,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        match self {
            Self::Immediate {
                text_chunks,
                turn,
                output_tokens,
            } => {
                for chunk in &text_chunks {
                    on_delta(InferDelta::Text(chunk));
                }
                let finish_reason = natural_finish_reason(&turn);
                Ok(InferOutcome {
                    turn,
                    usage: sample_usage(model, output_tokens),
                    finish_reason,
                })
            }
            Self::Dynamic(builder) => {
                let turn = builder(context);
                for part in &turn.parts {
                    if let Part::Text { text } = part {
                        on_delta(InferDelta::Text(text));
                    }
                }
                let finish_reason = natural_finish_reason(&turn);
                Ok(InferOutcome {
                    turn,
                    usage: sample_usage(model, 32),
                    finish_reason,
                })
            }
            Self::WaitUntilPreempted {
                started,
                reasoning_prefix,
                text_prefix,
                uncommitted_calls,
                output_tokens,
            } => {
                let mut parts = Vec::new();
                let mut reasoning = Vec::new();
                if let Some(r) = reasoning_prefix {
                    on_delta(InferDelta::Reasoning(&r));
                    reasoning.push(ReasoningBlock {
                        text: Some(r),
                        signature: None,
                    });
                }
                if let Some(t) = text_prefix {
                    on_delta(InferDelta::Text(&t));
                    parts.push(Part::text(t));
                }
                started.notify_waiters();
                cancel.cancelled().await;
                Ok(InferOutcome {
                    turn: AssistantTurn {
                        parts,
                        reasoning,
                        calls: uncommitted_calls,
                    },
                    usage: sample_usage(model, output_tokens),
                    finish_reason: FinishReason::Cancelled,
                })
            }
            Self::Gated { release, turn } => {
                if cancel
                    .run_until_cancelled(release.notified())
                    .await
                    .is_none()
                {
                    return Err(KernelError::Cancelled);
                }
                let finish_reason = natural_finish_reason(&turn);
                Ok(InferOutcome {
                    turn,
                    usage: sample_usage(model, 24),
                    finish_reason,
                })
            }
            Self::Outcome {
                turn,
                output_tokens,
                finish_reason,
            } => Ok(InferOutcome {
                turn,
                usage: sample_usage(model, output_tokens),
                finish_reason,
            }),
            Self::Fail(err) => Err(err),
        }
    }
}

fn sample_usage(model: &str, output_tokens: u64) -> Usage {
    Usage {
        model: model.to_owned(),
        vendor: "test-vendor".to_owned(),
        input_tokens: 120,
        cached_read_tokens: 60,
        cached_write_tokens: 0,
        output_tokens,
        reasoning_tokens: 10,
        cost_usd: Some(0.002),
        ttft_ms: Some(4),
        latency_ms: 12,
    }
}

#[derive(Default)]
pub(crate) struct ScriptedOracle {
    queues: Mutex<HashMap<String, VecDeque<ScriptedStep>>>,
}

impl ScriptedOracle {
    pub(crate) fn push_step(&self, model: &str, step: ScriptedStep) {
        self.queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(model.to_owned())
            .or_default()
            .push_back(step);
    }
}

#[async_trait]
impl Oracle for ScriptedOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec {
            id: name.to_owned(),
            vendor: "test-vendor".to_owned(),
            supported_mimes: vec!["image/*".to_owned(), "text/*".to_owned()],
            max_context_tokens: 200_000,
            max_output_tokens: 16_384,
        })
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec {
            id: "foreground".to_owned(),
            vendor: "test-vendor".to_owned(),
            supported_mimes: vec!["image/*".to_owned()],
            max_context_tokens: 200_000,
            max_output_tokens: 16_384,
        }]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let next = self
            .queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(req.model)
            .and_then(VecDeque::pop_front)
            .ok_or_else(|| {
                KernelError::oracle(
                    OracleErrorKind::InvalidRequest,
                    format!("no scripted step left for '{}'", req.model),
                )
            })?;
        next.execute(req.model, req.context, cancel, on_delta).await
    }
}
