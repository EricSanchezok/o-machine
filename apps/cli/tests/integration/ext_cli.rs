// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for `om ext` management commands (permission confirmation
//! fail-closed, bundle upload, companion CLI install/removal) and `om <name>` external
//! subcommand dispatch (`OMACHINE_*` credential injection, `--help` bypass, exit code passthrough).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use clap::Parser as _;
use kernel::CancelToken;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use o_machine_cli::cli::ext_cache::{ExtensionCliCache, binding_scope_key};
use o_machine_cli::cli::pair::execute_pair_join;
use o_machine_cli::cli::{Cli, dispatch};
use o_machine_cli::{CliError, ClientLayout, MachineStore, TargetOptions};
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, ServerDaemon, StartupPairingPolicy, StorageSection,
};
use proto::event::{AssistantTurn, Part, Source};
use proto::wire::ExtensionRegistration;
use proto::{ExtensionId, SourceId, current_platform_target};
use sdk::{ClientConfig, OMachineClient};

use crate::TestResult;

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "omachine-cli-ext-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct DummyOracle;

#[async_trait]
impl Oracle for DummyOracle {
    fn model(&self, id: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(id))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("default")]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: vec![Part::text("ok")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
            usage: Usage {
                model: req.model.to_owned(),
                vendor: "dummy".to_owned(),
                input_tokens: 1,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 1,
                reasoning_tokens: 0,
                cost_usd: None,
                ttft_ms: None,
                latency_ms: 1,
            },
            finish_reason: FinishReason::Stop,
        })
    }
}

fn write_demo_bundle(bundle_dir: &Path, dump_file: &Path) -> TestResult {
    write_versioned_target_bundle(bundle_dir, "0.1.0", "v0.1.0", dump_file)
}

