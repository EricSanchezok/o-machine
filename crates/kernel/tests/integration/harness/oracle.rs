// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Programmable scripted `Oracle` double recording every `InferRequest` (`Zone 0..3` + tools).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kernel::oracle::{
    Context, FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle,
    ReasoningEffort,
};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use kernel::{CancelToken, KernelError, OracleErrorKind};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, EventKind, Part, ReasoningBlock};
use tokio::sync::Notify;

#[derive(Debug, Clone)]
pub(crate) struct RecordedInfer {
    pub(crate) model: String,
    pub(crate) reasoning_effort: Option<ReasoningEffort>,
    pub(crate) max_tokens: Option<u32>,
    pub(crate) is_generate: bool,
    pub(crate) system: Vec<Part>,
    pub(crate) items: Vec<EventKind>,
    pub(crate) capability_names: Vec<String>,
}

pub(crate) enum ScriptedStep {
    Immediate {
        text_chunks: Vec<String>,
        turn: AssistantTurn,
        input_tokens: u64,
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
        started: Option<Arc<Notify>>,
        release: Arc<Notify>,
        turn: AssistantTurn,
    },
    WithFinishReason {
        turn: AssistantTurn,
        finish_reason: FinishReason,
    },
    Fail(KernelError),
}

impl ScriptedStep {
    pub(crate) fn turn(turn: AssistantTurn) -> Self {
        Self::Immediate {
            text_chunks: Vec::new(),
            turn,
            input_tokens: 120,
            output_tokens: 24,
        }
    }

    pub(crate) fn with_input_tokens(turn: AssistantTurn, input_tokens: u64) -> Self {
        Self::Immediate {
            text_chunks: Vec::new(),
            turn,
            input_tokens,
            output_tokens: 24,
        }
    }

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
                input_tokens,
                output_tokens,
            } => {
                for chunk in &text_chunks {
                    on_delta(InferDelta::Text(chunk));
                }
                let finish_reason = natural_finish_reason(&turn);
                Ok(InferOutcome {
                    turn,
                    usage: sample_usage(model, input_tokens, output_tokens),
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
                    usage: sample_usage(model, 120, 32),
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
                started.notify_one();
                cancel.cancelled().await;
                Ok(InferOutcome {
                    turn: AssistantTurn {
                        parts,
                        reasoning,
                        calls: uncommitted_calls,
                    },
                    usage: sample_usage(model, 100, output_tokens),
                    finish_reason: FinishReason::Cancelled,
                })
            }
            Self::Gated {
                started,
                release,
                turn,
            } => {
                if let Some(s) = started {
                    s.notify_one();
                }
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
                    usage: sample_usage(model, 120, 24),
                    finish_reason,
                })
            }
            Self::WithFinishReason {
                turn,
                finish_reason,
            } => Ok(InferOutcome {
                turn,
                usage: sample_usage(model, 120, 64),
                finish_reason,
            }),
            Self::Fail(err) => Err(err),
        }
    }
}

fn natural_finish_reason(turn: &AssistantTurn) -> FinishReason {
    if turn.calls.is_empty() {
        FinishReason::Stop
    } else {
        FinishReason::ToolCalls
    }
}

fn sample_usage(model: &str, input_tokens: u64, output_tokens: u64) -> Usage {
    Usage {
        model: model.to_owned(),
        vendor: "test-vendor".to_owned(),
        input_tokens,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        output_tokens,
        reasoning_tokens: 0,
        cost_usd: Some(0.002),
        ttft_ms: Some(4),
        latency_ms: 12,
    }
}

pub(crate) struct ScriptedOracle {
    queues: Mutex<HashMap<String, VecDeque<ScriptedStep>>>,
    recorded: Mutex<Vec<RecordedInfer>>,
    max_context_tokens: AtomicUsize,
    route_aliases: Mutex<Vec<String>>,
    spec_overrides: Mutex<HashMap<String, Option<ModelSpec>>>,
}

impl Default for ScriptedOracle {
    fn default() -> Self {
        Self {
            queues: Mutex::new(HashMap::new()),
            recorded: Mutex::new(Vec::new()),
            max_context_tokens: AtomicUsize::new(200_000),
            route_aliases: Mutex::new(Vec::new()),
            spec_overrides: Mutex::new(HashMap::new()),
        }
    }
}

impl ScriptedOracle {
    /// Enqueues a scripted step keyed by `model` (e.g. `"foreground"`, `"bot"`, `"utility"`)
    /// or `"generate:<model>"` to target non-tool single-shot calls when sharing a model ID.
    pub(crate) fn push_step(&self, key: &str, step: ScriptedStep) {
        self.queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key.to_owned())
            .or_default()
            .push_back(step);
    }

    pub(crate) fn set_max_context_tokens(&self, limit: usize) {
        self.max_context_tokens.store(limit, Ordering::Release);
    }

    #[allow(dead_code)]
    pub(crate) fn set_route_aliases(&self, aliases: impl IntoIterator<Item = impl Into<String>>) {
        let mut sorted: Vec<String> = aliases.into_iter().map(Into::into).collect();
        sorted.sort();
        sorted.dedup();
        *self
            .route_aliases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sorted;
    }

    #[allow(dead_code)]
    pub(crate) fn set_model_override(&self, id: impl Into<String>, spec: Option<ModelSpec>) {
        self.spec_overrides
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.into(), spec);
    }

    pub(crate) fn recorded_requests(&self) -> Vec<RecordedInfer> {
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Oracle for ScriptedOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        if let Some(overridden) = self
            .spec_overrides
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
        {
            return overridden.clone();
        }
        Some(ModelSpec {
            id: name.to_owned(),
            vendor: "test-vendor".to_owned(),
            supported_mimes: vec!["image/*".to_owned(), "text/*".to_owned()],
            max_context_tokens: self.max_context_tokens.load(Ordering::Acquire),
            max_output_tokens: 16_384,
            supports_reasoning: None,
        })
    }

    fn models(&self) -> Vec<ModelSpec> {
        let limit = self.max_context_tokens.load(Ordering::Acquire);
        ["foreground", "bot", "utility"]
            .into_iter()
            .map(|id| ModelSpec {
                id: id.to_owned(),
                vendor: "test-vendor".to_owned(),
                supported_mimes: vec!["image/*".to_owned(), "text/*".to_owned()],
                max_context_tokens: limit,
                max_output_tokens: 16_384,
                supports_reasoning: None,
            })
            .collect()
    }

    fn route_aliases(&self) -> Vec<String> {
        self.route_aliases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let is_generate = req.capabilities.is_empty();
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RecordedInfer {
                model: req.model.to_owned(),
                reasoning_effort: req.reasoning_effort,
                max_tokens: req.max_tokens,
                is_generate,
                system: req.context.system.clone(),
                items: req.context.items.clone(),
                capability_names: req.capabilities.iter().map(|c| c.name.clone()).collect(),
            });

        let generate_key = format!("generate:{}", req.model);
        let next = {
            let mut queues = self
                .queues
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if is_generate {
                queues
                    .get_mut(&generate_key)
                    .and_then(VecDeque::pop_front)
                    .or_else(|| queues.get_mut(req.model).and_then(VecDeque::pop_front))
            } else {
                queues.get_mut(req.model).and_then(VecDeque::pop_front)
            }
        }
        .ok_or_else(|| {
            KernelError::oracle(
                OracleErrorKind::InvalidRequest,
                format!("no scripted step left for model='{}'", req.model),
            )
        })?;
        next.execute(req.model, req.context, cancel, on_delta).await
    }
}
