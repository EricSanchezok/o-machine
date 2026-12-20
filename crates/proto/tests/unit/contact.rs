// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Contact wire validation tests for profile IDs, message freshness, recipients, and attachments.

use base64::Engine as _;
use proto::contact::{
    ContactMemoryRecallRequest, ContactMemoryRecallResponse, valid_profile_id,
    validate_contact_envelope, validate_contact_memory_recall_request,
    validate_contact_memory_recall_response,
};
use proto::identity::{
    IdentityLog, IdentityProfile, IdentitySignature, IdentitySnapshot, SignedIdentityProfile,
};
use proto::{
    ContactAttachment, ContactEnvelope, ContactInvitation, ContactInvitationLink,
    ContactMessagePart, ContactUnsignedEnvelope, ContactUnsignedInvitation,
    ContactUnsignedInvitationRedemption, MachineId, SourceId,
};

use crate::TestResult;

fn identity(machine_id: &MachineId) -> IdentitySnapshot {
    IdentitySnapshot {
        machine_id: machine_id.clone(),
        log: IdentityLog {
            machine_id: machine_id.clone(),
            events: Vec::new(),
        },
        profile: SignedIdentityProfile {
            profile: IdentityProfile {
                machine_id: machine_id.clone(),
                version: 1,
                display_name: Some("Test machine".to_owned()),
                handle: None,
                endpoints: vec!["https://example.test".to_owned()],
                updated_at: 1_700_000_000_000,
            },
            signature: String::new(),
        },
        proof: None,
    }
}

fn envelope(
    recipient: MachineId,
    sender: &MachineId,
    part: ContactMessagePart,
) -> Result<ContactEnvelope, Box<dyn std::error::Error>> {
    let message = ContactUnsignedEnvelope {
        version: 1,
        message_id: "cm_0123456789abcdef".to_owned(),
        sender_machine_id: sender.clone(),
        sender_profile_id: "codex".to_owned(),
        sender_source_id: SourceId::new("ext:contact")?,
        recipient_machine_id: recipient,
        recipient_profile_id: None,
        created_at_ms: 10_000,
        expires_at_ms: 20_000,
        thread_id: "ct_0123456789abcdef".to_owned(),
        reply_to: None,
        parts: vec![part],
    };
    Ok(ContactEnvelope {
        message,
        signature: IdentitySignature {
            machine_id: sender.clone(),
            key_seq: 0,
            source_id: SourceId::new("ext:contact")?,
            purpose: "contact.message".to_owned(),
            payload_sha256: String::new(),
            signed_at: 10_000,
            signature: String::new(),
        },
        sender_identity: identity(sender),
    })
}

#[test]
fn profile_ids_accept_only_bounded_ascii_identifiers() {
    for valid in ["codex", "agent_1", "agent.name", "a-b", &"x".repeat(64)] {
        assert!(valid_profile_id(valid), "expected {valid:?} to be valid");
    }
    for invalid in ["", " space", "with/slash", "with@symbol", &"x".repeat(65)] {
        assert!(
            !valid_profile_id(invalid),
            "expected {invalid:?} to be rejected"
        );
    }
}

#[test]
fn contact_memory_contract_bounds_queries_and_curated_results() -> TestResult {
    let request = ContactMemoryRecallRequest {
        bot_id: proto::BotId::new("bot_contact")?,
        peer_machine_id: MachineId::from_sha256_bytes(&[0x35; 32]),
        query: "fact needed to answer".to_owned(),
    };
    validate_contact_memory_recall_request(&request).map_err(std::io::Error::other)?;

    let mut oversized_query = request;
    oversized_query.query = "x".repeat(proto::CONTACT_MEMORY_QUERY_MAX_BYTES + 1);
    assert!(validate_contact_memory_recall_request(&oversized_query).is_err());

    let response = ContactMemoryRecallResponse {
        snippets: vec!["brief owner-approved note".to_owned()],
    };
    validate_contact_memory_recall_response(&response).map_err(std::io::Error::other)?;

    let too_many = ContactMemoryRecallResponse {
        snippets: vec!["note".to_owned(); proto::CONTACT_MEMORY_MAX_SNIPPETS + 1],
    };
    assert!(validate_contact_memory_recall_response(&too_many).is_err());

    let too_large = ContactMemoryRecallResponse {
        snippets: vec!["x".repeat(proto::CONTACT_MEMORY_RESPONSE_MAX_BYTES + 1)],
    };
    assert!(validate_contact_memory_recall_response(&too_large).is_err());
    Ok(())
}

