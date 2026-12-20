// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Portable, bounded message contracts shared by the Contact extension and Gateway.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use std::fmt;

use crate::identity::{IdentitySignature, IdentitySnapshot};
use crate::{BotId, MachineId, SourceId, Value};

/// Current contact message envelope version.
pub const CONTACT_ENVELOPE_VERSION: u16 = 1;
/// Maximum serialized contact envelope accepted by the Gateway (`2 MiB`).
pub const CONTACT_MAX_ENVELOPE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum UTF-8 bytes accepted in one text part (`256 KiB`).
pub const CONTACT_MAX_TEXT_BYTES: usize = 256 * 1024;
/// Maximum bytes accepted in one attachment (`1 MiB`).
pub const CONTACT_MAX_ATTACHMENT_BYTES: usize = 1024 * 1024;
/// Maximum number of message parts.
pub const CONTACT_MAX_MESSAGE_PARTS: usize = 16;
/// Default maximum message lifetime (`7 days`).
pub const CONTACT_MESSAGE_TTL_SECS: i64 = 7 * 24 * 60 * 60;
/// Canonical prefix for QR-shareable Contact invitations (`om://c/<base64url>`).
pub const CONTACT_INVITATION_URI_PREFIX: &str = "om://c/";
/// Maximum encoded Contact invitation URI size.
pub const CONTACT_INVITATION_URI_MAX_BYTES: usize = 16 * 1024;
/// Maximum UTF-8 bytes accepted for a local Contact-to-Memory recall query.
pub const CONTACT_MEMORY_QUERY_MAX_BYTES: usize = 2 * 1024;
/// Maximum curated memory snippets returned to one Contact Bot.
pub const CONTACT_MEMORY_MAX_SNIPPETS: usize = 5;
/// Maximum combined UTF-8 bytes returned from one Contact-to-Memory recall.
pub const CONTACT_MEMORY_RESPONSE_MAX_BYTES: usize = 2 * 1024;

/// Narrow request for the optional local Contact-to-Memory recall interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactMemoryRecallRequest {
    /// Persistent Contact Bot making the request.
    pub bot_id: BotId,
    /// Verified peer identity already bound to this Contact Bot by the Contact extension.
    pub peer_machine_id: MachineId,
    /// Short natural-language query, without caller-selectable bank or history options.
    pub query: String,
}

/// Small curated snippets returned to one Contact Bot from its local Memory extension.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactMemoryRecallResponse {
    /// Curated active memory summaries, already bounded by the Memory provider.
    pub snippets: Vec<String>,
}

/// Validates the portable Contact-to-Memory recall request bounds.
pub fn validate_contact_memory_recall_request(
    request: &ContactMemoryRecallRequest,
) -> Result<(), &'static str> {
    if request.query.trim().is_empty() {
        return Err("contact memory query must not be empty");
    }
    if request.query.len() > CONTACT_MEMORY_QUERY_MAX_BYTES {
        return Err("contact memory query exceeds its byte limit");
    }
    Ok(())
}

/// Validates the portable Contact-to-Memory recall response bounds.
pub fn validate_contact_memory_recall_response(
    response: &ContactMemoryRecallResponse,
) -> Result<(), &'static str> {
    if response.snippets.len() > CONTACT_MEMORY_MAX_SNIPPETS {
        return Err("contact memory response exceeds its snippet limit");
    }
    let response_bytes = response
        .snippets
        .iter()
        .try_fold(0_usize, |total, snippet| total.checked_add(snippet.len()))
        .unwrap_or(usize::MAX);
    if response_bytes > CONTACT_MEMORY_RESPONSE_MAX_BYTES {
        return Err("contact memory response exceeds its byte limit");
    }
    Ok(())
}

/// Receiver-assigned relationship level. A sender cannot set this value.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactRelationship {
    /// Unknown or not yet accepted peer.
    #[default]
    Stranger,
    /// Locally accepted peer.
    Friend,
    /// Locally designated trusted peer.
    Family,
}

/// Untrusted, size-bounded message content delivered through a Contact Bot.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContactMessagePart {
    /// UTF-8 text supplied by the sender.
    Text { text: String },
    /// Small inline attachment, base64url encoded without padding.
    Attachment { attachment: ContactAttachment },
}

