// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binary blob inspection, upload, download, presigned ticket, and cleanup subcommands:
//! `om blob { head | upload | download | presign | sweep }`.

use std::path::PathBuf;

use bytes::Bytes;
use clap::{Args, Subcommand};
use host::fs::write_bytes_atomic;
use host::theme::success_badge;
use proto::BlobId;
use proto::event::BlobData;
use sdk::BlobDisposition;
use serde_json::json;

use crate::cli::attach::detect_attachment_mime;
use crate::cli::ui::{
    format_bytes, print_blob_meta_card, print_blob_presign_card, print_blob_sweep_report,
    print_json,
};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om blob`.
#[derive(Debug, Subcommand)]
pub enum BlobCommand {
    /// Inspect blob MIME, filename, byte size, and pin state without downloading bytes.
    Head(BlobIdArgs),
    /// Upload a local file directly into `BlobStore` (`POST /v1/blobs`).
    Upload(BlobUploadArgs),
    /// Download a binary blob directly to a local file (crash-safe atomic write).
    Download(BlobDownloadArgs),
    /// Mint a short-lived Ed25519-signed `?ticket=` download URL (`blob.presign`).
    Presign(BlobPresignArgs),
    /// Sweep expired unpinned ephemeral blobs on the connected server.
    Sweep(BlobSweepArgs),
}

/// Shared `BlobId` argument for `blob head`.
#[derive(Debug, Args)]
pub struct BlobIdArgs {
    /// Content-addressed `BlobId` (`"sha256:<64-hex>"`).
    pub id: String,
}

/// CLI arguments for `om blob upload`.
#[derive(Debug, Args)]
pub struct BlobUploadArgs {
    /// Local file path to upload.
    pub path: PathBuf,
    /// Optional explicit IANA MIME type (auto-detected from magic bytes / extension if omitted).
    #[arg(long)]
    pub mime: Option<String>,
    /// Optional filename override stored in blob metadata (defaults to file basename).
    #[arg(long)]
    pub name: Option<String>,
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

/// CLI arguments for `om blob presign`.
#[derive(Debug, Args)]
pub struct BlobPresignArgs {
    /// Content-addressed `BlobId` (`"sha256:<64-hex>"`).
    pub id: String,
    /// Ticket lifetime in seconds (`1..=300`, defaults to `60`).
    #[arg(long)]
    pub ttl_secs: Option<u64>,
    /// Emit `Content-Disposition: attachment` instead of `inline`.
    #[arg(long)]
    pub attachment: bool,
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
        BlobCommand::Upload(args) => run_blob_upload(&target, args, json_out).await?,
        BlobCommand::Download(args) => run_blob_download(&target, args, json_out).await?,
        BlobCommand::Presign(args) => run_blob_presign(&target, args, json_out).await?,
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

async fn run_blob_upload(
    target: &ConnectionTarget,
    args: BlobUploadArgs,
    json_out: bool,
) -> Result<()> {
    let raw = tokio::fs::read(&args.path).await.map_err(|err| {
        CliError::InvalidArgument(format!("cannot read file '{}': {err}", args.path.display()))
    })?;
    let mime = args
        .mime
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || detect_attachment_mime(&args.path, &raw).to_owned(),
            str::to_owned,
        );
    let name = args
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            args.path
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_owned)
        });
    let receipt = target
        .client
        .blobs()
        .upload(BlobData::new(mime, name, Bytes::from(raw)))
        .await?;
    if json_out {
        print_json(&receipt)?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(
                &format!(
                    "Uploaded {} ({}, {})",
                    receipt.id,
                    receipt.mime,
                    format_bytes(receipt.size_bytes)
                ),
                mode
            )
        );
    }
    Ok(())
}

async fn run_blob_download(
    target: &ConnectionTarget,
    args: BlobDownloadArgs,
    json_out: bool,
) -> Result<()> {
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
    Ok(())
}

async fn run_blob_presign(
    target: &ConnectionTarget,
    args: BlobPresignArgs,
    json_out: bool,
) -> Result<()> {
    let id = BlobId::new(&args.id)?;
    let disposition = if args.attachment {
        BlobDisposition::Attachment
    } else {
        BlobDisposition::Inline
    };
    let receipt = target
        .client
        .blobs()
        .presign(&id, args.ttl_secs, disposition)
        .await?;
    let full_url = format!("{}{}", target.client.active_endpoint(), receipt.url_path);
    if json_out {
        print_json(&json!({
            "id": receipt.id,
            "url": full_url,
            "url_path": receipt.url_path,
            "ticket": receipt.ticket,
            "expires_at_ms": receipt.expires_at_ms,
            "disposition": receipt.disposition,
        }))?;
    } else {
        print_blob_presign_card(&receipt, &full_url);
    }
    Ok(())
}
