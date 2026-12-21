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
use gateway::{
    GatewayServer, IROH_ALPN, build_iroh_relay_mode, format_iroh_endpoint_uri,
    format_iroh_endpoint_uri_from_addr,
};
use host::process::wait_os_shutdown_signal;
use iroh::endpoint::presets;
use kernel::gateway::{ControlNamespace, IdentitySink, PairingPolicy};
use kernel::identity::{RecoveryKey, SigningKeySecret};
use kernel::oracle::Oracle;
use kernel::{Clock, Kernel, KernelError, StoreErrorKind, SystemClock};
use proto::identity::{FieldPatch, IdentityLog, IdentityProfilePatch, SignedIdentityProfile};
use proto::pairing::{PairingTicket, PairingTicketSummary};
use proto::{IrohRelayMode, MachineId, ORACLE_CONTROL_NAMESPACE};
use storage::{FsSecretStore, SecretMasterKey, StorageBundle};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::assembly::{
    PreflightReport, assemble_oracle, assemble_storage, preflight_for_custom_oracle,
    preflight_from_active_router,
};
use crate::config::{DaemonConfig, ExternalExtensionEntry, IrohSection};
use crate::env::{OMACHINE_SECRET_MASTER_KEY, SecretEnvOverlay};
use crate::error::{Result, ServerError};
use crate::extensions::{ExtensionHost, ExtensionHostConfig};
use crate::host_control::HostControlService;
use crate::keystore::Keystore;
use crate::layout::{InstanceLock, ServerLayout};
use crate::oracle_host::OracleHost;
use crate::self_ops::{PreparedSelfOps, SelfOpsDoctorState, SelfOpsSupervisor};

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
    iroh_endpoint_uri: Option<String>,
    machine_id: MachineId,
    shutdown_timeout: Duration,
    preflight: PreflightReport,
    kernel: Arc<Kernel>,
    extensions: Arc<ExtensionHost>,
    self_ops: Option<SelfOpsSupervisor>,
    gateway_server: GatewayServer,
    startup_pairing: Option<StartupPairing>,
    generated_recovery_key: Option<RecoveryKey>,
    kernel_task: Option<JoinHandle<kernel::Result<()>>>,
    server_task: Option<JoinHandle<gateway::Result<()>>>,
    iroh_server_task: Option<JoinHandle<gateway::Result<()>>>,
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

        let (loaded_external_extensions, reserved_external_ids, prepared_self_ops) =
            prepare_external_and_self_ops(&opts.config, &layout)?;
        let self_ops_doctor_state = prepared_self_ops.doctor_state();

        let bind_str = opts.config.server.bind.as_str();
        let listener = TcpListener::bind(bind_str).await.map_err(|err| {
            ServerError::Config(format!("failed to bind TCP listener '{bind_str}': {err}"))
        })?;
        let addr = listener.local_addr()?;

        let clock = SystemClock::shared();
        let keystore = Keystore::from_layout(&layout);
        let prepared_net =
            prepare_identity_and_iroh(&opts.config, addr, &keystore, clock.now_ms()).await?;
        let iroh_endpoint_uri = prepared_net.iroh_endpoint_uri;

        let (storage, secret_store) =
            open_storage_and_secrets(&opts.config, &layout, &clock).await?;

        let (oracle_impl, oracle_host, preflight) = resolve_oracle_and_host(
            &opts.config,
            &layout,
            &storage,
            secret_store,
            opts.oracle_override,
        )
        .await?;
        let kernel = Arc::new(Kernel::with_clock(
            opts.config.to_kernel_config(),
            Arc::clone(&clock),
            storage.clone().into_kernel_deps(oracle_impl),
        ));
        let machine_id =
            install_identity_and_recover(&kernel, keystore, prepared_net.identity).await?;
        mount_oracle_host(&kernel, oracle_host.as_ref())?;
        mount_host_control(
            &kernel,
            layout.root_dir(),
            explicit_config_path,
            oracle_host.as_ref(),
            &opts.config.extensions.external,
            self_ops_doctor_state,
            iroh_endpoint_uri.clone(),
        )?;
        let extensions = mount_extension_host(
            &kernel,
            &storage,
            &layout,
            &opts.config,
            addr,
            clock,
            reserved_external_ids,
        )?;
        let startup_pairing = maybe_mint_startup_pairing(
            &kernel,
            opts.startup_pairing,
            prepared_net.pairing_endpoints,
        )
        .await?;
        // Register pre-validated external sidecar extension tokens STRICTLY AFTER
        // `maybe_mint_startup_pairing` so first-boot `AutoIfNoTokens` peer pairing QR is never
        // suppressed by pre-wired sidecars, and BEFORE the TCP listener begins serving requests.
        register_external_extensions(&kernel, loaded_external_extensions)?;

        let gateway_server =
            GatewayServer::new(Arc::clone(&kernel), opts.config.to_gateway_server_config());
        let tasks =
            spawn_service_tasks(&kernel, &gateway_server, listener, prepared_net.iroh_bound);
        let daemon = Self {
            layout,
            _instance_lock: instance_lock,
            storage,
            addr,
            iroh_endpoint_uri,
            machine_id,
            shutdown_timeout: Duration::from_secs(opts.config.server.shutdown_timeout_secs),
            preflight,
            kernel,
            extensions,
            self_ops: None,
            gateway_server,
            startup_pairing,
            generated_recovery_key: prepared_net.recovery_key,
            kernel_task: Some(tasks.kernel),
            server_task: Some(tasks.tcp_server),
            iroh_server_task: tasks.iroh_server,
        };
        // Recover local extensions AFTER the gateway listener is accepting `/v1/extension` sockets;
        // cleanly tear down spawned tasks and storage if recovery or self-ops startup fails.
        let daemon = daemon
            .activate_runtime_extensions(prepared_self_ops)
            .await?;

        info!(
            %addr,
            iroh = daemon.iroh_endpoint_uri.as_deref().unwrap_or("disabled"),
            machine_id = %daemon.machine_id,
            storage = daemon.preflight.storage_backend,
            workspace = %daemon.layout.workspace_dir().display(),
            "o-machine-server listening"
        );

        Ok(daemon)
    }

    async fn activate_runtime_extensions(
        mut self,
        prepared_self_ops: crate::self_ops::PreparedSelfOps,
    ) -> Result<Self> {
        if let Err(err) = self.extensions.recover().await {
            let _ = self.shutdown().await;
            return Err(err);
        }
        match prepared_self_ops.start(
            &self.kernel,
            resolve_loopback_endpoint(self.addr),
            crate::env::build_extension_host_env(),
        ) {
            Ok(self_ops) => {
                self.self_ops = self_ops;
                Ok(self)
            }
            Err(err) => {
                let _ = self.shutdown().await;
                Err(err)
            }
        }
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

    /// Returns the active canonical `iroh://<endpoint_id>[?relay=...]` URI when `[server.iroh]` is enabled.
    #[inline]
    #[must_use]
    pub fn iroh_endpoint_uri(&self) -> Option<&str> {
        self.iroh_endpoint_uri.as_deref()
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
            .unregister_control_service(ORACLE_CONTROL_NAMESPACE);
        if let Some(self_ops) = self.self_ops.take() {
            self_ops.shutdown().await;
        }
        self.kernel.gateway().detach_extension_supervisor();
        self.extensions.shutdown().await;

        self.gateway_server.shutdown();
        for (label, task_slot) in [
            ("gateway TCP server", self.server_task.take()),
            ("gateway Iroh server", self.iroh_server_task.take()),
        ] {
            if let Some(mut task) = task_slot {
                match tokio::time::timeout(self.shutdown_timeout, &mut task).await {
                    Ok(Ok(Ok(()))) => {}
                    Ok(Ok(Err(err))) => {
                        first_err.get_or_insert(ServerError::Gateway(err));
                    }
                    Ok(Err(join_err)) => {
                        first_err.get_or_insert(ServerError::Config(format!(
                            "{label} task panicked during shutdown: {join_err}"
                        )));
                    }
                    Err(_) => {
                        warn!(
                            timeout_secs = self.shutdown_timeout.as_secs(),
                            "{label} did not drain within shutdown timeout; aborting"
                        );
                        task.abort();
                        let _ = task.await;
                    }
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
            .unregister_control_service(ORACLE_CONTROL_NAMESPACE);
        drop(self.self_ops.take());
        self.kernel.gateway().detach_extension_supervisor();
        self.extensions.abort_all();

        self.gateway_server.shutdown();
        self.kernel.shutdown();
        if let Some(task) = self.server_task.take() {
            task.abort();
        }
        if let Some(task) = self.iroh_server_task.take() {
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

async fn open_storage_and_secrets(
    config: &DaemonConfig,
    layout: &ServerLayout,
    clock: &Arc<dyn Clock>,
) -> Result<(StorageBundle, Arc<dyn kernel::store::SecretStore>)> {
    let master_key = resolve_secret_master_key(layout)?;
    let secret_store: Arc<dyn kernel::store::SecretStore> =
        Arc::new(FsSecretStore::open(layout.secrets_dir(), master_key)?);
    let storage = assemble_storage(&config.storage, layout, Arc::clone(clock))
        .await?
        .with_secrets(Arc::clone(&secret_store));
    Ok((storage, secret_store))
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

fn mount_oracle_host(kernel: &Arc<Kernel>, oracle_host: Option<&Arc<OracleHost>>) -> Result<()> {
    if let Some(host) = oracle_host {
        host.attach_signals(Arc::downgrade(kernel.signals()));
        let oracle_ctrl: Arc<dyn ControlNamespace> = Arc::clone(host) as Arc<dyn ControlNamespace>;
        kernel
            .gateway()
            .register_host_control_service(OracleHost::control_service_spec(), oracle_ctrl)?;
    }
    Ok(())
}

fn mount_host_control(
    kernel: &Arc<Kernel>,
    data_dir: &Path,
    explicit_config_path: Option<&Path>,
    oracle_host: Option<&Arc<OracleHost>>,
    external_extensions: &[ExternalExtensionEntry],
    self_ops_state: SelfOpsDoctorState,
    iroh_endpoint_uri: Option<String>,
) -> Result<()> {
    let live = crate::cli::ops::LiveDoctorContext {
        router: oracle_host.map(|host| host.router()),
        external_extensions: external_extensions.to_vec(),
        self_ops_state: Some(self_ops_state),
        iroh_endpoint_uri,
    };
    let svc: Arc<dyn ControlNamespace> = Arc::new(
        HostControlService::new(
            data_dir.to_path_buf(),
            explicit_config_path.map(Path::to_path_buf),
        )
        .with_live_context(live),
    );
    kernel
        .gateway()
        .register_host_control_service(HostControlService::control_service_spec(), svc)?;
    Ok(())
}

fn mount_extension_host(
    kernel: &Arc<Kernel>,
    storage: &StorageBundle,
    layout: &ServerLayout,
    config: &DaemonConfig,
    addr: SocketAddr,
    clock: Arc<dyn Clock>,
    reserved_external_ids: std::collections::BTreeSet<proto::ExtensionId>,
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
            trust_policy: config.extensions.trust_policy,
            max_snapshot_bytes: u64::try_from(config.extensions.max_snapshot_mb)
                .unwrap_or(1024)
                .saturating_mul(1024 * 1024),
            reserved_external_ids,
        },
    )?);
    extensions.attach_signals(Arc::downgrade(kernel.signals()));
    let supervisor: Arc<dyn kernel::gateway::ExtensionSupervisor> =
        Arc::clone(&extensions) as Arc<dyn kernel::gateway::ExtensionSupervisor>;
    kernel
        .gateway()
        .attach_extension_supervisor(Arc::downgrade(&supervisor));
    Ok(extensions)
}

const MAX_EXTERNAL_TOKEN_FILE_BYTES: u64 = 4_096;

struct LoadedExternalExtension {
    permissions: proto::ExtensionPermissions,
    token: zeroize::Zeroizing<String>,
    label: Option<String>,
}

/// Resolves and validates [`proto::ExtensionPermissions`] for a single [`crate::config::ExternalExtensionEntry`]
/// from either its referenced `manifest_file` (`extension.toml`) or inline `extension_id` + `[permissions]`.
pub(crate) fn resolve_external_extension_permissions(
    entry: &crate::config::ExternalExtensionEntry,
) -> Result<proto::ExtensionPermissions> {
    match (
        &entry.manifest_file,
        &entry.extension_id,
        &entry.permissions,
    ) {
        (Some(manifest_path), maybe_id, None) => {
            let manifest = host::extension::load_extension_manifest_from_file(manifest_path)
                .map_err(|err| {
                    ServerError::Config(format!(
                        "failed to load external extension manifest '{}': {err}",
                        manifest_path.display()
                    ))
                })?;
            let ext_id = match maybe_id {
                Some(raw_id) => proto::ExtensionId::new(raw_id.trim()).map_err(|err| {
                    ServerError::Validation(format!(
                        "invalid external extension_id '{raw_id}': {err}"
                    ))
                })?,
                None => manifest
                    .default_extension_id()
                    .map_err(ServerError::Validation)?,
            };
            let perms = manifest
                .bind_permissions(&ext_id)
                .map_err(ServerError::Validation)?;
            perms.validate().map_err(ServerError::Validation)?;
            Ok(perms)
        }
        (Some(_), _, Some(_)) => Err(ServerError::Validation(
            "external extension entry cannot specify both 'manifest_file' and inline 'permissions'"
                .to_owned(),
        )),
        (None, Some(raw_id), inline_perms) => {
            let ext_id = proto::ExtensionId::new(raw_id.trim()).map_err(|err| {
                ServerError::Validation(format!("invalid external extension_id '{raw_id}': {err}"))
            })?;
            let perms = inline_perms
                .clone()
                .unwrap_or_default()
                .bind_permissions(&ext_id)
                .map_err(ServerError::Validation)?;
            perms.validate().map_err(ServerError::Validation)?;
            Ok(perms)
        }
        (None, None, _) => Err(ServerError::Validation(
            "external extension entry must specify either 'manifest_file' or 'extension_id'"
                .to_owned(),
        )),
    }
}

async fn install_identity_and_recover(
    kernel: &Kernel,
    keystore: Keystore,
    identity: crate::keystore::LoadedIdentity,
) -> Result<MachineId> {
    kernel
        .gateway()
        .set_identity_sink(Arc::new(KeystoreIdentitySink { keystore }));
    let machine_id = kernel
        .gateway()
        .install_identity(identity.log, identity.profile, identity.signing_key)
        .await?;
    let _ = kernel.recover().await?;
    Ok(machine_id)
}

fn prepare_external_and_self_ops(
    config: &DaemonConfig,
    layout: &ServerLayout,
) -> Result<(
    Vec<LoadedExternalExtension>,
    std::collections::BTreeSet<proto::ExtensionId>,
    PreparedSelfOps,
)> {
    let (loaded, mut reserved) =
        load_external_extensions(&config.extensions.external, layout.extensions_dir())?;
    let prepared_self_ops = PreparedSelfOps::prepare(&config.self_ops, layout)?;
    prepared_self_ops.reserve_extension_id(&mut reserved)?;
    Ok((loaded, reserved, prepared_self_ops))
}

fn load_external_extensions(
    entries: &[crate::config::ExternalExtensionEntry],
    local_extensions_dir: &Path,
) -> Result<(
    Vec<LoadedExternalExtension>,
    std::collections::BTreeSet<proto::ExtensionId>,
)> {
    let mut loaded = Vec::with_capacity(entries.len());
    let mut seen_ids = std::collections::BTreeSet::new();
    for entry in entries {
        let permissions = resolve_external_extension_permissions(entry)?;
        let ext_id = &permissions.extension_id;
        if !seen_ids.insert(ext_id.clone()) {
            return Err(ServerError::Validation(format!(
                "duplicate resolved extension_id '{ext_id}' in extensions.external"
            )));
        }
        let local_bundle_dir = local_extensions_dir.join(ext_id.as_str()).join("bundle");
        if local_bundle_dir.is_dir() {
            return Err(ServerError::Config(format!(
                "external extension '{ext_id}' collides with locally installed extension at '{}'; remove the local extension or use a distinct extension_id",
                local_bundle_dir.display()
            )));
        }
        let (token, group_readable) =
            host::fs::read_secret_token_file(&entry.token_file, MAX_EXTERNAL_TOKEN_FILE_BYTES)
                .map_err(|err| {
                    ServerError::Config(format!(
                        "failed to load external extension token file '{}' for '{ext_id}': {err}",
                        entry.token_file.display()
                    ))
                })?;
        if group_readable {
            info!(
                extension_id = %ext_id,
                path = %entry.token_file.display(),
                "loading group-readable external extension token file (container/fsGroup mount)"
            );
        }
        loaded.push(LoadedExternalExtension {
            permissions,
            token,
            label: entry.label.clone(),
        });
    }
    Ok((loaded, seen_ids))
}

const IROH_ONLINE_WAIT_TIMEOUT: Duration = Duration::from_secs(3);

struct PreparedIdentityAndIroh {
    identity: crate::keystore::LoadedIdentity,
    recovery_key: Option<RecoveryKey>,
    pairing_endpoints: Vec<String>,
    iroh_endpoint_uri: Option<String>,
    iroh_bound: Option<(iroh::Endpoint, String, bool)>,
}

async fn prepare_identity_and_iroh(
    config: &DaemonConfig,
    addr: SocketAddr,
    keystore: &Keystore,
    now_ms: i64,
) -> Result<PreparedIdentityAndIroh> {
    let iroh_bound = if config.server.iroh.enabled {
        Some(Box::pin(bind_iroh_endpoint(&config.server.iroh, keystore)).await?)
    } else {
        None
    };
    let iroh_endpoint_uri = iroh_bound.as_ref().map(|(_, uri, _)| uri.clone());
    let mut advertised = resolve_advertised_endpoints(config, addr);
    if let Some(uri) = &iroh_endpoint_uri {
        advertised.push(uri.clone());
    }
    let outcome = keystore.load_or_init(now_ms, advertised.clone())?;
    let identity =
        keystore.sync_iroh_endpoint(outcome.identity, iroh_endpoint_uri.as_deref(), now_ms)?;
    Ok(PreparedIdentityAndIroh {
        identity,
        recovery_key: outcome.recovery_key,
        pairing_endpoints: advertised,
        iroh_endpoint_uri,
        iroh_bound,
    })
}

struct SpawnedServiceTasks {
    kernel: JoinHandle<kernel::Result<()>>,
    tcp_server: JoinHandle<gateway::Result<()>>,
    iroh_server: Option<JoinHandle<gateway::Result<()>>>,
}

fn spawn_service_tasks(
    kernel: &Arc<Kernel>,
    gateway_server: &GatewayServer,
    listener: TcpListener,
    iroh_bound: Option<(iroh::Endpoint, String, bool)>,
) -> SpawnedServiceTasks {
    let kernel_task = {
        let runner = Arc::clone(kernel);
        tokio::spawn(async move { runner.run().await })
    };
    let server_task = {
        let handle = gateway_server.clone();
        tokio::spawn(async move { handle.serve_listener(listener).await })
    };
    let iroh_server_task = iroh_bound.map(|(endpoint, initial_uri, needs_relay_sync)| {
        if needs_relay_sync {
            spawn_iroh_relay_profile_watcher(
                endpoint.watch_addr(),
                Arc::clone(kernel),
                gateway_server.shutdown_token(),
                initial_uri,
            );
        }
        let handle = gateway_server.clone();
        tokio::spawn(async move { handle.serve_iroh(endpoint).await })
    });
    SpawnedServiceTasks {
        kernel: kernel_task,
        tcp_server: server_task,
        iroh_server: iroh_server_task,
    }
}

async fn bind_iroh_endpoint(
    cfg: &IrohSection,
    keystore: &Keystore,
) -> Result<(iroh::Endpoint, String, bool)> {
    let raw_key = keystore.load_or_init_iroh_key()?;
    let secret_key = iroh::SecretKey::from_bytes(&raw_key);
    let relay_mode = build_iroh_relay_mode(cfg.relay_mode, &cfg.relay_urls)?;

    let builder = if cfg.publish_discovery {
        iroh::Endpoint::builder(presets::N0)
    } else {
        iroh::Endpoint::builder(presets::Minimal)
    };
    let endpoint = builder
        .secret_key(secret_key)
        .alpns(vec![IROH_ALPN.to_vec()])
        .relay_mode(relay_mode)
        .bind()
        .await
        .map_err(|err| ServerError::Config(format!("failed to bind Iroh QUIC endpoint: {err}")))?;

    if cfg.relay_mode != IrohRelayMode::Disabled
        && tokio::time::timeout(IROH_ONLINE_WAIT_TIMEOUT, endpoint.online())
            .await
            .is_err()
    {
        warn!(
            timeout_secs = IROH_ONLINE_WAIT_TIMEOUT.as_secs(),
            relay_mode = %cfg.relay_mode,
            "Iroh home relay did not complete handshake before startup timeout; continuing asynchronously"
        );
    }

    let (canonical_uri, needs_relay_sync) = match cfg.relay_mode {
        IrohRelayMode::Disabled => (format_iroh_endpoint_uri(&endpoint.id(), &[])?, false),
        IrohRelayMode::Custom => {
            let live_addr = endpoint.addr();
            if live_addr.relay_urls().next().is_some() {
                (format_iroh_endpoint_uri_from_addr(&live_addr)?, false)
            } else {
                (
                    format_iroh_endpoint_uri(&endpoint.id(), &cfg.relay_urls)?,
                    false,
                )
            }
        }
        IrohRelayMode::Default => {
            let live_addr = endpoint.addr();
            let has_relay = live_addr.relay_urls().next().is_some();
            (format_iroh_endpoint_uri_from_addr(&live_addr)?, !has_relay)
        }
    };

    Ok((endpoint, canonical_uri, needs_relay_sync))
}

fn spawn_iroh_relay_profile_watcher(
    mut watcher: impl iroh::Watcher<Value = iroh::EndpointAddr> + Send + 'static,
    kernel: Arc<Kernel>,
    shutdown: gateway::CancelToken,
    initial_uri: String,
) {
    tokio::spawn(async move {
        while let Some(Ok(addr)) = shutdown.run_until_cancelled(watcher.updated()).await {
            if addr.relay_urls().next().is_none() {
                continue;
            }
            let Ok(next_uri) = format_iroh_endpoint_uri_from_addr(&addr) else {
                continue;
            };
            if next_uri == initial_uri {
                continue;
            }
            let Ok(snapshot) = kernel.gateway().identity_snapshot(None) else {
                break;
            };
            let mut endpoints: Vec<String> = snapshot
                .profile
                .profile
                .endpoints
                .into_iter()
                .filter(|ep| !proto::is_iroh_endpoint(ep))
                .collect();
            endpoints.push(next_uri.clone());
            let patch = IdentityProfilePatch {
                display_name: FieldPatch::Unchanged,
                handle: FieldPatch::Unchanged,
                endpoints: Some(endpoints),
            };
            match kernel.gateway().update_identity_profile(patch).await {
                Ok(_) => {
                    info!(iroh_uri = %next_uri, "updated signed identity profile with resolved Iroh home relay");
                    break;
                }
                Err(err) => {
                    warn!(error = %err, "failed to update identity profile with resolved Iroh relay");
                }
            }
        }
    });
}

fn register_external_extensions(
    kernel: &Kernel,
    entries: Vec<LoadedExternalExtension>,
) -> Result<()> {
    let count = entries.len();
    for entry in entries {
        let mut policy = kernel::gateway::TokenPolicy::extension(entry.permissions);
        policy.label = entry.label.or_else(|| Some("external-sidecar".to_owned()));
        kernel.gateway().set_memory_token(&entry.token, policy)?;
    }
    if count > 0 {
        info!(count, "loaded scoped external sidecar extension tokens");
    }
    Ok(())
}