fn write_versioned_target_bundle(
    bundle_dir: &Path,
    version: &str,
    marker: &str,
    dump_file: &Path,
) -> TestResult {
    let platform = current_platform_target();
    let plat_bin = bundle_dir.join("bin").join(&platform);
    fs::create_dir_all(&plat_bin)?;
    let manifest = format!(
        r#"
schema_version = 2

[extension]
package = "omachine/demo"
version = "{version}"
name = "Demo CLI Extension"
protocol = "om-ext/1"
api_level = 1

[runtime.targets."{platform}"]
command = "bin/{platform}/oms-ext-demo"
cli_command = "bin/{platform}/om-demo"

[permissions]
upcalls = ["control"]
control_provide = ["$self"]
syscalls = ["storage"]
"#
    );
    fs::write(bundle_dir.join("extension.toml"), manifest)?;

    let ext_script = concat!(
        "#!/bin/sh\n",
        "set -eu\n",
        "trap 'exit 0' TERM INT\n",
        "printf '%s' \"$OMACHINE_EXT_ENDPOINT\" > \"$OMACHINE_EXT_DATA_DIR/endpoint.txt.tmp\"\n",
        "mv \"$OMACHINE_EXT_DATA_DIR/endpoint.txt.tmp\" \"$OMACHINE_EXT_DATA_DIR/endpoint.txt\"\n",
        "printf '%s' \"$OMACHINE_EXT_TOKEN\" > \"$OMACHINE_EXT_DATA_DIR/token.txt.tmp\"\n",
        "mv \"$OMACHINE_EXT_DATA_DIR/token.txt.tmp\" \"$OMACHINE_EXT_DATA_DIR/token.txt\"\n",
        "while true; do sleep 60 >/dev/null 2>&1 & wait $! || true; done\n",
    );
    let cli_script = format!(
        concat!(
            "#!/bin/sh\n",
            "set -eu\n",
            "if [ \"${{1:-}}\" = \"--help\" ]; then\n",
            "  printf 'HELP_OK' > '{dump}'\n",
            "  exit 0\n",
            "fi\n",
            "{{\n",
            "  printf 'MARKER={marker}\\n'\n",
            "  printf 'ARGS=%s\\n' \"$*\"\n",
            "  printf 'ENDPOINT=%s\\n' \"${{OMACHINE_ENDPOINT:-}}\"\n",
            "  printf 'TOKEN_SET=%s\\n' \"$([ -n \"${{OMACHINE_TOKEN:-}}\" ] && echo yes || echo no)\"\n",
            "  printf 'MACHINE=%s\\n' \"${{OMACHINE_MACHINE:-}}\"\n",
            "  printf 'MACHINE_ID=%s\\n' \"${{OMACHINE_MACHINE_ID:-}}\"\n",
            "  printf 'JSON=%s\\n' \"${{OMACHINE_JSON:-}}\"\n",
            "}} > '{dump}'\n",
            "if [ \"${{1:-}}\" = \"fail42\" ]; then exit 42; fi\n",
        ),
        dump = dump_file.display(),
        marker = marker
    );
    let ext_bin = plat_bin.join("oms-ext-demo");
    let cli_bin = plat_bin.join("om-demo");
    fs::write(&ext_bin, ext_script)?;
    fs::write(&cli_bin, cli_script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&ext_bin, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(&cli_bin, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(unix)]
struct AutoDemoConnector {
    task: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl AutoDemoConnector {
    fn spawn(ext_data_dir: PathBuf) -> Result<Self, Box<dyn std::error::Error>> {
        let reg = ExtensionRegistration::new(Source::new(SourceId::new("ext:demo")?, "extension"))
            .with_control_services(["demo"]);
        let task = tokio::spawn(async move {
            let mut last_token = String::new();
            let mut active_conn = None;
            let token_path = ext_data_dir.join("token.txt");
            let endpoint_path = ext_data_dir.join("endpoint.txt");
            loop {
                if let (Ok(token), Ok(endpoint)) = (
                    tokio::fs::read_to_string(&token_path).await,
                    tokio::fs::read_to_string(&endpoint_path).await,
                ) && !token.is_empty()
                    && !endpoint.is_empty()
                    && token != last_token
                {
                    drop(active_conn.take());
                    if let Ok(client) = OMachineClient::new(ClientConfig::new(&endpoint, &token))
                        && let Ok(conn) = client.connect_extension(reg.clone()).await
                    {
                        last_token = token;
                        active_conn = Some(conn);
                    }
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        });
        Ok(Self { task })
    }
}

#[cfg(unix)]
impl Drop for AutoDemoConnector {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn om_ext_install_dispatch_and_remove_end_to_end() -> TestResult {
    let tmp = TempDir::new("e2e")?;
    let server_dir = tmp.0.join("server");
    let cli_dir = tmp.0.join("cli");
    let bundle_dir = tmp.0.join("bundle");
    let dump_file = tmp.0.join("cli-dump.txt");
    write_demo_bundle(&bundle_dir, &dump_file)?;

    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.storage = StorageSection::InMemory {};
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir,
        config: cfg,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;
    let demo_conn = AutoDemoConnector::spawn(daemon.layout().extensions_dir().join("demo/data"))?;

    let uri = daemon
        .startup_pairing()
        .ok_or("missing startup pairing")?
        .uri
        .clone();
    let target_opts = TargetOptions {
        cli_dir: cli_dir.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let _ = execute_pair_join(
        &target_opts,
        &uri,
        Some("local"),
        Some("test-cli".to_owned()),
        None,
    )
    .await?;

    let cli_dir_str = cli_dir.to_string_lossy().into_owned();
    let bundle_str = bundle_dir.to_string_lossy().into_owned();

    // 1. Non-interactive / --json install without --yes must fail-closed without prompting.
    let cli_no_yes = Cli::try_parse_from([
        "om",
        "--cli-dir",
        &cli_dir_str,
        "--json",
        "ext",
        "install",
        &bundle_str,
    ])?;
    assert!(matches!(
        dispatch(cli_no_yes).await,
        Err(CliError::InvalidArgument(_))
    ));

    // 2. Install with --yes uploads multi-arch bundle and caches companion under
    //    `<cli-dir>/extensions/cache/demo/0.1.0/<sha256>/om-demo` + `bindings.toml`.
    let cli_install = Cli::try_parse_from([
        "om",
        "--cli-dir",
        &cli_dir_str,
        "--json",
        "ext",
        "install",
        &bundle_str,
        "--yes",
        "--allow-unsigned",
    ])?;
    dispatch(cli_install).await?;
    let layout = ClientLayout::new(&cli_dir);
    let cache = ExtensionCliCache::from_layout(&layout);
    let demo_id = ExtensionId::new("demo")?;
    let scope = binding_scope_key(Some(daemon.machine_id()));
    let companion_path = cache
        .resolve(Some(&scope), &demo_id)?
        .ok_or("expected cached companion CLI after install")?;
    assert!(companion_path.is_file());
    assert!(companion_path.starts_with(layout.extension_cache_dir()));
    assert!(layout.extension_bindings_path().is_file());
    verify_incompatible_platform_fails_fast(&tmp.0, &cli_dir_str).await?;

    // 3. `om ext list`, `inspect`, `disable`, `enable`, `reload`, and `om control call ext.list`.
    for tail in [
        &["--json", "ext", "list"][..],
        &["--json", "ext", "inspect", "demo"],
        &["ext", "disable", "demo"],
        &["ext", "enable", "demo"],
        &["ext", "reload", "demo"],
        &["control", "call", "ext.list"],
    ] {
        let mut argv = vec!["om", "--cli-dir", &cli_dir_str];
        argv.extend_from_slice(tail);
        dispatch(Cli::try_parse_from(argv)?).await?;
    }

    // 4. External subcommand dispatch, exit code passthrough, and unpaired --help bypass.
    verify_external_dispatch(&cli_dir_str, &companion_path, &tmp.0, &dump_file).await?;

    // 5. `om ext remove demo` cleans up both server extension and local companion CLI.
    let cli_remove =
        Cli::try_parse_from(["om", "--cli-dir", &cli_dir_str, "ext", "remove", "demo"])?;
    dispatch(cli_remove).await?;
    assert!(!companion_path.exists());

    drop(demo_conn);
    daemon.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
async fn verify_incompatible_platform_fails_fast(tmp_root: &Path, cli_dir_str: &str) -> TestResult {
    let bad_arch_dir = tmp_root.join("bad-arch-bundle");
    fs::create_dir_all(bad_arch_dir.join("bin"))?;
    fs::write(
        bad_arch_dir.join("extension.toml"),
        "schema_version = 2\n[extension]\npackage = \"omachine/other\"\nversion = \"0.1.0\"\nprotocol = \"om-ext/1\"\napi_level = 1\n[runtime.targets.\"plan9-mips64\"]\ncommand = \"bin/ext\"\n",
    )?;
    fs::write(bad_arch_dir.join("bin/ext"), "#!/bin/sh\n")?;
    let bad_arch_str = bad_arch_dir.to_string_lossy().into_owned();
    let cli_bad_arch = Cli::try_parse_from([
        "om",
        "--cli-dir",
        cli_dir_str,
        "ext",
        "install",
        &bad_arch_str,
        "--yes",
    ])?;
    assert!(matches!(
        dispatch(cli_bad_arch).await,
        Err(CliError::InvalidArgument(_))
    ));
    Ok(())
}

#[cfg(unix)]
async fn verify_external_dispatch(
    cli_dir_str: &str,
    companion_path: &Path,
    tmp_root: &Path,
    dump_file: &Path,
) -> TestResult {
    let cli_ext = Cli::try_parse_from([
        "om",
        "--cli-dir",
        cli_dir_str,
        "--json",
        "demo",
        "status",
        "foo",
    ])?;
    dispatch(cli_ext).await?;
    let dumped = fs::read_to_string(dump_file)?;
    assert!(dumped.contains("ARGS=status foo"));
    assert!(dumped.contains("ENDPOINT=http://"));
    assert!(dumped.contains("TOKEN_SET=yes"));
    assert!(dumped.contains("MACHINE=local"));
    assert!(dumped.contains("JSON=1"));

    let cli_fail = Cli::try_parse_from(["om", "--cli-dir", cli_dir_str, "demo", "fail42"])?;
    assert!(matches!(
        dispatch(cli_fail).await,
        Err(CliError::ExternalExit(42))
    ));

    let unpaired_dir = tmp_root.join("unpaired-cli");
    let unpaired_layout = ClientLayout::new(&unpaired_dir);
    let unpaired_cache = ExtensionCliCache::from_layout(&unpaired_layout);
    let cli_bytes = fs::read(companion_path)?;
    let _ = unpaired_cache.install(
        "_adhoc",
        &ExtensionId::new("demo")?,
        "0.1.0",
        &current_platform_target(),
        &cli_bytes,
        1_700_000_000_000,
    )?;
    let unpaired_str = unpaired_dir.to_string_lossy().into_owned();
    let cli_help = Cli::try_parse_from(["om", "--cli-dir", &unpaired_str, "demo", "--help"])?;
    dispatch(cli_help).await?;
    assert_eq!(fs::read_to_string(dump_file)?, "HELP_OK");
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_machine_cli_cache_isolation_gc_integrity_and_multi_endpoint_injection() -> TestResult
{
    let tmp = TempDir::new("multi-machine")?;
    let cli_dir = tmp.0.join("cli");
    let dump_file = tmp.0.join("dump.txt");
    let bundle_v1 = tmp.0.join("bundle-v1");
    let bundle_v2 = tmp.0.join("bundle-v2");
    write_versioned_target_bundle(&bundle_v1, "0.1.0", "V1_BUILD", &dump_file)?;
    write_versioned_target_bundle(&bundle_v2, "0.2.0", "V2_BUILD", &dump_file)?;

    // Start two independent oms daemons (Machine A and Machine B).
    let mut cfg_a = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg_a.server.bind);
    cfg_a.storage = StorageSection::InMemory {};
    let daemon_a = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.join("server-a"),
        config: cfg_a,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;
    let conn_a = AutoDemoConnector::spawn(daemon_a.layout().extensions_dir().join("demo/data"))?;

    let mut cfg_b = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg_b.server.bind);
    cfg_b.storage = StorageSection::InMemory {};
    let daemon_b = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.join("server-b"),
        config: cfg_b,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;
    let conn_b = AutoDemoConnector::spawn(daemon_b.layout().extensions_dir().join("demo/data"))?;

    let target_opts = TargetOptions {
        cli_dir: cli_dir.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let uri_a = daemon_a
        .startup_pairing()
        .ok_or("missing pairing A")?
        .uri
        .clone();
    let uri_b = daemon_b
        .startup_pairing()
        .ok_or("missing pairing B")?
        .uri
        .clone();
    let _ = execute_pair_join(&target_opts, &uri_a, Some("alpha"), None, None).await?;
    let _ = execute_pair_join(&target_opts, &uri_b, Some("beta"), None, None).await?;

    // Inject a dead primary endpoint ahead of beta's live endpoint in `machines.toml` so
    // `om --machine beta demo ...` must propagate BOTH endpoints comma-separated.
    let layout = ClientLayout::new(&cli_dir);
    let store = MachineStore::from_layout(&layout);
    let beta_live = store
        .load_config()?
        .machines
        .get("beta")
        .ok_or("missing beta profile")?
        .endpoints[0]
        .clone();
    store.refresh_identity_metadata(
        "beta",
        None,
        None,
        &["http://127.0.0.1:1".to_owned(), beta_live.clone()],
        None,
    )?;

    let cli_dir_str = cli_dir.to_string_lossy().into_owned();
    let v1_str = bundle_v1.to_string_lossy().into_owned();
    let v2_str = bundle_v2.to_string_lossy().into_owned();
    verify_multi_machine_install_dispatch_and_gc(
        &cli_dir_str,
        &layout,
        &v1_str,
        &v2_str,
        &beta_live,
        &dump_file,
        daemon_a.machine_id(),
        daemon_b.machine_id(),
    )
    .await?;

    drop((conn_a, conn_b));
    daemon_a.shutdown().await?;
    daemon_b.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
async fn verify_multi_machine_install_dispatch_and_gc(
    cli_dir_str: &str,
    layout: &ClientLayout,
    v1_str: &str,
    v2_str: &str,
    beta_live: &str,
    dump_file: &Path,
    mid_a: &proto::MachineId,
    mid_b: &proto::MachineId,
) -> TestResult {
    for (machine, bundle) in [("alpha", v1_str), ("beta", v2_str)] {
        dispatch(Cli::try_parse_from([
            "om",
            "--cli-dir",
            cli_dir_str,
            "--machine",
            machine,
            "ext",
            "install",
            bundle,
            "--yes",
            "--allow-unsigned",
        ])?)
        .await?;
    }

    dispatch(Cli::try_parse_from([
        "om",
        "--cli-dir",
        cli_dir_str,
        "--machine",
        "alpha",
        "demo",
        "ping",
    ])?)
    .await?;
    let dump_a = fs::read_to_string(dump_file)?;
    assert!(dump_a.contains("MARKER=V1_BUILD"));
    assert!(dump_a.contains(&format!("MACHINE_ID={mid_a}")));

    dispatch(Cli::try_parse_from([
        "om",
        "--cli-dir",
        cli_dir_str,
        "--machine",
        "beta",
        "demo",
        "ping",
    ])?)
    .await?;
    let dump_b = fs::read_to_string(dump_file)?;
    assert!(dump_b.contains("MARKER=V2_BUILD"));
    assert!(dump_b.contains(&format!("ENDPOINT=http://127.0.0.1:1,{beta_live}")));

    let cache = ExtensionCliCache::from_layout(layout);
    let demo_id = ExtensionId::new("demo")?;
    let v1_path = cache
        .resolve(Some(&binding_scope_key(Some(mid_a))), &demo_id)?
        .ok_or("missing alpha v1 cache")?;
    let v2_path = cache
        .resolve(Some(&binding_scope_key(Some(mid_b))), &demo_id)?
        .ok_or("missing beta v2 cache")?;
    assert_ne!(v1_path, v2_path);

    dispatch(Cli::try_parse_from([
        "om",
        "--cli-dir",
        cli_dir_str,
        "--machine",
        "alpha",
        "ext",
        "remove",
        "demo",
    ])?)
    .await?;
    assert!(!v1_path.exists());
    assert!(v2_path.is_file());

    // Tampering with beta's cached binary on disk triggers SHA-256 integrity rejection.
    fs::write(&v2_path, b"#!/bin/sh\necho tampered\n")?;
    let tampered_err = dispatch(Cli::try_parse_from([
        "om",
        "--cli-dir",
        cli_dir_str,
        "--machine",
        "beta",
        "demo",
        "ping",
    ])?)
    .await;
    assert!(matches!(tampered_err, Err(CliError::Store(_))));
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn om_ext_search_and_registry_install_downloads_server_bundle_and_companion_cli() -> TestResult
{
    use host::extension::{
        pack_extension_bundle_tar_gz, read_manifest_with_sha256_from_tar_gz, sha256_hex,
    };

    let tmp = TempDir::new("reg-install")?;
    let server_dir = tmp.0.join("server");
    let cli_dir = tmp.0.join("cli");
    let bundle_dir = tmp.0.join("bundle");
    let dump_file = tmp.0.join("cli-dump.txt");
    write_demo_bundle(&bundle_dir, &dump_file)?;

    let (_, archive_bytes) = pack_extension_bundle_tar_gz(&bundle_dir)?;
    let (_, manifest_sha) = read_manifest_with_sha256_from_tar_gz(&archive_bytes)?;
    let archive_sha = sha256_hex(&archive_bytes);
    let cli_bytes = b"#!/bin/sh\necho registry-cli-ok\n".to_vec();
    let cli_sha = sha256_hex(&cli_bytes);
    let platform = proto::current_platform_target();

    let secret_seed = [0x33_u8; 32];
    let public_key = proto::extension::trust::ed25519_public_key_b64(&secret_seed);
    let (reg_addr, reg_task) = spawn_mock_registry_server(
        platform,
        archive_bytes,
        archive_sha,
        manifest_sha,
        cli_bytes,
        cli_sha,
        secret_seed,
    )
    .await?;
    let registry_url = format!("http://{reg_addr}/registry.json");

    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.storage = StorageSection::InMemory {};
    cfg.extensions.allow_private_registry_hosts = vec!["127.0.0.1".to_owned()];
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir,
        config: cfg,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;
    let demo_conn = AutoDemoConnector::spawn(daemon.layout().extensions_dir().join("demo/data"))?;

    let uri = daemon
        .startup_pairing()
        .ok_or("missing startup pairing")?
        .uri
        .clone();
    let target_opts = TargetOptions {
        cli_dir: cli_dir.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let _ = execute_pair_join(
        &target_opts,
        &uri,
        Some("reg"),
        Some("cli".to_owned()),
        None,
    )
    .await?;
    let cli_dir_str = cli_dir.to_string_lossy().into_owned();
    run_om_trust_and_registry_install(&cli_dir, &cli_dir_str, &public_key, &registry_url, &daemon)
        .await?;
    drop(demo_conn);
    daemon.shutdown().await?;
    reg_task.abort();
    Ok(())
}

#[cfg(unix)]
async fn run_om_trust_and_registry_install(
    cli_dir: &Path,
    cli_dir_str: &str,
    public_key: &str,
    registry_url: &str,
    daemon: &ServerDaemon,
) -> TestResult {
    // Register the mock registry/publisher Ed25519 key via `om ext trust add`.
    run_om_json(
        cli_dir_str,
        &[
            "ext",
            "trust",
            "add",
            "--key-id",
            "reg-test-v1",
            "--public-key",
            public_key,
            "--publisher",
            "omachine",
            "--role",
            "registry",
        ],
    )
    .await?;

    // 1. `om ext search` against mock static registry.json succeeds.
    run_om_json(
        cli_dir_str,
        &["ext", "search", "demo", "--registry", registry_url],
    )
    .await?;

    // 2. `om ext install demo --registry <url> --yes` installs on server directly via Url
    //    (zero blob upload from client) and downloads verified standalone companion CLI locally.
    run_om_json(
        cli_dir_str,
        &[
            "ext",
            "install",
            "demo",
            "--registry",
            registry_url,
            "--yes",
        ],
    )
    .await?;

    let layout = ClientLayout::new(cli_dir);
    let cache = ExtensionCliCache::from_layout(&layout);
    let demo_id = ExtensionId::new("demo")?;
    let scope = binding_scope_key(Some(daemon.machine_id()));
    let cached_cli = cache
        .resolve(Some(&scope), &demo_id)?
        .ok_or("expected companion CLI installed from registry")?;
    assert!(fs::read_to_string(&cached_cli)?.contains("registry-cli-ok"));
    Ok(())
}

async fn run_om_json(cli_dir: &str, args: &[&str]) -> TestResult {
    let mut full = vec!["om", "--cli-dir", cli_dir, "--json"];
    full.extend_from_slice(args);
    dispatch(Cli::try_parse_from(full)?).await?;
    Ok(())
}

#[cfg(unix)]
fn build_signed_mock_registry_json(
    platform: &str,
    archive_sha: &str,
    manifest_sha: &str,
    cli_sha: &str,
    secret_seed: &[u8; 32],
) -> Result<Vec<u8>, std::io::Error> {
    let pkg =
        proto::PackageId::new("omachine/demo").map_err(|e| std::io::Error::other(e.to_string()))?;
    let bundle_sig = proto::extension::trust::sign_ed25519_payload(
        secret_seed,
        &proto::extension::trust::bundle_signing_payload(
            &pkg,
            "0.1.0",
            platform,
            archive_sha,
            manifest_sha,
        ),
    );
    let cli_sig = proto::extension::trust::sign_ed25519_payload(
        secret_seed,
        &proto::extension::trust::cli_signing_payload(&pkg, "0.1.0", platform, cli_sha),
    );
    let mut reg_val = serde_json::json!({
        "schema_version": 2,
        "sequence": 1,
        "expires_at_ms": 0,
        "updated_at": "2026-12-06T00:00:00Z",
        "key_id": "reg-test-v1",
        "extensions": [{
            "package": "omachine/demo",
            "version": "0.1.0",
            "name": "Demo Extension",
            "description": "Registry distribution test extension",
            "protocol": proto::wire::EXTENSION_PROTOCOL_VERSION,
            "api_level": proto::wire::EXTENSION_API_LEVEL,
            "permissions": {
                "upcalls": ["control"],
                "control_provide": ["$self"]
            },
            "bundles": {
                platform: {
                    "url": "demo-server.tar.gz",
                    "sha256": archive_sha,
                    "manifest_sha256": manifest_sha,
                    "key_id": "reg-test-v1",
                    "signature": bundle_sig
                }
            },
            "cli": {
                platform: {
                    "url": "om-demo",
                    "sha256": cli_sha,
                    "key_id": "reg-test-v1",
                    "signature": cli_sig
                }
            }
        }]
    });
    let reg_sig = proto::extension::trust::sign_ed25519_payload(
        secret_seed,
        &proto::extension::trust::registry_signing_payload(&reg_val),
    );
    if let Some(obj) = reg_val.as_object_mut() {
        obj.insert("signature".to_owned(), serde_json::json!(reg_sig));
    }
    Ok(reg_val.to_string().into_bytes())
}

#[cfg(unix)]
async fn read_http_head(stream: &mut tokio::net::TcpStream) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;

    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    while buf.len() < 8 * 1024 {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    Ok(buf)
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
async fn spawn_mock_registry_server(
    platform: String,
    archive_bytes: Vec<u8>,
    archive_sha: String,
    manifest_sha: String,
    cli_bytes: Vec<u8>,
    cli_sha: String,
    secret_seed: [u8; 32],
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), std::io::Error> {
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let registry_json = build_signed_mock_registry_json(
        &platform,
        &archive_sha,
        &manifest_sha,
        &cli_sha,
        &secret_seed,
    )?;

    let handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let reg = registry_json.clone();
            let arc = archive_bytes.clone();
            let cli = cli_bytes.clone();
            tokio::spawn(async move {
                let buf = read_http_head(&mut sock).await.unwrap_or_default();
                let line = std::str::from_utf8(&buf)
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or("");
                let (ct, body) = if line.contains("/registry.json") {
                    ("application/json", reg)
                } else if line.contains("/demo-server.tar.gz") {
                    ("application/gzip", arc)
                } else if line.contains("/om-demo") {
                    ("application/octet-stream", cli)
                } else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    Ok((addr, handle))
}

#[cfg(unix)]
fn write_configurable_bundle(bundle_dir: &Path) -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let platform = current_platform_target();
    let plat_bin = bundle_dir.join("bin").join(&platform);
    fs::create_dir_all(&plat_bin)?;
    let manifest = format!(
        r#"
schema_version = 2

[extension]
package = "omachine/cfgdemo"
version = "0.1.0"
name = "Configurable Demo"
protocol = "om-ext/1"
api_level = 1

[runtime.targets."{platform}"]
command = "bin/{platform}/oms-ext-cfgdemo"

[permissions]
upcalls = ["control"]
control_provide = ["$self"]

[config]
schema_version = 1
reload = "hot"
test_action = "$self.test_config"

[[config.fields]]
key = "provider"
type = "enum"
title = "Provider"
options = ["openai", "local"]
default = "openai"
required = true

[[config.fields]]
key = "api_key"
type = "string"
title = "API Key"
secret = true
required = true
visible_when = {{ field = "provider", equals = "openai" }}

[[config.fields]]
key = "quality"
type = "integer"
min = 1
max = 100
default = 80

[[config.fields]]
key = "tags"
type = "string_list"

[[config.fields]]
key = "model"
type = "string"
suggestion_source = "oracle_models"
"#
    );
    fs::write(bundle_dir.join("extension.toml"), manifest)?;
    let ext_script = concat!(
        "#!/bin/sh\n",
        "set -eu\n",
        "trap 'exit 0' TERM INT\n",
        "printf '%s' \"$OMACHINE_EXT_ENDPOINT\" > \"$OMACHINE_EXT_DATA_DIR/endpoint.txt.tmp\"\n",
        "mv \"$OMACHINE_EXT_DATA_DIR/endpoint.txt.tmp\" \"$OMACHINE_EXT_DATA_DIR/endpoint.txt\"\n",
        "printf '%s' \"$OMACHINE_EXT_TOKEN\" > \"$OMACHINE_EXT_DATA_DIR/token.txt.tmp\"\n",
        "mv \"$OMACHINE_EXT_DATA_DIR/token.txt.tmp\" \"$OMACHINE_EXT_DATA_DIR/token.txt\"\n",
        "while true; do sleep 60 >/dev/null 2>&1 & wait $! || true; done\n",
    );
    let ext_bin = plat_bin.join("oms-ext-cfgdemo");
    fs::write(&ext_bin, ext_script)?;
    fs::set_permissions(&ext_bin, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(unix)]
struct ConfigDemoConnector {
    task: tokio::task::JoinHandle<()>,
    active_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

#[cfg(unix)]
impl ConfigDemoConnector {
    fn spawn(ext_data_dir: PathBuf) -> Result<Self, Box<dyn std::error::Error>> {
        let reg =
            ExtensionRegistration::new(Source::new(SourceId::new("ext:cfgdemo")?, "extension"))
                .with_control_services(["cfgdemo"]);
        let active_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let active_bg = Arc::clone(&active_task);
        let task = tokio::spawn(async move {
            let mut last_token = String::new();
            let token_path = ext_data_dir.join("token.txt");
            let endpoint_path = ext_data_dir.join("endpoint.txt");
            loop {
                if let (Ok(token), Ok(endpoint)) = (
                    tokio::fs::read_to_string(&token_path).await,
                    tokio::fs::read_to_string(&endpoint_path).await,
                ) && !token.is_empty()
                    && !endpoint.is_empty()
                    && token != last_token
                {
                    if let Ok(mut guard) = active_bg.lock()
                        && let Some(prev) = guard.take()
                    {
                        prev.abort();
                    }
                    if let Ok(client) = OMachineClient::new(ClientConfig::new(&endpoint, &token))
                        && let Ok(mut conn) = client.connect_extension(reg.clone()).await
                    {
                        last_token = token;
                        let inner = tokio::spawn(async move {
                            while let Some(Ok(frame)) = conn.recv().await {
                                if let proto::wire::ExtensionServerFrame::ControlInvoke {
                                    call_id,
                                    action,
                                    ..
                                } = frame
                                    && action == "test_config"
                                {
                                    let _ = conn
                                        .sender()
                                        .send_control_result(
                                            call_id,
                                            serde_json::json!({
                                                "ok": true,
                                                "message": "cli probe ok"
                                            }),
                                        )
                                        .await;
                                }
                            }
                        });
                        if let Ok(mut guard) = active_bg.lock() {
                            if let Some(prev) = guard.replace(inner) {
                                prev.abort();
                            }
                        } else {
                            inner.abort();
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        });
        Ok(Self { task, active_task })
    }
}

#[cfg(unix)]
impl Drop for ConfigDemoConnector {
    fn drop(&mut self) {
        self.task.abort();
        if let Ok(mut guard) = self.active_task.lock()
            && let Some(inner) = guard.take()
        {
            inner.abort();
        }
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn om_ext_config_show_set_secret_file_test_and_unset_end_to_end() -> TestResult {
    let tmp = TempDir::new("ext-cfg")?;
    let server_dir = tmp.0.join("server");
    let cli_dir = tmp.0.join("cli");
    let bundle_dir = tmp.0.join("cfgdemo-bundle");
    write_configurable_bundle(&bundle_dir)?;

    let manifest_raw = fs::read_to_string(bundle_dir.join("extension.toml"))?;
    let manifest: proto::ExtensionManifest = toml::from_str(&manifest_raw)?;
    let cfgdemo_id = manifest.default_extension_id()?;
    let card = o_machine_cli::cli::ui::render_extension_permissions_card(
        &manifest,
        &cfgdemo_id,
        host::theme::ColorMode::Plain,
    );
    assert!(card.contains("Config"));
    assert!(card.contains("5 field(s) (1 secret)"));
    assert!(card.contains("test=$self.test_config"));

    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.storage = StorageSection::InMemory {};
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir,
        config: cfg,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;
    let conn = ConfigDemoConnector::spawn(daemon.layout().extensions_dir().join("cfgdemo/data"))?;

    let uri = daemon
        .startup_pairing()
        .ok_or("missing startup pairing")?
        .uri
        .clone();
    let target_opts = TargetOptions {
        cli_dir: cli_dir.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let _ = execute_pair_join(&target_opts, &uri, Some("local"), None, None).await?;
    let target = o_machine_cli::ConnectionTarget::resolve(&target_opts)?;

    let cli_dir_str = cli_dir.to_string_lossy().into_owned();
    let bundle_str = bundle_dir.to_string_lossy().into_owned();
    let secret_file = tmp.0.join("api-key.txt");
    fs::write(&secret_file, "sk-cli-secret-999\n")?;
    let secret_file_spec = format!("api_key={}", secret_file.display());

    verify_ext_config_cli_flow(&target, &cli_dir_str, &bundle_str, &secret_file_spec).await?;

    drop(conn);
    daemon.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
async fn run_ext_cli(cli_dir_str: &str, subcmd: &[&str]) -> TestResult {
    let mut cmd = vec!["om", "--cli-dir", cli_dir_str];
    cmd.extend_from_slice(subcmd);
    dispatch(Cli::try_parse_from(cmd)?).await?;
    Ok(())
}

#[cfg(unix)]
async fn verify_ext_config_cli_flow(
    target: &o_machine_cli::ConnectionTarget,
    cli_dir_str: &str,
    bundle_str: &str,
    secret_file_spec: &str,
) -> TestResult {
    // 1. Install enters NeedsConfig cleanly with `--yes --allow-unsigned`.
    run_ext_cli(
        cli_dir_str,
        &["ext", "install", bundle_str, "--yes", "--allow-unsigned"],
    )
    .await?;
    let detail = target.client.extensions().get("cfgdemo").await?;
    let proto::ExtensionManagement::Supervised {
        state,
        missing_config,
        ..
    } = &detail.summary.management
    else {
        return Err("expected Supervised management for cfgdemo".into());
    };
    assert_eq!(*state, proto::ExtensionRuntimeState::NeedsConfig);
    assert_eq!(*missing_config, vec!["api_key".to_owned()]);

    // 2. Inspect, list, and config show (bare `om --json ext config cfgdemo` falls back to show).
    for sub in [
        &["ext", "list"][..],
        &["ext", "inspect", "cfgdemo"],
        &["ext", "config", "cfgdemo", "show"],
        &["--json", "ext", "config", "cfgdemo"],
        &["--json", "ext", "config", "cfgdemo", "show"],
    ] {
        run_ext_cli(cli_dir_str, sub).await?;
    }

    // 3. Atomic `set` with typed values + `--secret-file` satisfies config and auto-starts extension.
    run_ext_cli(
        cli_dir_str,
        &[
            "ext",
            "config",
            "cfgdemo",
            "set",
            "quality=95",
            "tags=hero,thumb",
            "--secret-file",
            secret_file_spec,
        ],
    )
    .await?;
    let view = target.client.extensions().config_get("cfgdemo").await?;
    assert_eq!(view.missing_required, Vec::<String>::new());
    assert_eq!(
        view.effective_values.get("quality"),
        Some(&serde_json::json!(95))
    );
    assert_eq!(
        view.effective_values.get("tags"),
        Some(&serde_json::json!(["hero", "thumb"]))
    );
    assert!(view.secrets.get("api_key").is_some_and(|s| s.is_set));

    // 4. `om ext config cfgdemo test` runs `cfgdemo.test_config` successfully.
    run_ext_cli(cli_dir_str, &["ext", "config", "cfgdemo", "test"]).await?;
    run_ext_cli(cli_dir_str, &["--json", "ext", "config", "cfgdemo", "test"]).await?;

    // 5. `om ext config cfgdemo unset api_key` transitions cleanly back to NeedsConfig.
    run_ext_cli(
        cli_dir_str,
        &["ext", "config", "cfgdemo", "unset", "api_key"],
    )
    .await?;
    let after_unset = target.client.extensions().get("cfgdemo").await?;
    let proto::ExtensionManagement::Supervised {
        state: unset_state,
        missing_config: unset_missing,
        ..
    } = &after_unset.summary.management
    else {
        return Err("expected Supervised management for cfgdemo after unset".into());
    };
    assert_eq!(*unset_state, proto::ExtensionRuntimeState::NeedsConfig);
    assert_eq!(*unset_missing, vec!["api_key".to_owned()]);

    // 6. Remove wipes bundle + config + vault.
    run_ext_cli(cli_dir_str, &["ext", "remove", "cfgdemo"]).await
}
