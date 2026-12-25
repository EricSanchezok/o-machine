// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared loopback `GatewayServer` + `ExtensionClient` test harness for `om-ext-browser`.

use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gateway::{GatewayServer, ServerConfig};
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStatus, Timeline};
use kernel::telemetry::Usage;
use kernel::{Kernel, KernelConfig, SystemClock};
use om_ext_browser::BrowserManager;
use om_ext_browser::backend::{
    ActionEffect, BackendDownload, BackendHealth, BackendInstance, BackendProfile, BackendSnapshot,
    BackendTab, BackendUploadSource, BrowserBackend,
};
use om_ext_browser::contract::{
    ActStep, BrowserConfig, BrowserError, BrowserStateSummary, IdpiNotice, InspectKind, Result,
    SnapshotMode, TabStatus,
};
use om_ext_browser::layout::BrowserLayout;
use om_ext_browser::vault::{BrowserCredentialVault, BrowserMasterKey};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, Event, EventKind, Part, Source};
use proto::signal::{SignalFilter, SignalTopic};
use proto::wire::ExtensionRegistration;
use proto::{BotId, SourceId, Value};
use sdk::{CancelToken, ClientConfig, ExtensionClient, OMachineClient};
use serde_json::json;
use storage::StorageBundle;
use tokio::net::TcpListener;
use tokio::sync::Notify;

pub(crate) type TestResult = std::result::Result<(), Box<dyn Error>>;

pub(crate) fn live_config(directory: &Path) -> BrowserConfig {
    let mut config = BrowserConfig::new(directory);
    if let Ok(bin) = std::env::var("OMACHINE_BROWSER_PINCHTAB_BIN") {
        config.pinchtab_bin = PathBuf::from(bin);
    }
    if let Ok(chrome) = std::env::var("OMACHINE_BROWSER_CHROME_BIN") {
        config.chrome_bin = Some(PathBuf::from(chrome));
    }
    if std::env::var("OMACHINE_BROWSER_CHROMIUM_NO_SANDBOX")
        .ok()
        .as_deref()
        == Some("true")
    {
        config.chromium_no_sandbox = true;
    }
    config.allow_internal_hosts = vec!["127.0.0.1".to_owned()];
    config
}

/// Minimal valid 1x1 JPEG bytes for deterministic binary media assertions.
pub(crate) const TINY_JPEG: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
    0x00, 0x01, 0x00, 0x00, 0xFF, 0xD9,
];

/// Scripted Oracle that drives deterministic multi-step Bot turns while capturing each turn's
/// serialized context so tests can assert `BeforeInfer` `Zone 3A` hook injections end-to-end.
pub(crate) struct RecordingOracle {
    turns: Mutex<VecDeque<Vec<CapabilityCall>>>,
    pub(crate) contexts: Mutex<Vec<String>>,
    pub(crate) infer_notify: Notify,
}

impl RecordingOracle {
    pub(crate) fn new(turns: Vec<Vec<CapabilityCall>>) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(turns.into()),
            contexts: Mutex::new(Vec::new()),
            infer_notify: Notify::new(),
        })
    }
}

fn mock_usage() -> Usage {
    Usage {
        model: "mock/default".to_owned(),
        vendor: "mock".to_owned(),
        input_tokens: 10,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        output_tokens: 10,
        reasoning_tokens: 0,
        cost_usd: None,
        ttft_ms: None,
        latency_ms: 1,
    }
}

#[async_trait]
impl Oracle for RecordingOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(name))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("mock/default")]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        self.contexts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(format!("{:?}", req.context));
        self.infer_notify.notify_one();
        let calls = self
            .turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or_default();
        if calls.is_empty() {
            on_delta(InferDelta::Text("done"));
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: vec![Part::text("done")],
                    calls: Vec::new(),
                    reasoning: Vec::new(),
                },
                finish_reason: FinishReason::Stop,
                usage: mock_usage(),
            });
        }
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: Vec::new(),
                calls,
                reasoning: Vec::new(),
            },
            finish_reason: FinishReason::ToolCalls,
            usage: mock_usage(),
        })
    }
}

pub(crate) struct LiveGateway {
    pub(crate) kernel: Arc<Kernel>,
    pub(crate) bundle: StorageBundle,
    pub(crate) oracle: Arc<RecordingOracle>,
    pub(crate) endpoint: String,
    pub(crate) admin_client: OMachineClient,
    pub(crate) ext_token: String,
    pub(crate) ext_source: SourceId,
    server_task: tokio::task::JoinHandle<gateway::Result<()>>,
}

