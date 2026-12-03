// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Headless daemon assembly (`RunningServer`): wires `0600` keystore, `StorageBundle`,
//! `OracleRouter`, `Kernel`, `GatewayServer`, bootstrap QR ticket minting, and `SIGINT`/`SIGTERM`
//! graceful draining.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gateway::GatewayServer;
use kernel::gateway::TokenPolicy;
use kernel::identity::RecoveryKey;
use kernel::oracle::Oracle;
use kernel::{Kernel, SystemClock};
use oracle::{ModelCatalog, OracleRouter};
use proto::identity::{PairingTicket, PairingTicketSummary};
use proto::{MachineId, SourceId};
use storage::StorageBundle;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::config::ServerFileConfig;
use crate::error::{Result, ServerError};
use crate::keystore::{init_or_load_identity, persist_profile};

/// Bootstrap pairing ticket emitted on first start or when `--bootstrap-pair` is enabled.
#[derive(Debug, Clone)]
pub struct BootstrapPairing {
    /// Non-secret summary metadata (`ticket_id`, granted planes, expiration).
    pub summary: PairingTicketSummary,
    /// Structured single-use pairing ticket.
    pub ticket: PairingTicket,
    /// Compact `om://pair?v=1&data=...` URI ready for terminal QR rendering or copy-paste.
    pub uri: String,
}

/// Startup parameters for [`RunningServer::start`].
pub struct StartOptions {
    /// Host data directory holding `0600` `signing.key`, `identity_log.json`, and `identity_profile.json`.
    pub data_dir: PathBuf,
    /// Parsed `config.toml` (or defaults).
    pub config: ServerFileConfig,
    /// Optional explicit socket bind override (e.g. `"127.0.0.1:0"` in tests or CLI `--bind`).
    pub bind_override: Option<String>,
    /// Mint an initial full-admin single-use pairing ticket on startup.
    pub bootstrap_pair: bool,
    /// Optional explicit `Oracle` implementation override (used by deterministic tests).
    pub oracle_override: Option<Arc<dyn Oracle>>,
}

/// Active running headless O-Machine server handle.
pub struct RunningServer {
    data_dir: PathBuf,
    addr: SocketAddr,
    machine_id: MachineId,
    kernel: Arc<Kernel>,
    gateway_server: GatewayServer,
    bootstrap_pairing: Option<BootstrapPairing>,
    generated_recovery_key: Option<RecoveryKey>,
    kernel_task: Option<JoinHandle<kernel::Result<()>>>,
    server_task: Option<JoinHandle<gateway::Result<()>>>,
}

impl RunningServer {
    /// Initializes/loads the `0600` identity keystore, assembles the microkernel + transport server,
    /// binds TCP with `TCP_NODELAY`, and spawns the background runtime loops.
    pub async fn start(opts: StartOptions) -> Result<Self> {
        let bind_str = opts
            .bind_override
            .as_deref()
            .unwrap_or(&opts.config.server.bind);
        let listener = TcpListener::bind(bind_str).await.map_err(|err| {
            ServerError::Config(format!("failed to bind TCP listener '{bind_str}': {err}"))
        })?;
        let addr = listener.local_addr()?;

        let advertised = if opts.config.server.advertised_endpoints.is_empty() {
            vec![format!("http://{addr}")]
        } else {
            opts.config.server.advertised_endpoints.clone()
        };

        let clock = SystemClock::shared();
        let outcome = init_or_load_identity(
            &opts.data_dir,
            clock.now_ms(),
            opts.config.identity.display_name.clone(),
            opts.config.identity.handle.clone(),
            advertised.clone(),
        )?;

        let oracle_impl: Arc<dyn Oracle> = if let Some(custom) = opts.oracle_override {
            custom
        } else {
            let catalog = ModelCatalog::builtin();
            let oracle_cfg = opts.config.to_oracle_config(&catalog)?;
            Arc::new(OracleRouter::with_catalog(oracle_cfg, catalog)?)
        };

        let deps = StorageBundle::in_memory_with_clock(Arc::clone(&clock))
            .into_kernel_deps(oracle_impl, Vec::new());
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

        let bootstrap_pairing = if opts.bootstrap_pair {
            let source_id = SourceId::new("admin:bootstrap")
                .map_err(|err| ServerError::InvalidArgument(err.to_string()))?;
            let (summary, ticket) = kernel
                .gateway()
                .create_pairing_ticket(
                    TokenPolicy::full(source_id),
                    None,
                    Some("Bootstrap Admin".to_owned()),
                    Some(advertised),
                )
                .await?;
            let uri = ticket
                .to_uri()
                .map_err(|err| ServerError::InvalidArgument(err.to_string()))?;
            Some(BootstrapPairing {
                summary,
                ticket,
                uri,
            })
        } else {
            None
        };

        let gateway_server =
            GatewayServer::new(Arc::clone(&kernel), opts.config.to_gateway_server_config());
        let kernel_runner = Arc::clone(&kernel);
        let kernel_task = tokio::spawn(async move { kernel_runner.run().await });
        let server_handle = gateway_server.clone();
        let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });

        info!(%addr, %machine_id, "o-machine-server listening");

        Ok(Self {
            data_dir: opts.data_dir,
            addr,
            machine_id,
            kernel,
            gateway_server,
            bootstrap_pairing,
            generated_recovery_key: outcome.recovery_key,
            kernel_task: Some(kernel_task),
            server_task: Some(server_task),
        })
    }

    /// Returns the bound local TCP socket address.
    #[inline]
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
    pub const fn machine_id(&self) -> &MachineId {
        &self.machine_id
    }

    /// Returns the running [`Kernel`] handle.
    #[inline]
    pub fn kernel(&self) -> &Arc<Kernel> {
        &self.kernel
    }

    /// Returns the bootstrap admin pairing ticket if `--bootstrap-pair` was enabled.
    #[inline]
    pub const fn bootstrap_pairing(&self) -> Option<&BootstrapPairing> {
        self.bootstrap_pairing.as_ref()
    }

    /// Takes the one-time offline [`RecoveryKey`] if a fresh identity was generated during startup.
    pub fn take_generated_recovery_key(&mut self) -> Option<RecoveryKey> {
        self.generated_recovery_key.take()
    }

    /// Flushes the latest signed `IdentityProfile` from memory back to `<data-dir>/identity_profile.json`.
    pub fn sync_profile_to_disk(&self) -> Result<()> {
        let snap = self.kernel.gateway().identity_snapshot(None)?;
        persist_profile(&self.data_dir, &snap.profile)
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
            warn!(%err, "failed to sync identity_profile.json during shutdown");
        }
        self.gateway_server.shutdown();
        if let Some(task) = self.server_task.take()
            && let Ok(res) = tokio::time::timeout(Duration::from_secs(5), task).await
            && let Ok(Err(err)) = res
        {
            return Err(ServerError::Gateway(err));
        }
        self.kernel.shutdown();
        if let Some(task) = self.kernel_task.take()
            && let Ok(res) = tokio::time::timeout(Duration::from_secs(5), task).await
            && let Ok(Err(err)) = res
        {
            return Err(ServerError::Kernel(err));
        }
        Ok(())
    }
}

impl Drop for RunningServer {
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
