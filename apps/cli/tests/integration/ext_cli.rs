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

use async_trait::async_trait;
use clap::Parser as _;
use kernel::CancelToken;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use o_machine_cli::cli::pair::execute_pair_join;
use o_machine_cli::cli::{Cli, dispatch};
use o_machine_cli::{CliError, ClientLayout, TargetOptions};
use o_machine_server::{DaemonConfig, DaemonStartOptions, ServerDaemon, StartupPairingPolicy};
use proto::event::{AssistantTurn, Part};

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
    fs::create_dir_all(bundle_dir.join("bin"))?;
    let manifest = r#"
schema_version = 1

[extension]
id = "demo"
version = "0.1.0"
name = "Demo CLI Extension"
protocol = "om-ext/0-alpha"

[runtime]
command = "bin/oms-ext-demo"
cli_command = "bin/om-demo"

[permissions.upcalls]
control = true
control_namespaces = ["demo"]

[permissions.syscalls]
storage = true
"#;
    fs::write(bundle_dir.join("extension.toml"), manifest)?;

    let ext_script = "#!/bin/sh\ntrap 'exit 0' TERM INT\nwhile true; do sleep 1; done\n";
    let cli_script = format!(
        concat!(
            "#!/bin/sh\n",
            "set -eu\n",
            "if [ \"${{1:-}}\" = \"--help\" ]; then\n",
            "  printf 'HELP_OK' > '{dump}'\n",
            "  exit 0\n",
            "fi\n",
            "{{\n",
            "  printf 'ARGS=%s\\n' \"$*\"\n",
            "  printf 'ENDPOINT=%s\\n' \"${{OMACHINE_ENDPOINT:-}}\"\n",
            "  printf 'TOKEN_SET=%s\\n' \"$([ -n \"${{OMACHINE_TOKEN:-}}\" ] && echo yes || echo no)\"\n",
            "  printf 'MACHINE=%s\\n' \"${{OMACHINE_MACHINE:-}}\"\n",
            "  printf 'MACHINE_ID=%s\\n' \"${{OMACHINE_MACHINE_ID:-}}\"\n",
            "  printf 'JSON=%s\\n' \"${{OMACHINE_JSON:-}}\"\n",
            "}} > '{dump}'\n",
            "if [ \"${{1:-}}\" = \"fail42\" ]; then exit 42; fi\n",
        ),
        dump = dump_file.display()
    );
    let ext_bin = bundle_dir.join("bin/oms-ext-demo");
    let cli_bin = bundle_dir.join("bin/om-demo");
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
#[tokio::test]
async fn om_ext_install_dispatch_and_remove_end_to_end() -> TestResult {
    let tmp = TempDir::new("e2e")?;
    let server_dir = tmp.0.join("server");
    let cli_dir = tmp.0.join("cli");
    let bundle_dir = tmp.0.join("bundle");
    let dump_file = tmp.0.join("cli-dump.txt");
    write_demo_bundle(&bundle_dir, &dump_file)?;

    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir,
        config: cfg,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;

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

    // 2. Install with --yes uploads bundle and installs companion <cli-dir>/extensions/om-demo.
    let cli_install = Cli::try_parse_from([
        "om",
        "--cli-dir",
        &cli_dir_str,
        "--json",
        "ext",
        "install",
        &bundle_str,
        "--yes",
    ])?;
    dispatch(cli_install).await?;
    let companion_path = ClientLayout::new(&cli_dir).extension_cli_path("demo")?;
    assert!(companion_path.is_file());

    // 3. `om ext list`, `inspect`, `disable`, `enable`, `reload`, `call ext.list`.
    for argv in [
        vec!["om", "--cli-dir", &cli_dir_str, "--json", "ext", "list"],
        vec![
            "om",
            "--cli-dir",
            &cli_dir_str,
            "--json",
            "ext",
            "inspect",
            "demo",
        ],
        vec!["om", "--cli-dir", &cli_dir_str, "ext", "disable", "demo"],
        vec!["om", "--cli-dir", &cli_dir_str, "ext", "enable", "demo"],
        vec!["om", "--cli-dir", &cli_dir_str, "ext", "reload", "demo"],
        vec!["om", "--cli-dir", &cli_dir_str, "ext", "call", "ext.list"],
    ] {
        dispatch(Cli::try_parse_from(argv)?).await?;
    }

    // 4. External subcommand dispatch, exit code passthrough, and unpaired --help bypass.
    verify_external_dispatch(&cli_dir_str, &companion_path, &tmp.0, &dump_file).await?;

    // 5. `om ext remove demo` cleans up both server extension and local companion CLI.
    let cli_remove =
        Cli::try_parse_from(["om", "--cli-dir", &cli_dir_str, "ext", "remove", "demo"])?;
    dispatch(cli_remove).await?;
    assert!(!companion_path.exists());

    daemon.shutdown().await?;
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
    unpaired_layout.ensure_directories()?;
    fs::copy(companion_path, unpaired_layout.extension_cli_path("demo")?)?;
    let unpaired_str = unpaired_dir.to_string_lossy().into_owned();
    let cli_help = Cli::try_parse_from(["om", "--cli-dir", &unpaired_str, "demo", "--help"])?;
    dispatch(cli_help).await?;
    assert_eq!(fs::read_to_string(dump_file)?, "HELP_OK");
    Ok(())
}