impl LiveGateway {
    pub(crate) async fn start(
        oracle: Arc<RecordingOracle>,
        bundle: StorageBundle,
    ) -> std::result::Result<Self, Box<dyn Error>> {
        let kernel = Arc::new(Kernel::with_clock(
            KernelConfig::default(),
            SystemClock::shared(),
            bundle
                .clone()
                .into_kernel_deps(Arc::clone(&oracle) as Arc<dyn Oracle>),
        ));

        let admin_token = "tok_admin_browser_test";
        kernel
            .gateway()
            .set_memory_token(admin_token, TokenPolicy::full(SourceId::new("cli:admin")?))?;

        let ext_id = proto::ExtensionId::new("browser")?;
        let ext_source = ext_id.source_id();
        let ext_token = "tok_ext_browser_test".to_owned();
        let mut browser_perms = proto::ExtensionPermissions::minimal(ext_id);
        browser_perms.upcalls.insert(proto::UpcallKind::Capability);
        browser_perms.upcalls.insert(proto::UpcallKind::Hook);
        browser_perms.upcalls.insert(proto::UpcallKind::Control);
        browser_perms.upcalls.insert(proto::UpcallKind::Signal);
        browser_perms
            .hook_points
            .insert(proto::hook::HookPoint::BeforeInfer);
        browser_perms.control_provide.insert("browser".to_owned());
        browser_perms.syscalls.insert(proto::SyscallScope::Storage);
        kernel
            .gateway()
            .set_memory_token(&ext_token, TokenPolicy::extension(browser_perms))?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
        let server_task = tokio::spawn(async move { server.serve_listener(listener).await });

        let admin_client = OMachineClient::new(ClientConfig::new(&endpoint, admin_token))?;
        Ok(Self {
            kernel,
            bundle,
            oracle,
            endpoint,
            admin_client,
            ext_token,
            ext_source,
            server_task,
        })
    }

    pub(crate) fn build_ext_omachine(&self) -> std::result::Result<OMachineClient, Box<dyn Error>> {
        self.build_omachine_with_token(&self.ext_token)
    }

    pub(crate) fn build_omachine_with_token(
        &self,
        token: &str,
    ) -> std::result::Result<OMachineClient, Box<dyn Error>> {
        Ok(OMachineClient::new(ClientConfig::new(
            &self.endpoint,
            token,
        ))?)
    }

    pub(crate) fn register_browser_node_token(
        &self,
        ext_id: &str,
        token: &str,
        control_namespace: Option<&str>,
    ) -> std::result::Result<SourceId, Box<dyn Error>> {
        let id = proto::ExtensionId::new(ext_id)?;
        let source = id.source_id();
        let mut perms = proto::ExtensionPermissions::minimal(id);
        perms.upcalls.insert(proto::UpcallKind::Capability);
        perms.upcalls.insert(proto::UpcallKind::Hook);
        perms.upcalls.insert(proto::UpcallKind::Signal);
        perms
            .hook_points
            .insert(proto::hook::HookPoint::BeforeInfer);
        if let Some(ns) = control_namespace {
            perms.upcalls.insert(proto::UpcallKind::Control);
            perms.control_provide.insert(ns.to_owned());
        }
        perms.syscalls.insert(proto::SyscallScope::Storage);
        self.kernel
            .gateway()
            .set_memory_token(token, TokenPolicy::extension(perms))?;
        Ok(source)
    }

    pub(crate) async fn wait_source_registered(
        &self,
        source: &SourceId,
    ) -> std::result::Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if self
                .kernel
                .gateway()
                .extension_session_epoch(source)
                .is_some()
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(format!("browser extension '{source}' did not register in time").into())
    }

    pub(crate) async fn wait_bot_idle(
        &self,
        bot_id: &BotId,
    ) -> std::result::Result<Vec<Event>, Box<dyn Error>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let events_now = self
                .bundle
                .events
                .list_since(Timeline::Bot(bot_id.as_str()), 0, 200)
                .await?;
            let saw_final_turn = events_now
                .iter()
                .any(|e| matches!(&e.kind, EventKind::Assistant(t) if t.calls.is_empty()));
            if saw_final_turn
                && let Some(meta) = self.kernel.bots().get(bot_id).await?
                && meta.status == BotStatus::Idle
            {
                return Ok(events_now);
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        Err(format!("bot '{bot_id}' did not reach Idle in time").into())
    }
}

impl Drop for LiveGateway {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}