impl fmt::Debug for ContactMessagePart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text { text } => formatter
                .debug_struct("Text")
                .field("bytes", &text.len())
                .field("content", &"[REDACTED]")
                .finish(),
            Self::Attachment { attachment } => formatter
                .debug_struct("Attachment")
                .field("mime_type", &attachment.mime_type)
                .field("byte_length", &attachment.byte_length)
                .field("name", &attachment.name)
                .field("bytes", &"[REDACTED]")
                .finish(),
        }
    }
}

/// Attachment metadata and bytes carried inside the signed message envelope.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactAttachment {
    /// Declared media type; the receiver also sniffs the payload before use.
    pub mime_type: String,
    /// Exact decoded byte count.
    pub byte_length: usize,
    /// Optional display name, treated as untrusted text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Base64URL-encoded bytes. The receiver decodes and validates the declared length.
    pub bytes_base64url: String,
}

impl fmt::Debug for ContactAttachment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContactAttachment")
            .field("mime_type", &self.mime_type)
            .field("byte_length", &self.byte_length)
            .field("name", &self.name)
            .field("bytes_base64url", &"[REDACTED]")
            .finish()
    }
}

/// Fields authenticated by the sender's O-Machine identity signature.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactUnsignedEnvelope {
    /// Wire contract version.
    pub version: u16,
    /// Globally unique delivery key used for replay protection and idempotency.
    pub message_id: String,
    /// Sender's existing O-Machine identity.
    pub sender_machine_id: MachineId,
    /// Sender-side named CLI profile, authorized by the sender's Contact extension.
    pub sender_profile_id: String,
    /// Domain-separated identity signing source, normally `ext:contact`.
    pub sender_source_id: SourceId,
    /// Destination O-Machine identity.
    pub recipient_machine_id: MachineId,
    /// Optional destination CLI profile. `None` addresses the machine's Contact inbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_profile_id: Option<String>,
    /// Unix epoch milliseconds when the sender created this envelope.
    pub created_at_ms: i64,
    /// Unix epoch milliseconds after which the receiver must reject delivery.
    pub expires_at_ms: i64,
    /// Conversation key scoped to this peer and profile.
    pub thread_id: String,
    /// Optional ID of the message being answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Bounded untrusted text and attachment parts.
    pub parts: Vec<ContactMessagePart>,
}

impl fmt::Debug for ContactUnsignedEnvelope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContactUnsignedEnvelope")
            .field("version", &self.version)
            .field("message_id", &self.message_id)
            .field("sender_machine_id", &self.sender_machine_id)
            .field("sender_profile_id", &self.sender_profile_id)
            .field("sender_source_id", &self.sender_source_id)
            .field("recipient_machine_id", &self.recipient_machine_id)
            .field("recipient_profile_id", &self.recipient_profile_id)
            .field("created_at_ms", &self.created_at_ms)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("thread_id", &self.thread_id)
            .field("reply_to", &self.reply_to)
            .field("part_count", &self.parts.len())
            .field("parts", &"[REDACTED]")
            .finish()
    }
}

/// Signed federated message envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactEnvelope {
    /// Fields authenticated by `signature`.
    #[serde(flatten)]
    pub message: ContactUnsignedEnvelope,
    /// Signed identity proof from the sender's machine.
    pub signature: IdentitySignature,
    /// Public signed identity history used to verify `signature` offline.
    pub sender_identity: IdentitySnapshot,
}

/// Fields authenticated by the inviter's identity signature.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactUnsignedInvitation {
    /// Invite contract version.
    pub version: u16,
    /// One-time invite identifier.
    pub invitation_id: String,
    /// Expiry as Unix epoch milliseconds.
    pub expires_at_ms: i64,
    /// Inviter's named local client profile.
    pub inviter_profile_id: String,
    /// Inviter's existing O-Machine identity.
    pub inviter_machine_id: MachineId,
    /// One-time random redemption credential; the inviter stores only its digest.
    pub secret: String,
}

