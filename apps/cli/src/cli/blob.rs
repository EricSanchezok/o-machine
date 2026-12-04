// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binary blob inspection, download, and cleanup subcommands:
//! `om blob { head | download | sweep }`.

use std::path::PathBuf;

use clap::{Args, Subcommand};
use host::fs::write_bytes_atomic;
use host::theme::success_badge;
use proto::BlobId;
use serde_json::json;

use crate::cli::ui::{format_bytes, print_blob_meta_card, print_blob_sweep_report, print_json};
use crate::env::detect_color_mode;
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om blob`.
#[derive(Debug, Subcommand)]
pub enum BlobCommand {
    /// Inspect blob MIME, filename, byte size, and pin state without downloading bytes.
    Head(BlobIdArgs),
    /// Download a binary blob directly to a local file (crash-safe atomic write).
    Download(BlobDownloadArgs),
    /// Sweep expired unpinned ephemeral blobs on the connected server.
    Sweep(BlobSweepArgs),
}

/// Shared `BlobId` argument for `blob head`.
#[derive(Debug, Args)]
pub struct BlobIdArgs {
    /// Content-addressed `BlobId` (`"sha256:<64-hex>"`).
    pub id: String,
}

/// CLI arguments for `om blob download`.
#[derive(Debug, Args)]
pub struct BlobDownloadArgs {
    /// Content-addressed `BlobId` (`"sha256:<64-hex>"`).
    pub id: String,
    /// Destination file path on local disk.
    #[arg(short = 'o', long = "out")]
    pub out: PathBuf,
}

/// CLI arguments for `om blob sweep`.
#[derive(Debug, Args)]
pub struct BlobSweepArgs {
    /// Optional retention horizon override in seconds (defaults to server `ephemeral_blob_ttl`).
    #[arg(long)]
    pub ttl_secs: Option<u64>,
}

/// Executes a `blob` subcommand.
pub async fn run_blob(target_opts: &TargetOptions, cmd: BlobCommand, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        BlobCommand::Head(args) => {
            let id = BlobId::new(&args.id)?;
            let meta = target.client.blobs().head(&id).await?;
            if json_out {
                print_json(&meta)?;
            } else {
                print_blob_meta_card(&meta);
            }
        }
        BlobCommand::Download(args) => {
            let id = BlobId::new(&args.id)?;
            let blob = target.client.blobs().download(&id).await?;
            write_bytes_atomic(&args.out, &blob.bytes)?;
            let size = u64::try_from(blob.bytes.len()).unwrap_or(u64::MAX);
            if json_out {
                print_json(&json!({
                    "id": id,
                    "mime": blob.mime,
                    "name": blob.name,
                    "size_bytes": size,
                    "out": args.out,
                }))?;
            } else {
                let mode = detect_color_mode();
                println!(
                    "{}",
                    success_badge(
                        &format!(
                            "Downloaded {} ({}) to {}.",
                            id,
                            format_bytes(size),
                            args.out.display()
                        ),
                        mode
                    )
                );
            }
        }
        BlobCommand::Sweep(args) => {
            let ttl_ms = args
                .ttl_secs
                .map(|secs| i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX));
            let report = target.client.blobs().sweep(ttl_ms).await?;
            if json_out {
                print_json(&report)?;
            } else {
                print_blob_sweep_report(report);
            }
        }
    }
    Ok(())
}
