// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI for secure local Contact profiles and owner-managed contact policy.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use clap::{Parser, Subcommand, ValueEnum};
use proto::{
    ContactAttachment, ContactInvitation, ContactInvitationLink, ContactRelationship, MachineId,
    Value,
};
use sdk::cli::{ExtensionCliTarget, print_cli_error};
use serde::Serialize;

use crate::client::{contact_operation, initialize_profile, operator_operation, remove_profile};
use crate::contract::{
    ContactSummary, ConversationMessageDirection, ConversationMessageSummary,
    ConversationReadRequest, InboxListRequest, InvitationAcceptRequest, MessageDeliveryStatus,
    MessageSendRequest, MessageSendResponse, MessageStatusRequest, PeerNicknameSetRequest,
    PeerPolicySetRequest, ProfileOperationsSetRequest,
};
use crate::env::{detect_color_mode, json_output};

const MAX_INVITATION_LINK_BYTES: usize = proto::contact::CONTACT_INVITATION_URI_MAX_BYTES;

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
    /// Accept a pasted contact invitation link. If omitted, the command prompts for it.
    Accept {
        #[arg(long)]
        profile: String,
        invitation_link: Option<String>,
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
        recipient: String,
        text: String,
        #[arg(long)]
        thread_id: Option<String>,
        #[arg(long)]
        reply_to: Option<String>,
        /// Inline attachment declared as MIME=FILE, for example image/png=photo.png.
        #[arg(long = "attachment", value_name = "MIME=FILE")]
        attachments: Vec<String>,
    },
    /// Set a private local nickname for a contact, or omit the nickname to clear it.
    Rename {
        #[arg(long)]
        profile: String,
        peer: String,
        nickname: Option<String>,
    },
    /// Open an explicit interactive conversation with a contact.
    Chat {
        #[arg(long)]
        profile: String,
        peer: String,
        #[arg(long)]
        thread_id: Option<String>,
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
        /// Allow this accepted contact to use the local Memory bridge when available.
        #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
        memory_enabled: bool,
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
            let path =
                initialize_profile(target, &profile, contacts, allowed_operations.clone()).await?;
            if !allowed_operations.is_empty() {
                operator_operation(
                    target,
                    "profile.operations.set",
                    json_value(&ProfileOperationsSetRequest {
                        profile_id: profile.clone(),
                        allowed_operations: allowed_operations.clone(),
                    })?,
                )
                .await?;
            }
            encode_json(&serde_json::json!({
                "profile_id": profile,
                "credential_file": path,
                "credential": "stored privately; not displayed"
            }))
        }
        ContactCommand::Invite { profile } => {
            let response =
                contact_operation(target, &profile, "invite.create", Value::Null).await?;
            let invitation: ContactInvitation =
                serde_json::from_value(response).map_err(|error| {
                    crate::contract::ContactError::Internal(format!(
                        "decode signed invitation: {error}"
                    ))
                })?;
            let endpoint = invitation
                .inviter_identity
                .profile
                .profile
                .endpoints
                .first()
                .cloned()
                .ok_or_else(|| {
                    crate::contract::ContactError::Identity(
                        "this O-Machine has no advertised Contact endpoint".to_owned(),
                    )
                })?;
            let expires_at_ms = invitation.invitation.expires_at_ms;
            let link = ContactInvitationLink {
                link_version: 1,
                inviter_endpoint: endpoint,
                invitation: invitation.invitation,
                invitation_signature: invitation.invitation_signature,
            };
            let link = encode_invitation_link(&link)?;
            encode_json(&serde_json::json!({
                "shareable_link": link,
                "expires_at_utc": proto::time::format_utc_rfc3339(expires_at_ms)
            }))
        }
        ContactCommand::Accept {
            profile,
            invitation_link,
        } => {
            let invitation_link = match invitation_link {
                Some(link) => link,
                None => read_invitation_link_from_stdin()?,
            };
            let invitation = parse_invitation_link(&invitation_link)?;
            contact_operation(
                target,
                &profile,
                "invite.accept",
                json_value(&InvitationAcceptRequest { invitation })?,
            )
            .await
        }
        ContactCommand::Contacts { profile } => {
            contact_operation(target, &profile, "contacts.list", Value::Null).await
        }
        ContactCommand::Send {
            profile,
            recipient,
            text,
            thread_id,
            reply_to,
            attachments,
        } => {
            let recipient_machine_id = resolve_contact(target, &profile, &recipient).await?;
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
        ContactCommand::Rename {
            profile,
            peer,
            nickname,
        } => {
            let machine_id = resolve_contact(target, &profile, &peer).await?;
            operator_operation(
                target,
                "nickname.set",
                json_value(&PeerNicknameSetRequest {
                    machine_id,
                    nickname,
                })?,
            )
            .await
        }
        ContactCommand::Chat {
            profile,
            peer,
            thread_id,
        } => {
            if json_output(target) {
                return Err(crate::contract::ContactError::InvalidArgument(
                    "interactive contact chat does not support --json".to_owned(),
                ));
            }
            run_chat(target, &profile, &peer, thread_id).await?;
            Ok(Value::Null)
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
            memory_enabled,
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
                memory_enabled,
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

fn encode_invitation_link(link: &ContactInvitationLink) -> crate::contract::Result<String> {
    link.to_uri()
        .map_err(|error| crate::contract::ContactError::InvalidArgument(error.to_string()))
}

fn parse_invitation_link(raw: &str) -> crate::contract::Result<ContactInvitationLink> {
    let normalized = raw
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    if normalized.len() > MAX_INVITATION_LINK_BYTES {
        return Err(crate::contract::ContactError::InvalidArgument(
            "invitation link exceeds its size limit".to_owned(),
        ));
    }
    ContactInvitationLink::from_uri(normalized)
        .map_err(|error| crate::contract::ContactError::InvalidArgument(error.to_string()))
}

fn read_invitation_link_from_stdin() -> crate::contract::Result<String> {
    eprint!("Paste the private Contact invitation link: ");
    io::stderr().flush().map_err(|error| {
        crate::contract::ContactError::Storage(format!("write invitation prompt: {error}"))
    })?;
    let mut link = String::new();
    io::stdin().read_line(&mut link).map_err(|error| {
        crate::contract::ContactError::Storage(format!("read invitation link: {error}"))
    })?;
    if link.len() > MAX_INVITATION_LINK_BYTES {
        return Err(crate::contract::ContactError::InvalidArgument(
            "invitation link exceeds its size limit".to_owned(),
        ));
    }
    Ok(link)
}

async fn resolve_contact(
    target: &ExtensionCliTarget,
    profile: &str,
    peer: &str,
) -> crate::contract::Result<MachineId> {
    if let Ok(machine_id) = MachineId::new(peer.trim()) {
        return Ok(machine_id);
    }
    let contacts = contact_operation(target, profile, "contacts.list", Value::Null).await?;
    let contacts: Vec<ContactSummary> = serde_json::from_value(contacts).map_err(|error| {
        crate::contract::ContactError::Internal(format!("decode Contact list: {error}"))
    })?;
    let nickname = peer.trim().to_lowercase();
    let matches = contacts
        .into_iter()
        .filter(|contact| {
            contact
                .local_nickname
                .as_ref()
                .is_some_and(|candidate| candidate.to_lowercase() == nickname)
        })
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [contact] => Ok(contact.machine_id.clone()),
        [] => Err(crate::contract::ContactError::NotFound(
            "no visible contact has that nickname; use its MachineId or set a local nickname"
                .to_owned(),
        )),
        _ => Err(crate::contract::ContactError::InvalidArgument(
            "more than one visible contact has that nickname".to_owned(),
        )),
    }
}

async fn read_conversation(
    target: &ExtensionCliTarget,
    profile: &str,
    machine_id: &MachineId,
    thread_id: Option<String>,
) -> crate::contract::Result<Vec<ConversationMessageSummary>> {
    let response = contact_operation(
        target,
        profile,
        "conversation.read",
        json_value(&ConversationReadRequest {
            peer_machine_id: machine_id.clone(),
            thread_id,
            limit: 20,
        })?,
    )
    .await?;
    serde_json::from_value(response).map_err(|error| {
        crate::contract::ContactError::Internal(format!("decode conversation history: {error}"))
    })
}

async fn run_chat(
    target: &ExtensionCliTarget,
    profile: &str,
    peer: &str,
    requested_thread_id: Option<String>,
) -> crate::contract::Result<()> {
    let machine_id = resolve_contact(target, profile, peer).await?;
    let initial = read_conversation(target, profile, &machine_id, None).await?;
    let mut thread_id =
        requested_thread_id.or_else(|| initial.last().map(|message| message.thread_id.clone()));
    let history = if thread_id.is_some() {
        read_conversation(target, profile, &machine_id, thread_id.clone()).await?
    } else {
        initial
    };
    let mut displayed = std::collections::HashSet::new();
    print_new_messages(&history, &mut displayed);
    println!(
        "Chat with {}. Enter text to send; /refresh reloads; /quit exits.",
        terminal_safe(peer)
    );
    loop {
        print!("you> ");
        io::stdout().flush().map_err(|error| {
            crate::contract::ContactError::Storage(format!("write chat prompt: {error}"))
        })?;
        let mut line = String::new();
        let bytes = io::stdin().read_line(&mut line).map_err(|error| {
            crate::contract::ContactError::Storage(format!("read chat input: {error}"))
        })?;
        if bytes == 0 {
            break;
        }
        let text = line.trim_end_matches(['\r', '\n']).trim();
        if text == "/quit" {
            break;
        }
        if text == "/refresh" || text.is_empty() {
            let messages =
                read_conversation(target, profile, &machine_id, thread_id.clone()).await?;
            if thread_id.is_none() {
                thread_id = messages.last().map(|message| message.thread_id.clone());
            }
            print_new_messages(&messages, &mut displayed);
            continue;
        }
        let request = MessageSendRequest {
            profile_id: profile.to_owned(),
            recipient_machine_id: machine_id.clone(),
            message_id: None,
            text: text.to_owned(),
            attachments: Vec::new(),
            thread_id: thread_id.clone(),
            reply_to: None,
        };
        let response =
            contact_operation(target, profile, "message.send", json_value(&request)?).await?;
        let receipt: MessageSendResponse = serde_json::from_value(response).map_err(|error| {
            crate::contract::ContactError::Internal(format!("decode send receipt: {error}"))
        })?;
        if receipt.status == MessageDeliveryStatus::Rejected
            || receipt.status == MessageDeliveryStatus::Expired
        {
            println!("Delivery status: {}", delivery_status_name(receipt.status));
        }
        let messages = read_conversation(target, profile, &machine_id, thread_id.clone()).await?;
        if thread_id.is_none() {
            thread_id = messages.last().map(|message| message.thread_id.clone());
        }
        print_new_messages(&messages, &mut displayed);
    }
    println!("Chat closed.");
    Ok(())
}

fn print_new_messages(
    messages: &[ConversationMessageSummary],
    displayed: &mut std::collections::HashSet<String>,
) {
    for message in messages {
        if !displayed.insert(message.message_id.clone()) {
            continue;
        }
        let speaker = match message.direction {
            ConversationMessageDirection::Incoming => "contact",
            ConversationMessageDirection::Outgoing => "you",
        };
        println!(
            "[{}] {speaker}: {}",
            message.created_at_utc,
            terminal_safe(&message.text)
        );
        for attachment in &message.attachments {
            let name = attachment.name.as_deref().unwrap_or("attachment");
            println!(
                "  [{}: {}, {} bytes]",
                terminal_safe(name),
                terminal_safe(&attachment.mime_type),
                attachment.byte_length
            );
        }
        if let Some(status) = message.delivery_status {
            println!("  [delivery: {}]", delivery_status_name(status));
        }
    }
}

fn terminal_safe(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() && character != '\n' && character != '\t' {
                '�'
            } else {
                character
            }
        })
        .collect()
}

const fn delivery_status_name(status: MessageDeliveryStatus) -> &'static str {
    match status {
        MessageDeliveryStatus::Delivered => "delivered",
        MessageDeliveryStatus::Queued => "queued",
        MessageDeliveryStatus::Rejected => "rejected",
        MessageDeliveryStatus::Expired => "expired",
    }
}

fn print_human_result(value: &Value) {
    match value {
        Value::Null => {}
        Value::Array(values) if values.is_empty() => println!("No contacts or messages."),
        Value::String(text) => println!("{text}"),
        Value::Object(object) if object.contains_key("shareable_link") => {
            let link = object
                .get("shareable_link")
                .and_then(Value::as_str)
                .unwrap_or_default();
            println!(
                "Contact invitation link (expires {}):",
                object
                    .get("expires_at_utc")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            );
            println!("{link}");
            println!(
                "\nScan this QR code or copy the link. Treat it as a private, one-time invitation:"
            );
            match qrcode::QrCode::new(link.as_bytes()) {
                Ok(code) => println!(
                    "{}",
                    code.render::<qrcode::render::unicode::Dense1x2>()
                        .quiet_zone(true)
                        .build()
                ),
                Err(_) => println!("QR code is too large; share the link directly."),
            }
        }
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