#[test]
fn message_envelope_checks_recipient_expiry_and_attachment_mime() -> TestResult {
    let sender = MachineId::from_sha256_bytes(&[0x11; 32]);
    let recipient = MachineId::from_sha256_bytes(&[0x22; 32]);
    let valid = envelope(
        recipient.clone(),
        &sender,
        ContactMessagePart::Text {
            text: "hello".to_owned(),
        },
    )?;
    validate_contact_envelope(&valid, &recipient, 15_000).map_err(std::io::Error::other)?;
    assert!(validate_contact_envelope(&valid, &sender, 15_000).is_err());
    assert!(validate_contact_envelope(&valid, &recipient, 20_000).is_err());

    let png = b"\x89PNG\r\n\x1a\ncontent";
    let attachment = ContactAttachment {
        mime_type: "image/png".to_owned(),
        byte_length: png.len(),
        name: Some("image.png".to_owned()),
        bytes_base64url: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(png),
    };
    let valid_attachment = envelope(
        recipient.clone(),
        &sender,
        ContactMessagePart::Attachment { attachment },
    )?;
    validate_contact_envelope(&valid_attachment, &recipient, 15_000)
        .map_err(std::io::Error::other)?;

    let mut mismatched = valid_attachment;
    let ContactMessagePart::Attachment { attachment } = &mut mismatched.message.parts[0] else {
        return Err("expected attachment part".into());
    };
    attachment.mime_type = "image/jpeg".to_owned();
    assert!(validate_contact_envelope(&mismatched, &recipient, 15_000).is_err());
    Ok(())
}

#[test]
fn debug_output_redacts_message_bodies_attachments_and_invitation_secrets() -> TestResult {
    let sender = MachineId::from_sha256_bytes(&[0x41; 32]);
    let recipient = MachineId::from_sha256_bytes(&[0x42; 32]);
    let message = envelope(
        recipient.clone(),
        &sender,
        ContactMessagePart::Text {
            text: "private message body".to_owned(),
        },
    )?;
    assert!(!format!("{message:?}").contains("private message body"));

    let unsigned = ContactUnsignedInvitation {
        version: 1,
        invitation_id: "ci_0123456789abcdef".to_owned(),
        expires_at_ms: 20_000,
        inviter_profile_id: "owner".to_owned(),
        inviter_machine_id: sender.clone(),
        secret: "invitation-secret".to_owned(),
    };
    let invitation = ContactInvitation {
        invitation: unsigned,
        inviter_identity: identity(&sender),
        invitation_signature: message.signature.clone(),
    };
    assert!(!format!("{invitation:?}").contains("invitation-secret"));
    let invitation_link = ContactInvitationLink {
        link_version: 1,
        inviter_endpoint: "https://remote.example".to_owned(),
        invitation: invitation.invitation.clone(),
        invitation_signature: invitation.invitation_signature.clone(),
    };
    let uri = invitation_link.to_uri()?;
    assert!(uri.starts_with("om://c/"));
    assert_eq!(ContactInvitationLink::from_uri(&uri)?, invitation_link);
    assert!(!format!("{invitation_link:?}").contains("invitation-secret"));

    let redemption = ContactUnsignedInvitationRedemption {
        invitation_id: "ci_0123456789abcdef".to_owned(),
        secret: "redemption-secret".to_owned(),
        acceptor_profile_id: "codex".to_owned(),
        acceptor_machine_id: recipient,
    };
    assert!(!format!("{redemption:?}").contains("redemption-secret"));
    Ok(())
}
