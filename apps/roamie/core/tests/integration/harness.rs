// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A loopback gateway with isolated storage. Only scenarios with a scripted Oracle start Foreground.

use o_machine_roamie_core::contract::{
    connection::{AuthenticationState, ConnectionState, SessionEnvironment},
    lifecycle::{ApplicationState, DeviceCapabilities, NetworkState},
};
use std::{future::Future, sync::Arc, time::Duration};

use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::{
    CancelToken, Kernel, KernelConfig,
    oracle::{InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle},
    store::BlobStore,
};
use o_machine_roamie_core::contract::{
    identifiers::SessionGeneration,
    machine::{ChannelIdentity, SessionId},
};
use proto::{SourceId, TokenPolicy};
use sdk::{ClientConfig, OMachineClient};
use storage::StorageBundle;
use tokio::net::TcpListener;

pub(super) type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct NoInference;

#[async_trait]
impl Oracle for NoInference {
    fn model(&self, _: &str) -> Option<ModelSpec> {
        None
    }
    fn models(&self) -> Vec<ModelSpec> {
        Vec::new()
    }
    async fn infer(
        &self,
        _: InferRequest<'_>,
        _: &dyn BlobStore,
        _: &CancelToken,
        _: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        panic!("the data-plane fixture must never run inference")
    }
}

pub(super) async fn with_gateway<F>(
    scenario: impl FnOnce(OMachineClient, SessionId) -> F,
) -> TestResult
where
    F: Future<Output = TestResult>,
{
    run_gateway(None, scenario).await
}

pub(super) fn online() -> SessionEnvironment {
    SessionEnvironment {
        application: ApplicationState::Foreground,
        network: NetworkState::Online,
        authentication: AuthenticationState::Authenticated,
        planes: proto::PlaneAccess::DATA_ONLY,
        data: ConnectionState::Connected,
        signal: ConnectionState::Disconnected,
        device: DeviceCapabilities::default(),
    }
}

pub(super) struct Loopback {
    pub listener: TcpListener,
    pub events: Arc<dyn kernel::store::EventStore>,
    pub kernel: Arc<Kernel>,
    pub client: OMachineClient,
    pub session: SessionId,
}

impl Loopback {
    pub(super) async fn new(oracle: Option<Arc<dyn Oracle>>) -> TestResult<Self> {
        Self::with_clock(oracle, kernel::SystemClock::shared()).await
    }

    pub(super) async fn with_clock(
        oracle: Option<Arc<dyn Oracle>>,
        clock: Arc<dyn kernel::Clock>,
    ) -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let storage = StorageBundle::in_memory();
        let events = Arc::clone(&storage.events);
        let dependencies =
            storage.into_kernel_deps(oracle.unwrap_or_else(|| Arc::new(NoInference)));
        let kernel = Arc::new(Kernel::with_clock(
            KernelConfig::default(),
            clock,
            dependencies,
        ));
        let source_id = SourceId::new("mobile:loopback")?;
        let credential = "roamie-loopback-fixture";
        kernel
            .gateway()
            .set_memory_token(credential, TokenPolicy::data_only(source_id.clone()))?;
        kernel.gateway().set_memory_token(
            "roamie-operator-fixture",
            TokenPolicy::full(SourceId::new("test:operator")?),
        )?;
        let machine_id = kernel
            .gateway()
            .init_ephemeral_identity(None, None, vec![endpoint.clone()])
            .await?;
        let mut config = ClientConfig::new(endpoint, credential);
        config.expected_machine_id = Some(machine_id.clone());
        let client = OMachineClient::new(config)?;
        let session = SessionId {
            channel: ChannelIdentity {
                machine_id,
                source_id,
            },
            generation: SessionGeneration::new(1)?,
        };
        Ok(Self {
            listener,
            events,
            kernel,
            client,
            session,
        })
    }
}

pub(super) async fn run_gateway<F>(
    oracle: Option<Arc<dyn Oracle>>,
    scenario: impl FnOnce(OMachineClient, SessionId) -> F,
) -> TestResult
where
    F: Future<Output = TestResult>,
{
    let start_foreground = oracle.is_some();
    let Loopback {
        listener,
        kernel,
        client,
        session,
        ..
    } = Loopback::new(oracle).await?;
    let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
    // Both futures share a lifetime. Even an early assertion or timeout drops the listener.
    tokio::select! {
        result = Box::pin(kernel.run()), if start_foreground => {
            result?;
            Err("foreground stopped early".into())
        },
        result = server.serve_listener(listener) => { result?; Err("gateway stopped early".into()) },
        result = tokio::time::timeout(Duration::from_secs(10), scenario(client, session)) => result?,
    }
}

use o_machine_roamie_core::storage::{SecretBytes, SecretVault, VaultError, VaultSlot};

use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
pub(crate) struct DeviceVault {
    pub(crate) locked: AtomicBool,
    items: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl DeviceVault {
    /// Seed the same protected slot as a previously registered mobile host.
    pub(crate) fn install_push_route(
        &self,
        instance: &str,
        owner: &str,
        origin: &str,
    ) -> TestResult {
        use serde_json::json;

        let test_value = "A".repeat(43);
        let installation = json!({
            "version": 1, "secret":test_value,
            "broker":{"namespace":"push","owner":owner,"origin":origin},
            "preferences":{"replies":true,"followed_bots":[]},
            "active":{
                "grant":{"registration":"A".repeat(22),"sender":test_value},
                "administrator":test_value,"hint_key":test_value,"provider":"fcm",
                "language":"en","address_fingerprint":vec![0;32],"challenge_until":1,
                "confirmed_until":i64::MAX,"registered_until":i64::MAX
            }
        });
        self.unlocked()?.insert(
            format!("roamie-v1-{instance}-push"),
            serde_json::to_vec(&installation)?,
        );
        Ok(())
    }

    pub(crate) fn unlocked(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, BTreeMap<String, Vec<u8>>>, VaultError> {
        if self.locked.load(Ordering::Relaxed) {
            return Err(VaultError::Locked);
        }
        self.items.lock().map_err(|_| VaultError::Unavailable)
    }
}

impl SecretVault for DeviceVault {
    fn read(&self, slot: &VaultSlot) -> Result<Option<SecretBytes>, VaultError> {
        self.unlocked()?
            .get(slot.account())
            .cloned()
            .map(SecretBytes::new)
            .transpose()
    }
    fn replace(&self, slot: &VaultSlot, secret: &SecretBytes) -> Result<(), VaultError> {
        self.unlocked()?
            .insert(slot.account().into(), secret.expose().to_vec());
        Ok(())
    }
    fn delete(&self, slot: &VaultSlot) -> Result<(), VaultError> {
        self.unlocked()?.remove(slot.account());
        Ok(())
    }
}
