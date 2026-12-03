// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! CLI entrypoint for `o-machine-server` (`init`, `serve`, `rotate-key`, `identity`).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use kernel::SystemClock;
use kernel::identity::RecoveryKey;
use o_machine_server::{
    CONFIG_FILE_NAME, Result, RunningServer, ServerError, ServerFileConfig, StartOptions,
    init_identity, load_public_identity, render_terminal_qr, rotate_offline,
};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "o-machine-server",
    version,
    about = "Cloud-authoritative headless O-Machine daemon"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Initialize a new cryptographic `MachineId`, 0600 `signing.key`, starter `config.toml`, and offline Recovery Key.
    Init {
        /// Host data directory for keystore and configuration.
        #[arg(long, default_value_os_t = default_data_dir())]
        data_dir: PathBuf,
        /// Optional human-readable display name.
        #[arg(long)]
        name: Option<String>,
        /// Optional human-readable handle or domain alias (e.g. "eric.dev").
        #[arg(long)]
        handle: Option<String>,
        /// Advertised HTTP(S) endpoints encoded in the signed profile and pairing QR codes.
        #[arg(long = "endpoint")]
        endpoints: Vec<String>,
        /// Overwrite an existing identity keystore if present.
        #[arg(long)]
        force: bool,
    },
    /// Run the headless O-Machine HTTP/WebSocket daemon until SIGINT or SIGTERM.
    Serve {
        /// Host data directory for keystore and default config.toml.
        #[arg(long, default_value_os_t = default_data_dir())]
        data_dir: PathBuf,
        /// Explicit path to config.toml (defaults to `<data-dir>/config.toml`).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Override TCP socket bind address (e.g. "0.0.0.0:8080").
        #[arg(long)]
        bind: Option<String>,
        /// Print an initial admin single-use pairing URI and terminal QR code on startup.
        #[arg(long)]
        bootstrap_pair: bool,
    },
    /// Rotate the 0600 Ed25519 hot signing key offline using your cold Recovery Key without changing `MachineId`.
    RotateKey {
        /// Host data directory containing `identity_log.json` and `signing.key`.
        #[arg(long, default_value_os_t = default_data_dir())]
        data_dir: PathBuf,
        /// Environment variable containing the offline `om-rec-...` Recovery Key.
        #[arg(long, default_value = "OMACHINE_RECOVERY_KEY")]
        recovery_key_env: String,
    },
    /// Print this server's verified `MachineId`, rotation sequence, and signed profile offline.
    Identity {
        /// Host data directory containing `identity_log.json` and `identity_profile.json`.
        #[arg(long, default_value_os_t = default_data_dir())]
        data_dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();
    let cli = Cli::parse();
    if let Err(err) = dispatch(cli.command).await {
        eprintln!("error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn dispatch(cmd: Command) -> Result<()> {
    match cmd {
        Command::Init {
            data_dir,
            name,
            handle,
            endpoints,
            force,
        } => cmd_init(&data_dir, name, handle, endpoints, force),
        Command::Serve {
            data_dir,
            config,
            bind,
            bootstrap_pair,
        } => cmd_serve(data_dir, config, bind, bootstrap_pair).await,
        Command::RotateKey {
            data_dir,
            recovery_key_env,
        } => cmd_rotate_key(&data_dir, &recovery_key_env),
        Command::Identity { data_dir } => cmd_identity(&data_dir),
    }
}

fn cmd_init(
    data_dir: &Path,
    name: Option<String>,
    handle: Option<String>,
    endpoints: Vec<String>,
    force: bool,
) -> Result<()> {
    let now_ms = SystemClock::new().now_ms();
    let (loaded, recovery_key) = init_identity(
        data_dir,
        now_ms,
        name.clone(),
        handle.clone(),
        endpoints.clone(),
        force,
    )?;

    let mut starter = ServerFileConfig::default();
    starter.identity.display_name = name;
    starter.identity.handle = handle;
    starter.server.advertised_endpoints = endpoints;
    let cfg_path = data_dir.join(CONFIG_FILE_NAME);
    let _ = starter.write_starter_if_missing(&cfg_path)?;

    println!("Initialized O-Machine identity at {}", data_dir.display());
    println!("MachineId: {}", loaded.log.machine_id);
    print_recovery_key_banner(&recovery_key);
    Ok(())
}

async fn cmd_serve(
    data_dir: PathBuf,
    config_path: Option<PathBuf>,
    bind: Option<String>,
    bootstrap_pair: bool,
) -> Result<()> {
    let cfg_path = config_path.unwrap_or_else(|| data_dir.join(CONFIG_FILE_NAME));
    let config = ServerFileConfig::load_or_default(&cfg_path)?;

    let mut running = RunningServer::start(StartOptions {
        data_dir,
        config,
        bind_override: bind,
        bootstrap_pair,
        oracle_override: None,
    })
    .await?;

    println!("O-Machine Server listening on {}", running.local_http_url());
    println!("MachineId: {}", running.machine_id());

    if let Some(recovery_key) = running.take_generated_recovery_key() {
        print_recovery_key_banner(&recovery_key);
    }
    if let Some(bootstrap) = running.bootstrap_pairing() {
        println!("\n=== Bootstrap Admin Pairing (single-use) ===");
        println!("URI: {}", bootstrap.uri);
        if let Ok(qr) = render_terminal_qr(&bootstrap.uri) {
            println!("\n{qr}");
        }
    }

    running.wait_for_shutdown_signal().await
}

fn cmd_rotate_key(data_dir: &std::path::Path, recovery_key_env: &str) -> Result<()> {
    let raw = std::env::var(recovery_key_env).map_err(|_| {
        ServerError::InvalidArgument(format!(
            "environment variable '{recovery_key_env}' must hold your offline om-rec-... Recovery Key"
        ))
    })?;
    let recovery = RecoveryKey::from_recovery_string(&raw)?;
    let now_ms = SystemClock::new().now_ms();
    let rotated = rotate_offline(data_dir, &recovery, now_ms)?;

    println!("Rotated signing.key cleanly while preserving MachineId.");
    println!("MachineId: {}", rotated.log.machine_id);
    println!("Active Key Seq: {}", rotated.log.events.len() - 1);
    print_recovery_key_banner(&rotated.recovery_key);
    Ok(())
}

fn cmd_identity(data_dir: &std::path::Path) -> Result<()> {
    let (log, signed) = load_public_identity(data_dir)?;
    let seq = log.events.last().map_or(0, |e| e.seq);
    println!("MachineId: {}", log.machine_id);
    println!("Key Rotation Seq: {seq}");
    println!("Profile Version: {}", signed.profile.version);
    println!(
        "Display Name: {}",
        signed.profile.display_name.as_deref().unwrap_or("<unset>")
    );
    println!(
        "Handle: {}",
        signed.profile.handle.as_deref().unwrap_or("<unset>")
    );
    println!("Endpoints: {:?}", signed.profile.endpoints);
    Ok(())
}

fn print_recovery_key_banner(recovery_key: &RecoveryKey) {
    println!(
        "\nIMPORTANT: Save this offline Recovery Key in a password manager (shown ONCE, never saved to disk):"
    );
    println!("  {}", recovery_key.to_recovery_string());
}

fn default_data_dir() -> PathBuf {
    std::env::var_os("HOME").map_or_else(
        || PathBuf::from(".o-machine"),
        |home| PathBuf::from(home).join(".o-machine"),
    )
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}
