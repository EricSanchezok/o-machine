// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Headless daemon lifecycle (`ServerDaemon`): validates config & [`ServerLayout`], binds TCP,
//! mounts the `0600` [`Keystore`] inside `identity/` via [`kernel::gateway::IdentitySink`],
//! runs [`crate::assembly`] wiring, applies [`StartupPairingPolicy`], and handles `SIGINT`/`SIGTERM`
//! graceful draining.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gateway::GatewayServer;
use kernel::gateway::{ControlNamespace, IdentitySink, PairingPolicy};
use kernel::identity::{RecoveryKey, SigningKeySecret};
use kernel::oracle::Oracle;
use kernel::{Clock, Kernel, KernelError, StoreErrorKind, SystemClock};
use mcp::{MCP_CONTROL_NAMESPACE, McpManager, McpManagerConfig};
use proto::identity::{IdentityLog, PairingTicket, PairingTicketSummary, SignedIdentityProfile};
use proto::{EXT_CONTROL_NAMESPACE, MachineId};
use storage::{FsSecretStore, StorageBundle};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::assembly::{
    PreflightReport, assemble_oracle, assemble_storage, preflight_for_custom_oracle,
};
use crate::config::DaemonConfig;
use crate::error::{Result, ServerError};
use crate::extensions::{ExtensionHost, ExtensionHostConfig};
use crate::keystore::Keystore;
use crate::layout::{InstanceLock, ServerLayout};

/// Controls whether [`ServerDaemon::start`] mints a single-use open peer pairing ticket on startup.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum StartupPairingPolicy {
    /// Mint an open peer ticket automatically when zero paired tokens exist after recovery.
    #[default]
    AutoIfNoTokens,
    /// Always mint a fresh single-use open peer ticket on startup.
    Always,
    /// Never mint a startup pairing ticket automatically (for pre-provisioned automation or tests).
    Never,
}

/// Single-use open peer pairing ticket emitted during startup for onboarding a device.
#[derive(Debug, Clone)]
pub struct StartupPairing {
    /// Non-secret summary metadata (`ticket_id`, granted planes, expiration).
    pub summary: PairingTicketSummary,
    /// Structured single-use pairing ticket.
    pub ticket: PairingTicket,
    /// Compact `om://p/<base64url>` URI ready for terminal QR rendering or copy-paste.
    pub uri: String,
}

/// Launch parameters for [`ServerDaemon::start`].
pub struct DaemonStartOptions {
    /// Host root directory (`~/.o-machine-server` or `--data-dir`) hosting `identity/`, `data/`, `logs/`, and `workspace/`.
    pub data_dir: PathBuf,
    /// Resolved and validated [`DaemonConfig`].
    pub config: DaemonConfig,
    /// Controls automatic or explicit startup pairing QR ticket minting.
    pub startup_pairing: StartupPairingPolicy,
    /// Optional explicit `Oracle` implementation override (used by deterministic integration tests).
    pub oracle_override: Option<Arc<dyn Oracle>>,
}

/// Active running headless O-Machine daemon handle.
pub struct ServerDaemon {
    layout: ServerLayout,
    _instance_lock: InstanceLock,
    storage: StorageBundle,
    addr: SocketAddr,
    machine_id: MachineId,
    shutdown_timeout: Duration,
    preflight: PreflightReport,
    kernel: Arc<Kernel>,
    extensions: Arc<ExtensionHost>,
    mcp: Arc<McpManager>,
    gateway_server: GatewayServer,
    startup_pairing: Option<StartupPairing>,
    generated_recovery_key: Option<RecoveryKey>,
    kernel_task: Option<JoinHandle<kernel::Result<()>>>,
    server_task: Option<JoinHandle<gateway::Result<()>>>,
}

impl ServerDaemon {
    /// Validates `opts.config` and [`ServerLayout`], acquires the exclusive [`InstanceLock`],
    /// binds TCP, loads/initializes `identity/` [`Keystore`], assembles storage + oracle + kernel
    /// + gateway, runs recovery, and spawns background service loops.
    pub async fn start(opts: DaemonStartOptions) -> Result<Self> {
        opts.config.validate()?;
        let layout = ServerLayout::from_config(&opts.data_dir, &opts.config)?;
        layout.ensure_directories(opts.config.logging.file.enabled)?;
        let instance_lock = InstanceLock::acquire(&layout.instance_lock_path())?;
        Self::start_with_lock(opts, layout, instance_lock, None).await
    }

