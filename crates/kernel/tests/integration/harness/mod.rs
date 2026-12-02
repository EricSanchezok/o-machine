// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared `TestHarness` and compact frame/turn builders for `kernel` integration suites.

pub(crate) mod oracle;
pub(crate) mod stores;

use std::sync::Arc;

use async_trait::async_trait;
use kernel::capability::{Capability, CapabilityRegistry, InvokeContext};
use kernel::gateway::{DataSession, TokenPolicy};
use kernel::oracle::Oracle;
use kernel::runtime::ContextHook;
use kernel::store::{BlobStore, BotStore, EventStore, StateStore};
use kernel::telemetry::Telemetry;
use kernel::{Clock, Kernel, KernelConfig, ManualClock};
use proto::capability::{CapabilityCall, CapabilitySpec};
use proto::event::{AssistantTurn, Part, Priority, Source};
use proto::wire::{ClientFrame, ServerFrame};
use proto::{SourceId, Value};
use tokio::sync::mpsc;

pub(crate) use oracle::{ScriptedOracle, ScriptedStep};
pub(crate) use stores::{
    TestBlobStore, TestBotStore, TestEventStore, TestStateStore, TestTelemetry,
};

pub(crate) struct TestHarness {
    pub(crate) kernel: Arc<Kernel>,
    pub(crate) clock: Arc<ManualClock>,
    pub(crate) events: Arc<TestEventStore>,
    pub(crate) bots: Arc<TestBotStore>,
    pub(crate) state: Arc<TestStateStore>,
    pub(crate) telemetry: Arc<TestTelemetry>,
    pub(crate) oracle: Arc<ScriptedOracle>,
}

impl TestHarness {
    pub(crate) fn default_config() -> KernelConfig {
        KernelConfig {
            default_model: "foreground".to_owned(),
            bot_model: Some("bot".to_owned()),
            ..KernelConfig::default()
        }
    }

    pub(crate) fn new() -> Self {
        Self::with_config(Self::default_config())
    }

    pub(crate) fn with_config(config: KernelConfig) -> Self {
        Self::with_hooks(config, None, Vec::new())
    }

    pub(crate) fn with_hooks(
        config: KernelConfig,
        capabilities: Option<Arc<CapabilityRegistry>>,
        hooks: Vec<Arc<dyn ContextHook>>,
    ) -> Self {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let blobs = Arc::new(TestBlobStore::new(Arc::clone(&clock) as Arc<dyn Clock>));
        let events = Arc::new(TestEventStore::new(
            Arc::clone(&blobs),
            Arc::clone(&clock) as Arc<dyn Clock>,
        ));
        let bots = Arc::new(TestBotStore::default());
        let state = Arc::new(TestStateStore::default());
        let telemetry = Arc::new(TestTelemetry::default());
        let oracle = Arc::new(ScriptedOracle::default());

        let kernel = Arc::new(Kernel::with_clock(
            config,
            Arc::clone(&clock) as Arc<dyn Clock>,
            Arc::clone(&events) as Arc<dyn EventStore>,
            Arc::clone(&bots) as Arc<dyn BotStore>,
            Arc::clone(&state) as Arc<dyn StateStore>,
            Arc::clone(&blobs) as Arc<dyn BlobStore>,
            Arc::clone(&oracle) as Arc<dyn Oracle>,
            Arc::clone(&telemetry) as Arc<dyn Telemetry>,
            capabilities,
            hooks,
        ));

        Self {
            kernel,
            clock,
            events,
            bots,
            state,
            telemetry,
            oracle,
        }
    }

    pub(crate) fn connect_channel(
        &self,
        sid: &str,
        kind: &str,
        token: &str,
    ) -> Result<(DataSession, mpsc::Receiver<ServerFrame>), Box<dyn std::error::Error>> {
        let source_id = SourceId::new(sid)?;
        self.kernel
            .gateway()
            .set_bootstrap_token(token, TokenPolicy::data_only(source_id.clone()));
        let (session, rx) = self
            .kernel
            .gateway()
            .connect_data(token, Source::new(source_id, kind))?;
        Ok((session, rx))
    }

    pub(crate) async fn wait_until_bots_idle(&self) {
        while self.kernel.bots().active_count() > 0 {
            tokio::task::yield_now().await;
        }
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
            args,
        }],
    }
}

pub(crate) fn concat_parts_text(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text } => Some(text.as_str()),
            Part::Blob { .. } | Part::Data { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) async fn send_text_frame(
    h: &TestHarness,
    session: &DataSession,
    idem: &str,
    text: &str,
) -> kernel::Result<()> {
    send_priority_frame(h, session, idem, text, Priority::High).await
}

pub(crate) async fn send_priority_frame(
    h: &TestHarness,
    session: &DataSession,
    idem: &str,
    text: &str,
    priority: Priority,
) -> kernel::Result<()> {
    h.kernel
        .gateway()
        .handle_client_frame(
            session,
            ClientFrame::Send {
                idempotency_key: idem.to_owned(),
                parts: vec![Part::text(text)],
                source: session.source().clone(),
                priority,
            },
        )
        .await
}
