// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI for secure local Contact profiles and owner-managed contact policy.

use std::path::PathBuf;
use std::process::ExitCode;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use clap::{Parser, Subcommand, ValueEnum};
use proto::{ContactAttachment, ContactRelationship, MachineId, Value};
use sdk::cli::{ExtensionCliTarget, print_cli_error};
use serde::Serialize;

use crate::client::{contact_operation, initialize_profile, operator_operation, remove_profile};
use crate::contract::{
    InboxListRequest, MessageSendRequest, MessageStatusRequest, PeerPolicySetRequest,
};
use crate::env::{detect_color_mode, json_output};

/// Top-level om-contact CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-contact",
    version,
    about = "Exchange messages with other O-Machines through isolated Contact Bots"
)]
pub struct ContactCli {
    /// Connection flags injected by the parent O-Machine CLI.
    #[command(flatten)]
    pub target: ExtensionCliTarget,
    /// Contact operation.
    #[command(subcommand)]
    pub command: ContactCommand,
}

/// Contact CLI operations.
#[derive(Debug, Subcommand)]
pub enum ContactCommand {
    /// Create a scoped local client profile or select an existing one.
    Init {
        /// Local profile name, for example codex or claude.
        #[arg(long)]
        profile: String,
        /// Restrict this profile to these recipient `MachineId`s; repeatable.
        #[arg(long = "allow-contact")]
        allowed_contacts: Vec<String>,
        /// Grant only selected Contact client operations; repeatable.
        #[arg(long = "allow-operation")]
        allowed_operations: Vec<String>,
    },
    /// Create a signed invitation for another O-Machine.
    Invite {
        #[arg(long)]
        profile: String,
    },
    /// Accept an invitation JSON file.
    Accept {
        #[arg(long)]
        profile: String,
        invitation_file: PathBuf,
    },
    /// List verified contacts and receiver-managed relationship levels.
    Contacts {
        #[arg(long)]
        profile: String,
    },
    /// Send a text message to an accepted contact.
    Send {
        #[arg(long)]
        profile: String,
        recipient_machine_id: String,
        text: String,
        #[arg(long)]
        thread_id: Option<String>,
        #[arg(long)]
        reply_to: Option<String>,
        /// Inline attachment declared as MIME=FILE, for example image/png=photo.png.
        #[arg(long = "attachment", value_name = "MIME=FILE")]
        attachments: Vec<String>,
    },
    /// Check whether a sent message is queued, delivered, rejected, or expired.
    Status {
        #[arg(long)]
        profile: String,
        message_id: String,
    },
    /// Show bounded inbox delivery summaries.
    Inbox {
        #[arg(long)]
        profile: String,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        peer_machine_id: Option<String>,
    },
    /// Change the local relationship and inbound message policy for a peer.
    Policy {
        peer_machine_id: String,
        #[arg(value_enum)]
        relationship: RelationshipArgument,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        allow_messages: bool,
        #[arg(long, default_value_t = false)]
        allow_attachments: bool,
        /// Explicitly grant these additional Bot capability groups for the peer.
        #[arg(long = "allow-capability-group")]
        allowed_capability_groups: Vec<String>,
    },
    /// Block a peer and remove its local conversation routing state.
    Revoke { peer_machine_id: String },
    /// Revoke a local CLI profile credential and remove its private local copy.
    ProfileRevoke {
        #[arg(long)]
        profile: String,
    },
}

/// CLI relationship selector.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RelationshipArgument {
    Stranger,
    Friend,
    Family,
}

impl From<RelationshipArgument> for ContactRelationship {
    fn from(value: RelationshipArgument) -> Self {
        match value {
            RelationshipArgument::Stranger => Self::Stranger,
            RelationshipArgument::Friend => Self::Friend,
            RelationshipArgument::Family => Self::Family,
        }
    }
}

