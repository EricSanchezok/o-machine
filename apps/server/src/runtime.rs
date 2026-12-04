// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Headless daemon lifecycle (`ServerDaemon`): validates config & [`ServerLayout`], binds TCP,
//! mounts the `0600` [`Keystore`] inside `identity/`, runs [`crate::assembly`] wiring, applies
//! [`StartupPairingPolicy`], flushes updated profiles on shutdown, and handles `SIGINT`/`SIGTERM`
//! graceful draining.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gateway::GatewayServer;
use kernel::gateway::PairingPolicy;
use kernel::identity::RecoveryKey;
use kernel::oracle::Oracle;
use kernel::{Kernel, SystemClock};
use proto::MachineId;
use proto::identity::{PairingTicket, PairingTicketSummary};
use storage::StorageBundle;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::assembly::{
    PreflightReport, assemble_oracle, assemble_storage, preflight_for_custom_oracle,
};
use crate::config::DaemonConfig;
use crate::error::{Result, ServerError};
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
    keystore: Keystore,
    storage: StorageBundle,
    addr: SocketAddr,
    machine_id: MachineId,
    shutdown_timeout: Duration,
    preflight: PreflightReport,
    kernel: Arc<Kernel>,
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
        let _migration_report = crate::migrate::prepare_server_data_dir(&layout)?;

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
        let storage = assemble_storage(&opts.config.storage, &layout, Arc::clone(&clock)).await?;
        let deps = storage.clone().into_kernel_deps(oracle_impl, Vec::new());
        let kernel = Arc::new(Kernel::with_clock(
            opts.config.to_kernel_config(),
            clock,
            deps,
        ));

        let machine_id = kernel
            .gateway()
            .install_identity(
                outcome.identity.log,
                outcome.identity.profile,
                outcome.identity.signing_key,
            )
            .await?;
        let _ = kernel.recover().await?;

        let startup_pairing =
            maybe_mint_startup_pairing(&kernel, opts.startup_pairing, advertised).await?;

        let gateway_server =
            GatewayServer::new(Arc::clone(&kernel), opts.config.to_gateway_server_config());
        let kernel_runner = Arc::clone(&kernel);
        let kernel_task = tokio::spawn(async move { kernel_runner.run().await });
        let server_handle = gateway_server.clone();
        let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });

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
            keystore,
            storage,
            addr,
            machine_id,
            shutdown_timeout,
            preflight,
            kernel,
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

    /// Flushes the latest signed `IdentityProfile` from memory back to `identity/identity_profile.json`.
    pub fn sync_profile_to_disk(&self) -> Result<()> {
        let snap = self.kernel.gateway().identity_snapshot(None)?;
        self.keystore.persist_profile(&snap.profile)
    }

    /// Blocks until `SIGINT` or `SIGTERM` arrives, then performs coordinated graceful draining.
    pub async fn wait_for_shutdown_signal(self) -> Result<()> {
        wait_os_shutdown_signal().await;
        info!("shutdown signal received; draining gateway sessions and kernel");
        self.shutdown().await
    }

    /// Gracefully drains active WebSocket sessions (`Close(1001)`), flushes the latest signed
    /// profile to disk, and shuts down the microkernel cleanly.
    pub async fn shutdown(mut self) -> Result<()> {
        if let Err(err) = self.sync_profile_to_disk() {
            warn!(error = %err, "failed to sync identity_profile.json during shutdown");
        }
        self.gateway_server.shutdown();
        if let Some(task) = self.server_task.take()
            && let Ok(res) = tokio::time::timeout(self.shutdown_timeout, task).await
            && let Ok(Err(err)) = res
        {
            return Err(ServerError::Gateway(err));
        }
        self.kernel.shutdown();
        if let Some(task) = self.kernel_task.take()
            && let Ok(res) = tokio::time::timeout(self.shutdown_timeout, task).await
            && let Ok(Err(err)) = res
        {
            return Err(ServerError::Kernel(err));
        }
        if let Err(err) = self.storage.shutdown().await {
            warn!(error = %err, "failed to flush/checkpoint storage during shutdown");
        }
        info!(machine_id = %self.machine_id, "o-machine-server shutdown complete");
        Ok(())
    }
}

impl Drop for ServerDaemon {
    fn drop(&mut self) {
        self.gateway_server.shutdown();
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
