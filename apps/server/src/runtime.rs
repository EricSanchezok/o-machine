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
use host::process::wait_os_shutdown_signal;
use kernel::gateway::{ControlNamespace, IdentitySink, PairingPolicy};
use kernel::identity::{RecoveryKey, SigningKeySecret};
use kernel::oracle::Oracle;
use kernel::{Clock, Kernel, KernelError, StoreErrorKind, SystemClock};
use proto::identity::{IdentityLog, SignedIdentityProfile};
use proto::pairing::{PairingTicket, PairingTicketSummary};
use proto::{EXT_CONTROL_NAMESPACE, MachineId, ORACLE_CONTROL_NAMESPACE};
use storage::{FsSecretStore, SecretMasterKey, StorageBundle};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::assembly::{
    PreflightReport, assemble_oracle, assemble_storage, preflight_for_custom_oracle,
    preflight_from_active_router,
};
use crate::config::DaemonConfig;
use crate::env::{OMACHINE_SECRET_MASTER_KEY, SecretEnvOverlay};
use crate::error::{Result, ServerError};
use crate::extensions::{ExtensionHost, ExtensionHostConfig};
use crate::keystore::Keystore;
use crate::layout::{InstanceLock, ServerLayout};
use crate::oracle_host::OracleHost;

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
    oracle_host: Option<Arc<OracleHost>>,
    extensions: Arc<ExtensionHost>,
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

        let master_key = resolve_secret_master_key(&layout)?;
        let secret_store: Arc<dyn kernel::store::SecretStore> =
            Arc::new(FsSecretStore::open(layout.secrets_dir(), master_key)?);
        let storage = assemble_storage(&opts.config.storage, &layout, Arc::clone(&clock))
            .await?
            .with_secrets(Arc::clone(&secret_store));

        let (oracle_impl, oracle_host, preflight) = resolve_oracle_and_host(
            &opts.config,
            &layout,
            &storage,
            secret_store,
            opts.oracle_override,
        )
        .await?;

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

        if let Some(host) = oracle_host.as_ref() {
            host.attach_observe(Arc::downgrade(kernel.observe()));
            let oracle_ctrl: Arc<dyn ControlNamespace> =
                Arc::clone(host) as Arc<dyn ControlNamespace>;
            kernel
                .gateway()
                .register_host_control_namespace(ORACLE_CONTROL_NAMESPACE, oracle_ctrl)?;
        }

        let extensions =
            mount_extension_host(&kernel, &storage, &layout, &opts.config, addr, clock)?;

        let startup_pairing =
            maybe_mint_startup_pairing(&kernel, opts.startup_pairing, advertised).await?;

        // Load external sidecar secret-file tokens STRICTLY AFTER `maybe_mint_startup_pairing`
        // so first-boot `AutoIfNoTokens` peer pairing QR is never suppressed by pre-wired sidecars,
        // and BEFORE the TCP listener begins serving requests.
        let external_token_count =
            install_external_extension_tokens(&kernel, &opts.config.extensions.external_tokens)?;
        if external_token_count > 0 {
            info!(
                count = external_token_count,
                "loaded external secret-file sidecar extension tokens"
            );
        }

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
            oracle_host,
            extensions,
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

    /// Returns the mounted host [`OracleHost`] when running with the built-in `OracleRouter`.
    #[inline]
    #[must_use]
    pub fn oracle_host(&self) -> Option<&Arc<OracleHost>> {
        self.oracle_host.as_ref()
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
            .unregister_control_namespace(ORACLE_CONTROL_NAMESPACE);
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
            .unregister_control_namespace(ORACLE_CONTROL_NAMESPACE);
        let _ = self
            .kernel
            .gateway()
            .unregister_control_namespace(EXT_CONTROL_NAMESPACE);
        self.extensions.abort_all();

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

fn resolve_loopback_endpoint(addr: SocketAddr) -> String {
    match addr {
        SocketAddr::V4(v4) if v4.ip().is_unspecified() => format!("http://127.0.0.1:{}", v4.port()),
        SocketAddr::V6(v6) if v6.ip().is_unspecified() => format!("http://[::1]:{}", v6.port()),
        SocketAddr::V6(v6) => format!("http://[{}]:{}", v6.ip(), v6.port()),
        SocketAddr::V4(v4) => format!("http://{v4}"),
    }
}

fn resolve_secret_master_key(layout: &ServerLayout) -> Result<SecretMasterKey> {
    let overlay = SecretEnvOverlay::load(&layout.secrets_env_path())?;
    if let Some(raw) = overlay.get(OMACHINE_SECRET_MASTER_KEY) {
        return SecretMasterKey::parse_encoded(&raw).map_err(|err| {
            ServerError::Config(format!("invalid {OMACHINE_SECRET_MASTER_KEY}: {err}"))
        });
    }
    Ok(SecretMasterKey::load_or_init_file(
        &layout.vault_key_path(),
    )?)
}

async fn resolve_oracle_and_host(
    config: &DaemonConfig,
    layout: &ServerLayout,
    storage: &StorageBundle,
    secret_store: Arc<dyn kernel::store::SecretStore>,
    override_impl: Option<Arc<dyn Oracle>>,
) -> Result<(Arc<dyn Oracle>, Option<Arc<OracleHost>>, PreflightReport)> {
    if let Some(custom) = override_impl {
        return Ok((custom, None, preflight_for_custom_oracle(config)));
    }
    let assembled = assemble_oracle(config, layout)?;
    let host = Arc::new(OracleHost::new(
        Arc::clone(&assembled.router),
        assembled.baseline,
        Arc::clone(&storage.state),
        secret_store,
    ));
    host.recover().await?;
    let preflight = preflight_from_active_router(config, &assembled.router);
    Ok((assembled.router, Some(host), preflight))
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
    config: &DaemonConfig,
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
            fetch_policy: config.to_remote_bundle_fetch_policy(),
        },
    )?);
    let ext_ctrl: Arc<dyn ControlNamespace> = Arc::clone(&extensions) as Arc<dyn ControlNamespace>;
    kernel
        .gateway()
        .register_host_control_namespace(EXT_CONTROL_NAMESPACE, ext_ctrl)?;
    Ok(extensions)
}