impl fmt::Debug for ContactUnsignedInvitation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContactUnsignedInvitation")
            .field("version", &self.version)
            .field("invitation_id", &self.invitation_id)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("inviter_profile_id", &self.inviter_profile_id)
            .field("inviter_machine_id", &self.inviter_machine_id)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

/// Offline contact invitation. The receiver still explicitly accepts it locally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactInvitation {
    /// Authenticated invitation fields.
    #[serde(flatten)]
    pub invitation: ContactUnsignedInvitation,
    /// Inviter's complete verifiable machine identity snapshot.
    pub inviter_identity: IdentitySnapshot,
    /// Inviter's signed identity profile supplies the advertised Gateway endpoint.
    pub invitation_signature: IdentitySignature,
}

/// Compact one-time invitation data carried by an `omachine://` contact link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactInvitationLink {
    /// Contact invitation-link encoding version.
    pub link_version: u16,
    /// Endpoint to fetch the inviter's live signed identity from; acceptance verifies it matches.
    pub inviter_endpoint: String,
    /// Authenticated invitation fields.
    pub invitation: ContactUnsignedInvitation,
    /// Inviter's signature over `invitation`.
    pub invitation_signature: IdentitySignature,
}

/// Failure returned when encoding or parsing a Contact invitation URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContactInvitationUriError {
    InvalidPrefix,
    InvalidEncoding(String),
    InvalidPayload(String),
    UnsupportedVersion(u16),
    TooLarge,
}

impl fmt::Display for ContactInvitationUriError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPrefix => write!(
                formatter,
                "Contact invitation URI must start with '{CONTACT_INVITATION_URI_PREFIX}'"
            ),
            Self::InvalidEncoding(error) => {
                write!(
                    formatter,
                    "invalid Contact invitation URI encoding: {error}"
                )
            }
            Self::InvalidPayload(error) => {
                write!(formatter, "invalid Contact invitation payload: {error}")
            }
            Self::UnsupportedVersion(version) => {
                write!(
                    formatter,
                    "unsupported Contact invitation link version {version}"
                )
            }
            Self::TooLarge => formatter.write_str("Contact invitation URI exceeds its size limit"),
        }
    }
}

impl std::error::Error for ContactInvitationUriError {}

impl ContactInvitationLink {
    /// Encodes this one-time invitation as a compact QR-friendly `om://c/<base64url>` URI.
    pub fn to_uri(&self) -> Result<String, ContactInvitationUriError> {
        if self.link_version != 1 {
            return Err(ContactInvitationUriError::UnsupportedVersion(
                self.link_version,
            ));
        }
        if self.inviter_endpoint.is_empty() || self.inviter_endpoint.len() > 2_048 {
            return Err(ContactInvitationUriError::InvalidPayload(
                "inviter endpoint must be 1 to 2048 bytes".to_owned(),
            ));
        }
        let payload = serde_json::to_vec(self)
            .map_err(|error| ContactInvitationUriError::InvalidPayload(error.to_string()))?;
        let uri = format!(
            "{CONTACT_INVITATION_URI_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(payload)
        );
        if uri.len() > CONTACT_INVITATION_URI_MAX_BYTES {
            return Err(ContactInvitationUriError::TooLarge);
        }
        Ok(uri)
    }

    /// Decodes and validates a compact `om://c/<base64url>` invitation URI.
    pub fn from_uri(uri: &str) -> Result<Self, ContactInvitationUriError> {
        let trimmed = uri.trim();
        if trimmed.len() > CONTACT_INVITATION_URI_MAX_BYTES {
            return Err(ContactInvitationUriError::TooLarge);
        }
        let Some(encoded) = trimmed.strip_prefix(CONTACT_INVITATION_URI_PREFIX) else {
            return Err(ContactInvitationUriError::InvalidPrefix);
        };
        let payload = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|error| ContactInvitationUriError::InvalidEncoding(error.to_string()))?;
        let link: Self = serde_json::from_slice(&payload)
            .map_err(|error| ContactInvitationUriError::InvalidPayload(error.to_string()))?;
        if link.link_version != 1 {
            return Err(ContactInvitationUriError::UnsupportedVersion(
                link.link_version,
            ));
        }
        if link.inviter_endpoint.is_empty() || link.inviter_endpoint.len() > 2_048 {
            return Err(ContactInvitationUriError::InvalidPayload(
                "inviter endpoint must be 1 to 2048 bytes".to_owned(),
            ));
        }
        Ok(link)
    }
}

