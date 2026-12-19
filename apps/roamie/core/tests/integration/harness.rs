// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A loopback gateway with isolated storage. Only scripted voice scenarios start Foreground.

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

pub(super) async fn run_gateway<F>(
    oracle: Option<Arc<dyn Oracle>>,
    scenario: impl FnOnce(OMachineClient, SessionId) -> F,
) -> TestResult
where
    F: Future<Output = TestResult>,
{
    let start_foreground = oracle.is_some();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let dependencies = StorageBundle::in_memory()
        .into_kernel_deps(oracle.unwrap_or_else(|| Arc::new(NoInference)));
    let kernel = Arc::new(Kernel::new(KernelConfig::default(), dependencies));
    let source_id = SourceId::new("mobile:loopback")?;
    let credential = "roamie-loopback-fixture";
    kernel
        .gateway()
        .set_memory_token(credential, TokenPolicy::data_only(source_id.clone()))?;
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
