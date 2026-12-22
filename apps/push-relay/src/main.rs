// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use clap::{Parser, Subcommand};
use om_ext_push::crypto::Secret;
use roamie_push_relay::{Store, config::Deployment, now_ms, provider::Platforms, router};
use std::{
    error::Error, fs::OpenOptions, io::Write as _, net::SocketAddr, path::PathBuf, sync::Arc,
    time::Duration,
};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(name = "roamie-push-relay", version, about)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a storage key at a new path. Never overwrites a key.
    InitKey { path: PathBuf },
    /// Check the deployment and private file formats without contacting providers.
    Check { config: PathBuf },
    /// Listen on the configured address behind a TLS reverse proxy.
    Serve { config: PathBuf },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    match Arguments::parse().command {
        Command::InitKey { path } => {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut file = options.open(path)?;
            file.write_all(Secret::generate().encoded().as_bytes())?;
            file.sync_all()?;
        }
        Command::Check { config } => {
            let config = Deployment::read(&config)?;
            config.storage_key()?;
            Platforms::load(&config)?;
            println!(
                "Configuration validated for {} providers",
                config.routes.len()
            );
        }
        Command::Serve { config } => serve(Deployment::read(&config)?).await?,
    }
    Ok(())
}

async fn serve(config: Deployment) -> Result<(), Box<dyn Error>> {
    let sender = Arc::new(Platforms::load(&config)?);
    let store = Store::open(&config.database, &config.storage_key()?).await?;
    store.prune(now_ms()).await?;
    let service = router(store.clone(), sender).into_make_service_with_connect_info::<SocketAddr>();
    let listener = TcpListener::bind(config.listen).await?;
    println!("Roamie relay v1 listening on {}", listener.local_addr()?);
    let maintenance = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(300)).await;
            if store.prune(now_ms()).await.is_err() {
                eprintln!("Relay storage cleanup failed");
            }
        }
    });
    let result = axum::serve(listener, service)
        .with_graceful_shutdown(shutdown())
        .await;
    maintenance.abort();
    result?;
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