/// Signed fields used by the invitee to redeem one invitation at its inviter's Contact Gateway.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactUnsignedInvitationRedemption {
    /// Issued invitation identifier.
    pub invitation_id: String,
    /// One-time secret from the signed invitation.
    pub secret: String,
    /// Invitee's local named CLI profile.
    pub acceptor_profile_id: String,
    /// Invitee's existing O-Machine identity.
    pub acceptor_machine_id: MachineId,
}

impl fmt::Debug for ContactUnsignedInvitationRedemption {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContactUnsignedInvitationRedemption")
            .field("invitation_id", &self.invitation_id)
            .field("secret", &"[REDACTED]")
            .field("acceptor_profile_id", &self.acceptor_profile_id)
            .field("acceptor_machine_id", &self.acceptor_machine_id)
            .finish()
    }
}

/// Signed invitation redemption request delivered to the inviter's Contact Gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactInvitationRedemption {
    /// Fields authenticated by the acceptor signature.
    #[serde(flatten)]
    pub redemption: ContactUnsignedInvitationRedemption,
    /// Invitee's complete verifiable machine identity snapshot.
    pub acceptor_identity: IdentitySnapshot,
    /// Domain-separated proof that the invitee's Contact extension issued this redemption.
    pub acceptor_signature: IdentitySignature,
}

/// Idempotent receipt returned after an invitation is redeemed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactInvitationRedemptionReceipt {
    /// Issued invitation identifier.
    pub invitation_id: String,
    /// Verified invitee identity.
    pub acceptor_machine_id: MachineId,
    /// True for first redemption, false for the same invitee retrying it.
    pub accepted: bool,
}

/// Fixed Contact client operation request carried through the contact-only Gateway route.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactClientRequest {
    /// Operation selected from the installed Contact client's allowlist.
    pub operation: String,
    /// Operation-specific typed payload, decoded and validated by Contact.
    #[serde(default)]
    pub payload: Value,
}

/// Signed peer envelope submitted to the Gateway's contact-only ingress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactGatewayIngress {
    /// Signed contact envelope.
    pub envelope: ContactEnvelope,
}

/// Durable-acceptance response returned by the Contact extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactGatewayReceipt {
    /// Accepted message identifier.
    pub message_id: String,
    /// True for a newly persisted message and false for an idempotent retry.
    pub accepted: bool,
    /// Receiver-side status (`pending` or `accepted`).
    pub status: String,
}