    /// Starts [`ServerDaemon`] using a pre-validated [`ServerLayout`] and already-held
    /// [`InstanceLock`] (used by `oms serve` to lock before opening rolling log files and to pass
    /// an explicit `--config` path into host migrations).
    pub async fn start_with_lock(
        opts: DaemonStartOptions,
        layout: ServerLayout,
        instance_lock: InstanceLock,
        explicit_config_path: Option<&Path>,
    ) -> Result<Self> {
        opts.config.validate()?;
        layout.ensure_directories(opts.config.logging.file.enabled)?;
        let _migration_report =
            crate::migrate::prepare_server_data_dir(&layout, explicit_config_path)?;

        let bind_str = opts.config.server.bind.as_str();
        let listener = TcpListener::bind(bind_str).await.map_err(|err| {
            ServerError::Config(format!("failed to bind TCP listener '{bind_str}': {err}"))
        })?;
        let addr = listener.local_addr()?;

        let advertised = resolve_advertised_endpoints(&opts.config, addr);
        let clock = SystemClock::shared();
        let keystore = Keystore::from_layout(&layout);
        let outcome = keystore.load_or_init(clock.now_ms(), advertised.clone())?;

        let (oracle_impl, preflight) = resolve_oracle(&opts.config, &layout, opts.oracle_override)?;
        let secret_store = Arc::new(FsSecretStore::open(layout.secrets_dir())?);
        let storage = assemble_storage(&opts.config.storage, &layout, Arc::clone(&clock))
            .await?
            .with_secrets(secret_store);
        let deps = storage.clone().into_kernel_deps(oracle_impl);
        let kernel = Arc::new(Kernel::with_clock(
            opts.config.to_kernel_config(),
            Arc::clone(&clock),
            deps,
        ));

        kernel
            .gateway()
            .set_identity_sink(Arc::new(KeystoreIdentitySink { keystore }));
        let machine_id = kernel
            .gateway()
            .install_identity(
                outcome.identity.log,
                outcome.identity.profile,
                outcome.identity.signing_key,
            )
            .await?;
        let _ = kernel.recover().await?;

        let extensions =
            mount_extension_host(&kernel, &storage, &layout, addr, Arc::clone(&clock))?;

        let mcp_env = crate::env::build_mcp_env_snapshot(&layout.secrets_env_path())?;
        let mcp = Arc::new(McpManager::new(
            Arc::clone(kernel.capabilities()),
            Arc::clone(&storage.state),
            clock as Arc<dyn Clock>,
            McpManagerConfig {
                mcp_dir: layout.mcp_dir().to_path_buf(),
                workspace_dir: layout.workspace_dir().to_path_buf(),
                env: mcp_env,
            },
        )?);
        let mcp_ctrl: Arc<dyn ControlNamespace> = Arc::clone(&mcp) as Arc<dyn ControlNamespace>;
        kernel
            .gateway()
            .register_control_namespace(MCP_CONTROL_NAMESPACE, mcp_ctrl)?;
        let _ = mcp.recover().await?;

        let startup_pairing =
            maybe_mint_startup_pairing(&kernel, opts.startup_pairing, advertised).await?;

        let gateway_server =
            GatewayServer::new(Arc::clone(&kernel), opts.config.to_gateway_server_config());
        let kernel_runner = Arc::clone(&kernel);
        let kernel_task = tokio::spawn(async move { kernel_runner.run().await });
        let server_handle = gateway_server.clone();
        let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });
        // Recover local extensions AFTER the gateway listener is accepting `/v1/extension` sockets.
        let _ = extensions.recover().await?;

        let shutdown_timeout = Duration::from_secs(opts.config.server.shutdown_timeout_secs);
        info!(
            %addr,
            %machine_id,
            storage = preflight.storage_backend,
            workspace = %layout.workspace_dir().display(),
            "o-machine-server listening"
        );

        Ok(Self {
            layout,
            _instance_lock: instance_lock,
            storage,
            addr,
            machine_id,
            shutdown_timeout,
            preflight,
            kernel,
            extensions,
            mcp,
            gateway_server,
            startup_pairing,
            generated_recovery_key: outcome.recovery_key,
            kernel_task: Some(kernel_task),
            server_task: Some(server_task),
        })
    }

    /// Returns the partitioned host [`ServerLayout`] (including isolated `workspace_dir()`).
    #[inline]
    #[must_use]
    pub const fn layout(&self) -> &ServerLayout {
        &self.layout
    }

    /// Returns the bound local TCP socket address.
    #[inline]
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the canonical HTTP base URL for this bound socket (`http://<addr>`).
    #[must_use]
    pub fn local_http_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Returns the server's immutable cryptographic [`MachineId`].
    #[inline]
    #[must_use]
    pub const fn machine_id(&self) -> &MachineId {
        &self.machine_id
    }

    /// Returns the startup [`PreflightReport`] diagnostics.
    #[inline]
    #[must_use]
    pub const fn preflight(&self) -> &PreflightReport {
        &self.preflight
    }

    /// Returns the running [`Kernel`] handle.
    #[inline]
    #[must_use]
    pub fn kernel(&self) -> &Arc<Kernel> {
        &self.kernel
    }

    /// Returns the running [`ExtensionHost`] handle supervising local out-of-process extensions.
    #[inline]
    #[must_use]
    pub fn extensions(&self) -> &Arc<ExtensionHost> {
        &self.extensions
    }

    /// Returns the running [`McpManager`] extension handle.
    #[inline]
    #[must_use]
    pub fn mcp(&self) -> &Arc<McpManager> {
        &self.mcp
    }

    /// Returns the open peer startup pairing ticket if one was minted during startup.
    #[inline]
    #[must_use]
    pub const fn startup_pairing(&self) -> Option<&StartupPairing> {
        self.startup_pairing.as_ref()
    }

    /// Takes the one-time offline [`RecoveryKey`] if a fresh identity was generated during startup.
    pub fn take_generated_recovery_key(&mut self) -> Option<RecoveryKey> {
        self.generated_recovery_key.take()
    }

    /// Blocks until `SIGINT` or `SIGTERM` arrives, then performs coordinated graceful draining.
    pub async fn wait_for_shutdown_signal(self) -> Result<()> {
        wait_os_shutdown_signal().await;
        info!("shutdown signal received; draining gateway sessions and kernel");
        self.shutdown().await
    }

    /// Gracefully drains active WebSocket sessions (`Close(1001)`), shuts down the microkernel,
    /// and flushes/checkpoints durable storage before releasing `oms.lock`.
    pub async fn shutdown(mut self) -> Result<()> {
        let mut first_err: Option<ServerError> = None;

        let _ = self
            .kernel
            .gateway()
            .unregister_control_namespace(EXT_CONTROL_NAMESPACE);
        self.extensions.shutdown().await;

        self.gateway_server.shutdown();
        if let Some(mut task) = self.server_task.take() {
            match tokio::time::timeout(self.shutdown_timeout, &mut task).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(err))) => {
                    first_err.get_or_insert(ServerError::Gateway(err));
                }
                Ok(Err(join_err)) => {
                    first_err.get_or_insert(ServerError::Config(format!(
                        "gateway server task panicked during shutdown: {join_err}"
                    )));
                }
                Err(_) => {
                    warn!(
                        timeout_secs = self.shutdown_timeout.as_secs(),
                        "gateway server did not drain within shutdown timeout; aborting"
                    );
                    task.abort();
                    let _ = task.await;
                }
            }
        }

        let _ = self
            .kernel
            .gateway()
            .unregister_control_namespace(MCP_CONTROL_NAMESPACE);
        self.mcp.shutdown().await;

        self.kernel.shutdown();
        if let Some(mut task) = self.kernel_task.take() {
            match tokio::time::timeout(self.shutdown_timeout, &mut task).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(err))) => {
                    first_err.get_or_insert(ServerError::Kernel(err));
                }
                Ok(Err(join_err)) => {
                    first_err.get_or_insert(ServerError::Config(format!(
                        "kernel task panicked during shutdown: {join_err}"
                    )));
                }
                Err(_) => {
                    warn!(
                        timeout_secs = self.shutdown_timeout.as_secs(),
                        "kernel did not drain within shutdown timeout; aborting"
                    );
                    task.abort();
                    let _ = task.await;
                }
            }
        }

        if let Err(err) = self.storage.shutdown().await {
            warn!(error = %err, "failed to flush/checkpoint storage during shutdown");
            first_err.get_or_insert(ServerError::Config(format!(
                "storage shutdown failed: {err}"
            )));
        }

        if let Some(err) = first_err {
            return Err(err);
        }
        info!(machine_id = %self.machine_id, "o-machine-server shutdown complete");
        Ok(())
    }
}