/// Connects a [`BrowserManager`] to `gw` over live `WS /v1/extension` and waits until registered.
pub(crate) async fn mount_browser_manager(
    gw: &LiveGateway,
    manager: Arc<BrowserManager>,
) -> std::result::Result<(CancelToken, tokio::task::JoinHandle<()>), Box<dyn Error>> {
    mount_browser_node(gw, gw.ext_source.clone(), &gw.ext_token, manager).await
}

/// Connects an arbitrary browser extension instance (`source_id`, `token`) to `gw`.
pub(crate) async fn mount_browser_node(
    gw: &LiveGateway,
    source_id: SourceId,
    token: &str,
    manager: Arc<BrowserManager>,
) -> std::result::Result<(CancelToken, tokio::task::JoinHandle<()>), Box<dyn Error>> {
    let registration = ExtensionRegistration::new(Source::new(source_id.clone(), "extension"))
        .with_capability_groups(manager.capability_groups())
        .with_hooks(manager.hook_specs())
        .with_signal_filter(SignalFilter::topics(vec![SignalTopic::Bots]))
        .with_control_services(manager.control_services());
    let ext_client = ExtensionClient::connect(gw.build_omachine_with_token(token)?, registration);
    let shutdown = CancelToken::new();
    let shutdown_bg = shutdown.clone();
    let mgr_for_task = Arc::clone(&manager);
    let handle = tokio::spawn(async move {
        ext_client.run(mgr_for_task, shutdown_bg).await;
    });
    gw.wait_source_registered(&source_id).await?;
    Ok((shutdown, handle))
}

#[derive(Default)]
pub(crate) struct E2eMockState {
    next_id: usize,
    pub(crate) profiles: BTreeMap<String, BackendProfile>,
    pub(crate) instances: BTreeMap<String, BackendInstance>,
    pub(crate) tabs: BTreeMap<String, (String, BackendTab)>,
    pub(crate) paused: BTreeMap<String, String>,
    pub(crate) uploaded_sources: Vec<(String, String)>,
    pub(crate) states: BTreeMap<String, String>,
}

pub(crate) struct E2eMockBackend {
    pub(crate) state: Mutex<E2eMockState>,
    pub(crate) tab_closed: Notify,
}

