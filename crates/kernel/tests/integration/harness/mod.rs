// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared `TestHarness` and compact frame/turn builders for `kernel` integration suites.

pub(crate) mod oracle;
pub(crate) mod stores;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kernel::capability::{Capability, InvokeContext};
use kernel::gateway::{DataSession, TokenPolicy};
use kernel::oracle::Oracle;
use kernel::store::{BlobStore, BotStore, EventStore, SecretStore, StateStore};
use kernel::telemetry::Telemetry;
use kernel::{Clock, Kernel, KernelConfig, KernelDeps, ManualClock};
use proto::capability::{CapabilityCall, CapabilitySpec};
use proto::event::{AssistantTurn, Part, Priority, Source};
use proto::wire::{ControlRequest, ControlResponse, DataClientFrame, DataServerFrame};
use proto::{SourceId, Value};
use tokio::sync::mpsc;

pub(crate) use oracle::{ScriptedOracle, ScriptedStep};
pub(crate) use stores::{
    TestBlobStore, TestBotStore, TestEventStore, TestSecretStore, TestStateStore, TestTelemetry,
};

pub(crate) struct TestHarness {
    pub(crate) kernel: Arc<Kernel>,
    pub(crate) clock: Arc<ManualClock>,
    pub(crate) events: Arc<TestEventStore>,
    pub(crate) bots: Arc<TestBotStore>,
    pub(crate) state: Arc<TestStateStore>,
    pub(crate) blobs: Arc<TestBlobStore>,
    pub(crate) secrets: Arc<TestSecretStore>,
    pub(crate) telemetry: Arc<TestTelemetry>,
    pub(crate) oracle: Arc<ScriptedOracle>,
}

impl TestHarness {
    pub(crate) fn default_config() -> KernelConfig {
        KernelConfig {
            default_model: "foreground".to_owned(),
            bot_model: Some("bot".to_owned()),
            utility_model: Some("utility".to_owned()),
            ..KernelConfig::default()
        }
    }

    pub(crate) fn new() -> Self {
        Self::with_config(Self::default_config())
    }

    pub(crate) fn with_config(config: KernelConfig) -> Self {
        let bots = Arc::new(TestBotStore::default());
        Self::with_custom_bot_store_and_inner(config, Arc::clone(&bots), bots)
    }

    pub(crate) fn with_custom_bot_store(config: KernelConfig, bots: Arc<dyn BotStore>) -> Self {
        Self::with_custom_bot_store_and_inner(config, Arc::new(TestBotStore::default()), bots)
    }

    fn with_custom_bot_store_and_inner(
        config: KernelConfig,
        inner_bots: Arc<TestBotStore>,
        bots: Arc<dyn BotStore>,
    ) -> Self {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let blobs = Arc::new(TestBlobStore::new(Arc::clone(&clock) as Arc<dyn Clock>));
        let events = Arc::new(TestEventStore::new(
            Arc::clone(&blobs),
            Arc::clone(&clock) as Arc<dyn Clock>,
        ));
        let state = Arc::new(TestStateStore::default());
        let secrets = Arc::new(TestSecretStore::default());
        let telemetry = Arc::new(TestTelemetry::default());
        let oracle = Arc::new(ScriptedOracle::default());

        let kernel = Arc::new(Kernel::with_clock(
            config,
            Arc::clone(&clock) as Arc<dyn Clock>,
            KernelDeps {
                events: Arc::clone(&events) as Arc<dyn EventStore>,
                bots,
                state: Arc::clone(&state) as Arc<dyn StateStore>,
                blobs: Arc::clone(&blobs) as Arc<dyn BlobStore>,
                secrets: Some(Arc::clone(&secrets) as Arc<dyn SecretStore>),
                oracle: Arc::clone(&oracle) as Arc<dyn Oracle>,
                telemetry: Arc::clone(&telemetry) as Arc<dyn Telemetry>,
            },
        ));

        Self {
            kernel,
            clock,
            events,
            bots: inner_bots,
            state,
            blobs,
            secrets,
            telemetry,
            oracle,
        }
    }

    pub(crate) fn connect_channel(
        &self,
        sid: &str,
        kind: &str,
        token: &str,
    ) -> Result<(DataSession, mpsc::Receiver<DataServerFrame>), Box<dyn std::error::Error>> {
        let source_id = SourceId::new(sid)?;
        self.kernel
            .gateway()
            .set_memory_token(token, TokenPolicy::data_only(source_id.clone()))?;
        let (session, rx) = self
            .kernel
            .gateway()
            .connect_data(token, Source::new(source_id, kind))?;
        Ok((session, rx))
    }

    pub(crate) async fn wait_until_bots_idle(&self) {
        let idle = tokio::time::timeout(Duration::from_secs(10), async {
            while self.kernel.bots().active_count() > 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        assert!(
            idle.is_ok(),
            "timed out after 10s waiting for {} active bot(s) to become idle",
            self.kernel.bots().active_count()
        );
    }

    pub(crate) async fn control(&self, token: &str, op: &str, payload: Value) -> ControlResponse {
        control_on(self.kernel.gateway(), token, op, payload).await
    }
}

pub(crate) async fn control_on(
    gw: &kernel::gateway::Gateway,
    token: &str,
    op: &str,
    payload: Value,
) -> ControlResponse {
    gw.handle_control(
        token,
        ControlRequest {
            op: op.to_owned(),
            payload,
            parent_call_id: None,
            parent_signal_id: None,
        },
        &kernel::CancelToken::new(),
    )
    .await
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

    async fn invoke(
        &self,
        _args: Value,
        _ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        Ok(kernel::capability::CapabilityOutput::text(
            self.output.clone(),
        ))
    }
}

pub(crate) fn drain_channel(rx: &mut mpsc::Receiver<DataServerFrame>) -> Vec<DataServerFrame> {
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
        calls: vec![CapabilityCall::new(call_id, name, args)],
    }
}

pub(crate) fn concat_parts_text(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(Part::as_text)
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
        .handle_data_frame(
            session,
            DataClientFrame::Send {
                idempotency_key: idem.to_owned(),
                parts: vec![Part::text(text)],
                priority,
                reply_to: None,
                meta: proto::Map::new(),
            },
        )
        .await
}