struct KeystoreIdentitySink {
    keystore: Keystore,
}

#[async_trait]
impl IdentitySink for KeystoreIdentitySink {
    async fn persist_profile(&self, profile: &SignedIdentityProfile) -> kernel::Result<()> {
        let keystore = self.keystore.clone();
        let profile = profile.clone();
        tokio::task::spawn_blocking(move || keystore.persist_profile(&profile))
            .await
            .map_err(|err| KernelError::Store {
                kind: StoreErrorKind::Internal,
                message: format!("identity keystore task failed: {err}"),
            })?
            .map_err(|err| KernelError::Store {
                kind: StoreErrorKind::Internal,
                message: err.to_string(),
            })
    }

    async fn persist_rotation(
        &self,
        log: &IdentityLog,
        profile: &SignedIdentityProfile,
        signing_key: &SigningKeySecret,
    ) -> kernel::Result<()> {
        let keystore = self.keystore.clone();
        let log = log.clone();
        let profile = profile.clone();
        let signing_key = SigningKeySecret::from_bytes(*signing_key.as_bytes());
        tokio::task::spawn_blocking(move || keystore.persist_rotation(&log, &profile, &signing_key))
            .await
            .map_err(|err| KernelError::Store {
                kind: StoreErrorKind::Internal,
                message: format!("identity keystore task failed: {err}"),
            })?
            .map_err(|err| KernelError::Store {
                kind: StoreErrorKind::Internal,
                message: err.to_string(),
            })
    }
}