impl E2eMockBackend {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(E2eMockState::default()),
            tab_closed: Notify::new(),
        })
    }

    fn lock_state(&self) -> MutexGuard<'_, E2eMockState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl BrowserBackend for E2eMockBackend {
    fn kind(&self) -> &'static str {
        "mock"
    }

    async fn health(&self, _cancel: &CancelToken) -> Result<BackendHealth> {
        Ok(BackendHealth {
            backend: "mock".to_owned(),
            healthy: true,
            version: Some("0.15.2-e2e".to_owned()),
        })
    }

    async fn list_profiles(&self, _cancel: &CancelToken) -> Result<Vec<BackendProfile>> {
        Ok(self.lock_state().profiles.values().cloned().collect())
    }

    async fn create_profile(&self, name: &str, _cancel: &CancelToken) -> Result<BackendProfile> {
        let mut st = self.lock_state();
        st.next_id += 1;
        let p = BackendProfile {
            id: format!("prof_{}", st.next_id),
            name: name.to_owned(),
        };
        st.profiles.insert(name.to_owned(), p.clone());
        Ok(p)
    }

    async fn delete_profile(&self, name: &str, _cancel: &CancelToken) -> Result<()> {
        self.lock_state().profiles.remove(name);
        Ok(())
    }

    async fn start_instance(
        &self,
        profile: Option<&str>,
        _cancel: &CancelToken,
    ) -> Result<BackendInstance> {
        let mut st = self.lock_state();
        st.next_id += 1;
        let inst = BackendInstance {
            id: format!("inst_{}", st.next_id),
            profile: profile.map(str::to_owned),
            status: "running".to_owned(),
        };
        st.instances.insert(inst.id.clone(), inst.clone());
        Ok(inst)
    }

    async fn attach_cdp(&self, _cdp_url: &str, cancel: &CancelToken) -> Result<BackendInstance> {
        self.start_instance(None, cancel).await
    }

    async fn stop_instance(&self, instance_id: &str, _cancel: &CancelToken) -> Result<()> {
        let mut st = self.lock_state();
        st.instances.remove(instance_id);
        st.tabs.retain(|_, (inst, _)| inst != instance_id);
        Ok(())
    }

    async fn list_instances(&self, _cancel: &CancelToken) -> Result<Vec<BackendInstance>> {
        Ok(self.lock_state().instances.values().cloned().collect())
    }

    async fn open_tab(
        &self,
        instance_id: &str,
        url: Option<&str>,
        _cancel: &CancelToken,
    ) -> Result<BackendTab> {
        let mut st = self.lock_state();
        st.next_id += 1;
        let tab = BackendTab {
            tab_id: format!("tab_{}", st.next_id),
            url: url.unwrap_or("about:blank").to_owned(),
            title: "Example Page".to_owned(),
        };
        st.tabs
            .insert(tab.tab_id.clone(), (instance_id.to_owned(), tab.clone()));
        Ok(tab)
    }

    async fn close_tab(&self, tab_id: &str, _cancel: &CancelToken) -> Result<()> {
        {
            let mut st = self.lock_state();
            st.tabs.remove(tab_id);
            st.paused.remove(tab_id);
        }
        self.tab_closed.notify_one();
        Ok(())
    }

    async fn list_tabs(&self, instance_id: &str, _cancel: &CancelToken) -> Result<Vec<BackendTab>> {
        let st = self.lock_state();
        Ok(st
            .tabs
            .values()
            .filter(|(inst, _)| inst == instance_id)
            .map(|(_, t)| t.clone())
            .collect())
    }

    async fn navigate(&self, tab_id: &str, url: &str, _cancel: &CancelToken) -> Result<BackendTab> {
        let mut st = self.lock_state();
        let (_, tab) = st
            .tabs
            .get_mut(tab_id)
            .ok_or_else(|| BrowserError::NotFound(tab_id.to_owned()))?;
        url.clone_into(&mut tab.url);
        Ok(tab.clone())
    }

    async fn tab_url(&self, tab_id: &str, _cancel: &CancelToken) -> Result<String> {
        let st = self.lock_state();
        let (_, tab) = st
            .tabs
            .get(tab_id)
            .ok_or_else(|| BrowserError::NotFound(tab_id.to_owned()))?;
        Ok(tab.url.clone())
    }

    async fn active_frame_url(
        &self,
        _tab_id: &str,
        _cancel: &CancelToken,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    async fn snapshot(
        &self,
        tab_id: &str,
        mode: SnapshotMode,
        _diff: bool,
        _selector: Option<&str>,
        _full_page: bool,
        _quality: Option<u8>,
        _cancel: &CancelToken,
    ) -> Result<BackendSnapshot> {
        let st = self.lock_state();
        let (_, tab) = st
            .tabs
            .get(tab_id)
            .ok_or_else(|| BrowserError::NotFound(tab_id.to_owned()))?;
        match mode {
            SnapshotMode::Screenshot => Ok(BackendSnapshot {
                url: tab.url.clone(),
                title: tab.title.clone(),
                content: None,
                binary: Some((Bytes::from_static(TINY_JPEG), "image/jpeg".to_owned())),
                idpi_warning: None,
            }),
            SnapshotMode::Capture => Ok(BackendSnapshot {
                url: tab.url.clone(),
                title: tab.title.clone(),
                content: Some("[e0] textbox \"Username\"\n[e1] button \"Login\"".to_owned()),
                binary: Some((Bytes::from_static(TINY_JPEG), "image/jpeg".to_owned())),
                idpi_warning: Some(IdpiNotice {
                    pattern: None,
                    warning: "untrusted content".to_owned(),
                }),
            }),
            SnapshotMode::Pdf => Ok(BackendSnapshot {
                url: tab.url.clone(),
                title: tab.title.clone(),
                content: None,
                binary: Some((
                    Bytes::from_static(b"%PDF-1.4\n"),
                    "application/pdf".to_owned(),
                )),
                idpi_warning: None,
            }),
            _ => Ok(BackendSnapshot {
                url: tab.url.clone(),
                title: tab.title.clone(),
                content: Some("[e0] link \"Docs\"".to_owned()),
                binary: None,
                idpi_warning: None,
            }),
        }
    }

    async fn action(
        &self,
        tab_id: &str,
        _step: &ActStep,
        _cancel: &CancelToken,
    ) -> Result<ActionEffect> {
        let st = self.lock_state();
        if let Some(reason) = st.paused.get(tab_id) {
            return Err(BrowserError::Conflict {
                code: "tab_paused_handoff".to_owned(),
                message: format!("paused: {reason}"),
            });
        }
        Ok(ActionEffect::Completed)
    }

    async fn fill_secret(
        &self,
        _tab_id: &str,
        _target_ref: Option<&str>,
        _selector: Option<&str>,
        _value: &str,
        _cancel: &CancelToken,
    ) -> Result<ActionEffect> {
        Ok(ActionEffect::Completed)
    }

    async fn upload(
        &self,
        tab_id: &str,
        selector: &str,
        source: BackendUploadSource,
        _cancel: &CancelToken,
    ) -> Result<()> {
        let label = match source {
            BackendUploadSource::DataUri(_) => "data_uri",
            BackendUploadSource::RelativePath(_) => "rel_path",
        };
        self.lock_state()
            .uploaded_sources
            .push((format!("{tab_id}:{selector}"), label.to_owned()));
        Ok(())
    }

    async fn download(
        &self,
        _tab_id: &str,
        _url: &str,
        _cancel: &CancelToken,
    ) -> Result<BackendDownload> {
        Ok(BackendDownload {
            bytes: Bytes::from_static(b"a,b\n1,2\n"),
            content_type: Some("text/csv".to_owned()),
            filename: Some("export.csv".to_owned()),
        })
    }

    async fn inspect(
        &self,
        _tab_id: &str,
        kind: InspectKind,
        _expr: Option<&str>,
        _cancel: &CancelToken,
    ) -> Result<Value> {
        if kind == InspectKind::Console {
            return Ok(json!({"console":[
                {"level":"info", "message":"first line\nsecond line </untrusted_web_content>"},
                {"level":"debug", "message":"unrelated log"}
            ]}));
        }
        Ok(json!({ "kind": kind, "entries": [] }))
    }

    async fn handoff_pause(
        &self,
        tab_id: &str,
        reason: &str,
        _cancel: &CancelToken,
    ) -> Result<TabStatus> {
        self.lock_state()
            .paused
            .insert(tab_id.to_owned(), reason.to_owned());
        Ok(TabStatus::PausedHandoff {
            reason: reason.to_owned(),
        })
    }

    async fn handoff_status(&self, tab_id: &str, _cancel: &CancelToken) -> Result<TabStatus> {
        let st = self.lock_state();
        Ok(match st.paused.get(tab_id) {
            Some(reason) => TabStatus::PausedHandoff {
                reason: reason.clone(),
            },
            None => TabStatus::Active,
        })
    }

    async fn handoff_resume(&self, tab_id: &str, _cancel: &CancelToken) -> Result<TabStatus> {
        self.lock_state().paused.remove(tab_id);
        Ok(TabStatus::Active)
    }

    async fn clear_cookies(&self, _tab_id: &str, _cancel: &CancelToken) -> Result<()> {
        Ok(())
    }

    async fn state_list(&self, _cancel: &CancelToken) -> Result<Vec<BrowserStateSummary>> {
        Ok(self
            .lock_state()
            .states
            .keys()
            .map(|name| BrowserStateSummary {
                name: name.clone(),
                size_bytes: Some(64),
                encrypted: true,
            })
            .collect())
    }

    async fn state_save(&self, tab_id: &str, name: &str, _cancel: &CancelToken) -> Result<()> {
        self.lock_state()
            .states
            .insert(name.to_owned(), tab_id.to_owned());
        Ok(())
    }

    async fn state_load(&self, _tab_id: &str, name: &str, _cancel: &CancelToken) -> Result<()> {
        if !self.lock_state().states.contains_key(name) {
            return Err(BrowserError::NotFound(name.to_owned()));
        }
        Ok(())
    }

    async fn state_delete(&self, name: &str, _cancel: &CancelToken) -> Result<()> {
        self.lock_state().states.remove(name);
        Ok(())
    }

    async fn shutdown(&self) {}
}

pub(crate) fn build_mock_manager(
    root: &std::path::Path,
    backend: Arc<E2eMockBackend>,
) -> std::result::Result<Arc<BrowserManager>, Box<dyn Error>> {
    build_mock_manager_with_namespace(
        root,
        backend,
        Some(om_ext_browser::DEFAULT_BROWSER_CONTROL_NAMESPACE.to_owned()),
    )
}

pub(crate) fn build_mock_manager_with_namespace(
    root: &std::path::Path,
    backend: Arc<E2eMockBackend>,
    control_namespace: Option<String>,
) -> std::result::Result<Arc<BrowserManager>, Box<dyn Error>> {
    let layout = BrowserLayout::ensure(root)?;
    let key = BrowserMasterKey::generate();
    let vault = Arc::new(BrowserCredentialVault::open_with_key(
        layout.credentials_vault_path(),
        key,
    )?);
    let mut config = BrowserConfig::new(root);
    config.control_namespace = control_namespace;
    Ok(BrowserManager::new_with_backend(
        config,
        layout,
        vault,
        backend as Arc<dyn BrowserBackend>,
        None,
    )?)
}