/// Validates the bounded wire shape and freshness of a contact envelope.
pub fn validate_contact_envelope(
    envelope: &ContactEnvelope,
    recipient_machine_id: &MachineId,
    now_ms: i64,
) -> Result<(), String> {
    let message = &envelope.message;
    if message.version != CONTACT_ENVELOPE_VERSION {
        return Err(format!(
            "unsupported contact envelope version {}",
            message.version
        ));
    }
    if !valid_opaque_id(&message.message_id, "cm_", 96) {
        return Err("message_id must be a bounded cm_ identifier".to_owned());
    }
    if !valid_profile_id(&message.sender_profile_id) {
        return Err("sender_profile_id is invalid".to_owned());
    }
    if message
        .recipient_profile_id
        .as_deref()
        .is_some_and(|id| !valid_profile_id(id))
    {
        return Err("recipient_profile_id is invalid".to_owned());
    }
    if &message.recipient_machine_id != recipient_machine_id {
        return Err("recipient_machine_id does not match this O-Machine".to_owned());
    }
    if !message.sender_source_id.as_str().starts_with("ext:") {
        return Err("sender_source_id must identify an extension".to_owned());
    }
    if !valid_opaque_id(&message.thread_id, "ct_", 96) {
        return Err("thread_id must be a bounded ct_ identifier".to_owned());
    }
    if message
        .reply_to
        .as_deref()
        .is_some_and(|id| !valid_opaque_id(id, "cm_", 96))
    {
        return Err("reply_to must be a bounded cm_ identifier".to_owned());
    }
    if message.parts.is_empty() || message.parts.len() > CONTACT_MAX_MESSAGE_PARTS {
        return Err(format!(
            "parts must contain 1..={CONTACT_MAX_MESSAGE_PARTS} entries"
        ));
    }
    for (index, part) in message.parts.iter().enumerate() {
        match part {
            ContactMessagePart::Text { text } => {
                if text.trim().is_empty() || text.len() > CONTACT_MAX_TEXT_BYTES {
                    return Err(format!("parts[{index}] text is empty or too large"));
                }
            }
            ContactMessagePart::Attachment { attachment } => {
                if attachment.mime_type.len() > 128
                    || !valid_mime_type(&attachment.mime_type)
                    || attachment.byte_length == 0
                    || attachment.byte_length > CONTACT_MAX_ATTACHMENT_BYTES
                    || attachment.bytes_base64url.len() > CONTACT_MAX_ATTACHMENT_BYTES * 2
                    || attachment
                        .name
                        .as_deref()
                        .is_some_and(|name| name.len() > 255)
                {
                    return Err(format!("parts[{index}] attachment metadata is invalid"));
                }
                let decoded = base64::Engine::decode(
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                    attachment.bytes_base64url.as_bytes(),
                )
                .map_err(|_| format!("parts[{index}] attachment encoding is invalid"))?;
                if decoded.len() != attachment.byte_length {
                    return Err(format!("parts[{index}] attachment byte_length mismatch"));
                }
                if sniff_mime_type(&decoded).as_deref() != Some(attachment.mime_type.as_str()) {
                    return Err(format!("parts[{index}] attachment MIME type mismatch"));
                }
            }
        }
    }

    if message.created_at_ms > now_ms.saturating_add(5 * 60 * 1000) {
        return Err("message creation time is too far in the future".to_owned());
    }
    if message.expires_at_ms <= now_ms {
        return Err("message has expired".to_owned());
    }
    if message.expires_at_ms <= message.created_at_ms
        || message.expires_at_ms.saturating_sub(message.created_at_ms)
            > CONTACT_MESSAGE_TTL_SECS.saturating_mul(1000)
    {
        return Err("message expiry is invalid or exceeds the maximum lifetime".to_owned());
    }
    let serialized_size = serde_json::to_vec(envelope)
        .map_err(|_| "contact envelope could not be serialized".to_owned())?
        .len();
    if serialized_size > CONTACT_MAX_ENVELOPE_BYTES {
        return Err(format!(
            "contact envelope exceeds maximum of {CONTACT_MAX_ENVELOPE_BYTES} bytes"
        ));
    }
    Ok(())
}

/// Returns true for normalized local profile identifiers.
pub fn valid_profile_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn valid_opaque_id(value: &str, prefix: &str, max_len: usize) -> bool {
    value.starts_with(prefix)
        && value.len() <= max_len
        && value[prefix.len()..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        && value.len() > prefix.len()
}

fn valid_mime_type(value: &str) -> bool {
    let Some((kind, subtype)) = value.split_once('/') else {
        return false;
    };
    !kind.is_empty()
        && !subtype.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'+' | b'.'))
}

fn sniff_mime_type(bytes: &[u8]) -> Option<String> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png".to_owned())
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg".to_owned())
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif".to_owned())
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp".to_owned())
    } else if std::str::from_utf8(bytes).is_ok() {
        Some("text/plain".to_owned())
    } else {
        None
    }
}

impl ContactEnvelope {
    /// Serializes the exact unsigned fields signed by the sender.
    pub fn signing_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(&self.message)
            .map_err(|err| format!("serialize contact signing payload: {err}"))
    }
}

impl ContactInvitation {
    /// Serializes the exact unsigned invitation fields signed by the inviter.
    pub fn signing_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(&self.invitation)
            .map_err(|err| format!("serialize contact invitation payload: {err}"))
    }
}

impl ContactInvitationRedemption {
    /// Serializes the exact unsigned redemption fields signed by the invitee.
    pub fn signing_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(&self.redemption)
            .map_err(|err| format!("serialize contact invitation redemption: {err}"))
    }
}