impl Drop for ServerDaemon {
    fn drop(&mut self) {
        let _ = self
            .kernel
            .gateway()
            .unregister_control_namespace(EXT_CONTROL_NAMESPACE);
        self.extensions.abort_all();

        self.gateway_server.shutdown();
        let _ = self
            .kernel
            .gateway()
            .unregister_control_namespace(MCP_CONTROL_NAMESPACE);
        self.mcp.abort_all();

        self.kernel.shutdown();
        if let Some(task) = self.server_task.take() {
            task.abort();
        }
        if let Some(task) = self.kernel_task.take() {
            task.abort();
        }
    }
}

fn resolve_advertised_endpoints(config: &DaemonConfig, addr: SocketAddr) -> Vec<String> {
    if config.server.advertised_endpoints.is_empty() {
        vec![format!("http://{addr}")]
    } else {
        config.server.advertised_endpoints.clone()
    }
}

fn resolve_loopback_endpoint(addr: SocketAddr) -> String {
    match addr {
        SocketAddr::V4(v4) if v4.ip().is_unspecified() => format!("http://127.0.0.1:{}", v4.port()),
        SocketAddr::V6(v6) if v6.ip().is_unspecified() => format!("http://[::1]:{}", v6.port()),
        SocketAddr::V6(v6) => format!("http://[{}]:{}", v6.ip(), v6.port()),
        SocketAddr::V4(v4) => format!("http://{v4}"),
    }
}

fn resolve_oracle(
    config: &DaemonConfig,
    layout: &ServerLayout,
    override_impl: Option<Arc<dyn Oracle>>,
) -> Result<(Arc<dyn Oracle>, PreflightReport)> {
    if let Some(custom) = override_impl {
        Ok((custom, preflight_for_custom_oracle(config)))
    } else {
        let assembled = assemble_oracle(config, layout)?;
        Ok((assembled.router, assembled.preflight))
    }
}

async fn maybe_mint_startup_pairing(
    kernel: &Kernel,
    policy: StartupPairingPolicy,
    advertised: Vec<String>,
) -> Result<Option<StartupPairing>> {
    let should_mint = match policy {
        StartupPairingPolicy::Always => true,
        StartupPairingPolicy::Never => false,
        StartupPairingPolicy::AutoIfNoTokens => kernel.gateway().token_count() == 0,
    };
    if !should_mint {
        return Ok(None);
    }
    let (summary, ticket) = kernel
        .gateway()
        .create_pairing_ticket(PairingPolicy::full_peer(), None, None, Some(advertised))
        .await?;
    let uri = ticket
        .to_uri()
        .map_err(|err| ServerError::InvalidArgument(err.to_string()))?;
    Ok(Some(StartupPairing {
        summary,
        ticket,
        uri,
    }))
}

fn mount_extension_host(
    kernel: &Arc<Kernel>,
    storage: &StorageBundle,
    layout: &ServerLayout,
    addr: SocketAddr,
    clock: Arc<dyn Clock>,
) -> Result<Arc<ExtensionHost>> {
    let extensions = Arc::new(ExtensionHost::new(
        Arc::downgrade(kernel.gateway()),
        Arc::clone(&storage.state),
        Arc::clone(&storage.blobs),
        storage.secrets.clone(),
        clock,
        ExtensionHostConfig {
            extensions_dir: layout.extensions_dir().to_path_buf(),
            workspace_dir: layout.workspace_dir().to_path_buf(),
            loopback_endpoint: resolve_loopback_endpoint(addr),
            env: crate::env::build_extension_host_env(),
        },
    )?);
    let ext_ctrl: Arc<dyn ControlNamespace> = Arc::clone(&extensions) as Arc<dyn ControlNamespace>;
    kernel
        .gateway()
        .register_host_control_namespace(EXT_CONTROL_NAMESPACE, ext_ctrl)?;
    Ok(extensions)
}

async fn wait_os_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = async {
                if let Some(ref mut term) = sigterm {
                    let _ = term.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