const MAX_EXTERNAL_TOKEN_FILE_BYTES: u64 = 4_096;

fn install_external_extension_tokens(
    kernel: &Kernel,
    entries: &[crate::config::ExternalExtensionTokenEntry],
) -> Result<usize> {
    use std::io::Read as _;
    use zeroize::Zeroizing;

    for entry in entries {
        let source_id = proto::SourceId::new(entry.source_id.trim()).map_err(|err| {
            ServerError::Validation(format!(
                "invalid external extension token source_id '{}': {err}",
                entry.source_id
            ))
        })?;
        let group_readable = host::fs::verify_secret_file_not_world_readable(&entry.token_file)?;
        if group_readable {
            info!(
                source_id = %source_id,
                path = %entry.token_file.display(),
                "loading group-readable external extension token file (container/fsGroup mount)"
            );
        }
        let file = std::fs::File::open(&entry.token_file).map_err(|err| {
            ServerError::Config(format!(
                "failed to open external extension token file '{}' for '{source_id}': {err}",
                entry.token_file.display()
            ))
        })?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(ServerError::Config(format!(
                "external extension token path '{}' for '{source_id}' is not a regular file",
                entry.token_file.display()
            )));
        }
        if meta.len() > MAX_EXTERNAL_TOKEN_FILE_BYTES {
            return Err(ServerError::Config(format!(
                "external extension token file '{}' exceeds {MAX_EXTERNAL_TOKEN_FILE_BYTES} bytes",
                entry.token_file.display()
            )));
        }
        let mut raw = Zeroizing::new(String::new());
        file.take(MAX_EXTERNAL_TOKEN_FILE_BYTES.saturating_add(1))
            .read_to_string(&mut raw)
            .map_err(|err| {
                ServerError::Config(format!(
                    "failed to read UTF-8 external extension token file '{}': {err}",
                    entry.token_file.display()
                ))
            })?;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            return Err(ServerError::Validation(format!(
                "external extension token file '{}' for '{source_id}' is empty or contains control characters",
                entry.token_file.display()
            )));
        }
        let mut policy = kernel::gateway::TokenPolicy::extension_only(source_id);
        policy.label = entry
            .label
            .clone()
            .or_else(|| Some("external-sidecar".to_owned()));
        kernel.gateway().set_memory_token(trimmed, policy)?;
    }
    Ok(entries.len())
}
