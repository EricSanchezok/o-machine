// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared `TestHarness` and compact frame/turn builders for `kernel` integration suites.

pub(crate) mod oracle;
pub(crate) mod stores;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kernel::engine::{ContextHook, DataSession, DefaultContextHook, Interrupt, RuntimeView};
use kernel::oracle::{Context, Oracle};
use kernel::store::{BlobStore, EventStore, StateStore};
use kernel::telemetry::Telemetry;
use kernel::worker::{Capability, InvokeContext};
use kernel::{Clock, Kernel, KernelConfig, ManualClock};
use proto::Value;
use proto::capability::{CapabilityCall, CapabilitySpec};
use proto::event::{AssistantTurn, Part};
use proto::wire::{ClientFrame, ServerFrame};
use tokio::sync::mpsc;

pub(crate) use oracle::{ScriptedOracle, ScriptedStep};
pub(crate) use stores::{TestBlobStore, TestEventStore, TestStateStore, TestTelemetry};

#[derive(Default)]
struct TriggerRecorderHook {
    batches: Mutex<VecDeque<Vec<Interrupt>>>,
}

#[async_trait]
impl ContextHook for TriggerRecorderHook {
    async fn build(
        &self,
        _ctx: &mut Context,
        _events: &dyn EventStore,
        _state: &dyn StateStore,
        view: &RuntimeView,
    ) -> kernel::Result<()> {
        self.batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(view.triggers.clone());
        Ok(())
    }
}

pub(crate) struct TestHarness {
    pub(crate) kernel: Arc<Kernel>,
    pub(crate) clock: Arc<ManualClock>,
    pub(crate) blobs: Arc<TestBlobStore>,
    pub(crate) events: Arc<TestEventStore>,
    pub(crate) state: Arc<TestStateStore>,
    pub(crate) telemetry: Arc<TestTelemetry>,
    pub(crate) oracle: Arc<ScriptedOracle>,
    recorder: Arc<TriggerRecorderHook>,
}

impl TestHarness {
    pub(crate) fn with_config(config: KernelConfig) -> Self {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let blobs = Arc::new(TestBlobStore::new(Arc::clone(&clock) as Arc<dyn Clock>));
        let events = Arc::new(TestEventStore::new(
            Arc::clone(&blobs),
            Arc::clone(&clock) as Arc<dyn Clock>,
        ));
        let state = Arc::new(TestStateStore::default());
        let telemetry = Arc::new(TestTelemetry::default());
        let oracle = Arc::new(ScriptedOracle::default());
        let recorder = Arc::new(TriggerRecorderHook::default());

        let kernel = Arc::new(Kernel::with_clock(
            config,
            Arc::clone(&clock) as Arc<dyn Clock>,
            Arc::clone(&events) as Arc<dyn EventStore>,
            Arc::clone(&state) as Arc<dyn StateStore>,
            Arc::clone(&blobs) as Arc<dyn BlobStore>,
            Arc::clone(&oracle) as Arc<dyn Oracle>,
            Arc::clone(&telemetry) as Arc<dyn Telemetry>,
            vec![
                Arc::clone(&recorder) as Arc<dyn ContextHook>,
                Arc::new(DefaultContextHook::default()),
            ],
        ));

        Self {
            kernel,
            clock,
            blobs,
            events,
            state,
            telemetry,
            oracle,
            recorder,
        }
    }

    /// Steps one Foreground turn and returns the coalesced [`Interrupt`] batch that triggered it.
    pub(crate) async fn step_and_take_triggers(&self) -> kernel::Result<Vec<Interrupt>> {
        self.oracle.push_step(
            "foreground",
            ScriptedStep::Immediate {
                text_chunks: Vec::new(),
                turn: text_turn("ack"),
                output_tokens: 1,
            },
        );
        self.kernel.step().await?;
        let batch = self
            .recorder
            .batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_back()
            .unwrap_or_default();
        Ok(batch)
    }
}

pub(crate) struct StaticCapability {
    pub(crate) spec: CapabilitySpec,
    pub(crate) output: String,
}

#[async_trait]
impl Capability for StaticCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, _ctx: InvokeContext) -> kernel::Result<Vec<Part>> {
        Ok(vec![Part::text(self.output.clone())])
    }
}

pub(crate) fn drain_channel(rx: &mut mpsc::Receiver<ServerFrame>) -> Vec<ServerFrame> {
    let mut out = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        out.push(frame);
    }
    out
}

pub(crate) fn text_turn(text: &str) -> AssistantTurn {
    AssistantTurn {
        parts: vec![Part::text(text)],
        reasoning: Vec::new(),
        calls: Vec::new(),
    }
}

pub(crate) fn call_turn(call_id: &str, name: &str, args: Value) -> AssistantTurn {
    AssistantTurn {
        parts: Vec::new(),
        reasoning: Vec::new(),
        calls: vec![CapabilityCall {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            target: None,
            args,
        }],
    }
}

pub(crate) async fn send_text_frame(
    h: &TestHarness,
    session: &DataSession,
    idem: &str,
    text: &str,
) -> kernel::Result<()> {
    h.kernel
        .gateway
        .handle_client_frame(
            session,
            ClientFrame::Send {
                idempotency_key: idem.to_owned(),
                parts: vec![Part::text(text)],
                source: session.source().clone(),
            },
        )
        .await
}