/// Runs the companion CLI and prints only bounded operation results.
pub async fn run_cli() -> ExitCode {
    let cli = ContactCli::parse();
    let json_mode = json_output(&cli.target);
    match execute(cli).await {
        Ok(value) => {
            if json_mode {
                match serde_json::to_string_pretty(&value) {
                    Ok(output) => println!("{output}"),
                    Err(error) => {
                        eprintln!("Contact succeeded but response formatting failed: {error}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                print_human_result(&value);
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            print_cli_error(
                json_mode,
                error.code(),
                &error.to_string(),
                detect_color_mode(),
            );
            ExitCode::FAILURE
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn execute(cli: ContactCli) -> crate::contract::Result<Value> {
    let target = &cli.target;
    match cli.command {
        ContactCommand::Init {
            profile,
            allowed_contacts,
            allowed_operations,
        } => {
            let contacts = allowed_contacts
                .iter()
                .map(|value| {
                    MachineId::new(value.trim()).map_err(|error| {
                        crate::contract::ContactError::InvalidArgument(format!(
                            "invalid MachineId: {error}"
                        ))
                    })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let path = initialize_profile(target, &profile, contacts, allowed_operations).await?;
            encode_json(&serde_json::json!({
                "profile_id": profile,
                "credential_file": path,
                "credential": "stored privately; not displayed"
            }))
        }
        ContactCommand::Invite { profile } => {
            contact_operation(target, &profile, "invite.create", Value::Null).await
        }
        ContactCommand::Accept {
            profile,
            invitation_file,
        } => {
            let metadata = std::fs::metadata(&invitation_file).map_err(|error| {
                crate::contract::ContactError::NotFound(format!("read invitation file: {error}"))
            })?;
            if metadata.len() > 256 * 1024 {
                return Err(crate::contract::ContactError::InvalidArgument(
                    "invitation file is too large".to_owned(),
                ));
            }
            let invitation_bytes = std::fs::read(&invitation_file).map_err(|error| {
                crate::contract::ContactError::Storage(format!("read invitation file: {error}"))
            })?;
            let invitation: proto::ContactInvitation = serde_json::from_slice(&invitation_bytes)
                .map_err(|error| {
                    crate::contract::ContactError::InvalidArgument(format!(
                        "invalid invitation JSON: {error}"
                    ))
                })?;
            contact_operation(
                target,
                &profile,
                "invite.accept",
                serde_json::json!({"invitation": invitation}),
            )
            .await
        }
        ContactCommand::Contacts { profile } => {
            contact_operation(target, &profile, "contacts.list", Value::Null).await
        }
        ContactCommand::Send {
            profile,
            recipient_machine_id,
            text,
            thread_id,
            reply_to,
            attachments,
        } => {
            let recipient_machine_id =
                MachineId::new(recipient_machine_id.trim()).map_err(|error| {
                    crate::contract::ContactError::InvalidArgument(format!(
                        "invalid recipient MachineId: {error}"
                    ))
                })?;
            let request = MessageSendRequest {
                profile_id: profile.clone(),
                recipient_machine_id,
                message_id: None,
                text,
                attachments: attachments
                    .iter()
                    .map(|value| parse_attachment(value))
                    .collect::<crate::contract::Result<Vec<_>>>()?,
                thread_id,
                reply_to,
            };
            contact_operation(target, &profile, "message.send", json_value(&request)?).await
        }
        ContactCommand::Status {
            profile,
            message_id,
        } => {
            if !message_id.starts_with("cm_") || message_id.len() > 96 {
                return Err(crate::contract::ContactError::InvalidArgument(
                    "invalid message_id".to_owned(),
                ));
            }
            contact_operation(
                target,
                &profile,
                "message.status",
                json_value(&MessageStatusRequest { message_id })?,
            )
            .await
        }
        ContactCommand::Inbox {
            profile,
            limit,
            peer_machine_id,
        } => {
            let peer_machine_id = peer_machine_id
                .map(|value| {
                    MachineId::new(value.trim()).map_err(|error| {
                        crate::contract::ContactError::InvalidArgument(format!(
                            "invalid peer MachineId: {error}"
                        ))
                    })
                })
                .transpose()?;
            contact_operation(
                target,
                &profile,
                "inbox.list",
                json_value(&InboxListRequest {
                    limit: limit.unwrap_or(20),
                    peer_machine_id,
                })?,
            )
            .await
        }
        ContactCommand::Policy {
            peer_machine_id,
            relationship,
            allow_messages,
            allow_attachments,
            allowed_capability_groups,
        } => {
            let request = PeerPolicySetRequest {
                machine_id: MachineId::new(peer_machine_id.trim()).map_err(|error| {
                    crate::contract::ContactError::InvalidArgument(format!(
                        "invalid MachineId: {error}"
                    ))
                })?,
                relationship: relationship.into(),
                allow_messages,
                allow_attachments,
                allowed_capability_groups,
            };
            operator_operation(target, "policy.set", json_value(&request)?).await
        }
        ContactCommand::Revoke { peer_machine_id } => {
            let machine_id = MachineId::new(peer_machine_id.trim()).map_err(|error| {
                crate::contract::ContactError::InvalidArgument(format!(
                    "invalid MachineId: {error}"
                ))
            })?;
            operator_operation(
                target,
                "contact.revoke",
                serde_json::json!({"machine_id": machine_id}),
            )
            .await
        }
        ContactCommand::ProfileRevoke { profile } => {
            let result = operator_operation(
                target,
                "profile.revoke",
                serde_json::json!({"profile_id": profile}),
            )
            .await?;
            let removed = remove_profile(&profile)?;
            encode_json(
                &serde_json::json!({"revoked": result, "local_credential_removed": removed}),
            )
        }
    }
}

fn print_human_result(value: &Value) {
    match value {
        Value::Array(values) if values.is_empty() => println!("No contacts or messages."),
        Value::String(text) => println!("{text}"),
        other => match serde_json::to_string_pretty(other) {
            Ok(output) => println!("{output}"),
            Err(error) => eprintln!("Contact succeeded but response formatting failed: {error}"),
        },
    }
}

fn encode_json<T: Serialize>(value: &T) -> crate::contract::Result<Value> {
    serde_json::to_value(value).map_err(|error| {
        crate::contract::ContactError::Internal(format!("encode CLI response: {error}"))
    })
}

fn json_value<T: Serialize>(value: &T) -> crate::contract::Result<Value> {
    encode_json(value)
}

fn parse_attachment(value: &str) -> crate::contract::Result<ContactAttachment> {
    let (mime_type, raw_path) = value.split_once('=').ok_or_else(|| {
        crate::contract::ContactError::InvalidArgument(
            "attachment must use MIME=FILE syntax".to_owned(),
        )
    })?;
    let path = PathBuf::from(raw_path);
    let metadata = std::fs::metadata(&path).map_err(|error| {
        crate::contract::ContactError::NotFound(format!("read attachment file: {error}"))
    })?;
    if metadata.len() == 0 || metadata.len() > proto::contact::CONTACT_MAX_ATTACHMENT_BYTES as u64 {
        return Err(crate::contract::ContactError::InvalidArgument(
            "attachment must be non-empty and at most 1 MiB".to_owned(),
        ));
    }
    let bytes = std::fs::read(&path).map_err(|error| {
        crate::contract::ContactError::Storage(format!("read attachment file: {error}"))
    })?;
    if bytes.is_empty() || bytes.len() > proto::contact::CONTACT_MAX_ATTACHMENT_BYTES {
        return Err(crate::contract::ContactError::InvalidArgument(
            "attachment changed size while being read".to_owned(),
        ));
    }
    let name = path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .map(str::to_owned);
    if name.as_ref().is_some_and(|name| name.len() > 255) {
        return Err(crate::contract::ContactError::InvalidArgument(
            "attachment filename exceeds 255 bytes".to_owned(),
        ));
    }
    Ok(ContactAttachment {
        mime_type: mime_type.to_owned(),
        byte_length: bytes.len(),
        name,
        bytes_base64url: URL_SAFE_NO_PAD.encode(bytes),
    })
}
