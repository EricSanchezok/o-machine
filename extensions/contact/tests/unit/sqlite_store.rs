// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Durable inbox idempotency, capacity, profile revocation, and invitation redemption tests.

use om_ext_contact::{
    InboundInsertOutcome, InvitationRedemptionOutcome, OutboundDeliveryStatus,
    OutboundQueueOutcome, SqliteContactStore,
};
use proto::identity::{
    IdentityLog, IdentityProfile, IdentitySignature, IdentitySnapshot, SignedIdentityProfile,
};
use proto::{
    ContactEnvelope, ContactMessagePart, ContactRelationship, ContactUnsignedEnvelope, MachineId,
    SourceId,
};
use tempfile::tempdir;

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
                display_name: Some("Remote machine".to_owned()),
                handle: None,
                endpoints: vec!["https://remote.example".to_owned()],
                updated_at: 1_700_000_000_000,
            },
            signature: String::new(),
        },
        proof: None,
    }
}

fn envelope(
    message_id: &str,
    sender: &MachineId,
    recipient: &MachineId,
) -> Result<ContactEnvelope, Box<dyn std::error::Error>> {
    Ok(ContactEnvelope {
        message: ContactUnsignedEnvelope {
            version: 1,
            message_id: message_id.to_owned(),
            sender_machine_id: sender.clone(),
            sender_profile_id: "codex".to_owned(),
            sender_source_id: SourceId::new("ext:contact")?,
            recipient_machine_id: recipient.clone(),
            recipient_profile_id: None,
            created_at_ms: 10_000,
            expires_at_ms: 20_000,
            thread_id: "ct_0123456789abcdef".to_owned(),
            reply_to: None,
            parts: vec![ContactMessagePart::Text {
                text: format!("hello {message_id}"),
            }],
        },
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

fn peer(machine_id: MachineId) -> om_ext_contact::store::PeerRecord {
    om_ext_contact::store::PeerRecord {
        machine_id,
        display_name: Some("Remote machine".to_owned()),
        identity_json: "{}".to_owned(),
        endpoint: "https://remote.example".to_owned(),
        remote_profile_ids: vec!["remote".to_owned()],
        local_profile_id: Some("local".to_owned()),
        allowed_capability_groups: Vec::new(),
        relationship: ContactRelationship::Friend,
        allow_messages: true,
        allow_attachments: false,
        pending: false,
    }
}

#[tokio::test]
async fn sqlite_store_uses_private_database_and_parent_permissions() -> TestResult {
    let directory = tempdir()?;
    let database_path = directory.path().join("contact.db");
    let store = SqliteContactStore::open(&database_path).await?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&database_path)?.permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(directory.path())?.permissions().mode() & 0o777,
            0o700
        );
    }

    store.close().await?;
    Ok(())
}

#[tokio::test]
async fn inbox_is_idempotent_ordered_and_bounded() -> TestResult {
    let directory = tempdir()?;
    let store = SqliteContactStore::open(directory.path().join("contact.db")).await?;
    let sender = MachineId::from_sha256_bytes(&[0x11; 32]);
    let recipient = MachineId::from_sha256_bytes(&[0x22; 32]);
    store.put_peer(peer(sender.clone()), 9_999).await?;
    let first = envelope("cm_0000000000000001", &sender, &recipient)?;

    assert_eq!(
        store
            .accept_inbound(first.clone(), 10_000, "pending", 1, 0)
            .await?,
        InboundInsertOutcome::Inserted
    );
    assert_eq!(
        store.accept_inbound(first, 10_001, "pending", 1, 0).await?,
        InboundInsertOutcome::Duplicate
    );
    assert_eq!(
        store
            .accept_inbound(
                envelope("cm_0000000000000002", &sender, &recipient)?,
                10_002,
                "pending",
                1,
                0,
            )
            .await?,
        InboundInsertOutcome::Full
    );
    assert_eq!(
        store
            .next_pending()
            .await?
            .ok_or("expected pending message")?
            .message_id,
        "cm_0000000000000001"
    );
    let page = store.list_inbox(10, None, None).await?;
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].message_id, "cm_0000000000000001");
    assert_eq!(page[0].status, "pending");
    assert_eq!(
        store
            .list_inbox(10, None, Some("local".to_owned()))
            .await?
            .len(),
        1
    );
    assert_eq!(
        store
            .list_inbox(10, None, Some("other".to_owned()))
            .await?
            .len(),
        0
    );
    store
        .mark_routed("cm_0000000000000001".to_owned(), "bot-contact-1".to_owned())
        .await?;
    assert!(store.next_pending().await?.is_none());
    store.close().await?;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn invitation_redemption_is_atomic_single_use_and_profile_scoped() -> TestResult {
    let directory = tempdir()?;
    let store = SqliteContactStore::open(directory.path().join("contact.db")).await?;
    let inviter = MachineId::from_sha256_bytes(&[0x31; 32]);
    let first_acceptor = MachineId::from_sha256_bytes(&[0x32; 32]);
    let second_acceptor = MachineId::from_sha256_bytes(&[0x33; 32]);
    store
        .create_profile(
            "owner".to_owned(),
            "credential-hash".to_owned(),
            Vec::new(),
            vec!["invite.create".to_owned()],
            1_000,
        )
        .await?;
    store
        .issue_invitation(
            "ci_0123456789abcdef".to_owned(),
            "secret-hash".to_owned(),
            "owner".to_owned(),
            inviter.clone(),
            50_000,
        )
        .await?;
    let redeemed = store
        .redeem_invitation(
            "ci_0123456789abcdef".to_owned(),
            "secret-hash".to_owned(),
            "owner".to_owned(),
            inviter.clone(),
            peer(first_acceptor.clone()),
            2_000,
        )
        .await?;
    assert_eq!(redeemed, Some(InvitationRedemptionOutcome::Accepted));

    let mut receiver_policy = store
        .get_peer(first_acceptor.clone())
        .await?
        .ok_or("expected accepted peer")?;
    receiver_policy.relationship = ContactRelationship::Family;
    receiver_policy.allow_messages = false;
    store.put_peer(receiver_policy, 2_000).await?;

    let duplicate = store
        .redeem_invitation(
            "ci_0123456789abcdef".to_owned(),
            "secret-hash".to_owned(),
            "owner".to_owned(),
            inviter.clone(),
            peer(first_acceptor.clone()),
            2_001,
        )
        .await?;
    assert_eq!(duplicate, Some(InvitationRedemptionOutcome::Duplicate));
    let retained_policy = store
        .get_peer(first_acceptor.clone())
        .await?
        .ok_or("expected retained peer policy")?;
    assert_eq!(retained_policy.relationship, ContactRelationship::Family);
    assert!(!retained_policy.allow_messages);

    let second = store
        .redeem_invitation(
            "ci_0123456789abcdef".to_owned(),
            "secret-hash".to_owned(),
            "owner".to_owned(),
            inviter.clone(),
            peer(second_acceptor),
            2_002,
        )
        .await?;
    assert_eq!(second, None);
    assert!(store.get_peer(first_acceptor).await?.is_some());

    let mut local_peer = peer(MachineId::from_sha256_bytes(&[0x35; 32]));
    local_peer.remote_profile_ids = vec!["inviter".to_owned()];
    local_peer.local_profile_id = Some("first_profile".to_owned());
    assert!(
        store
            .consume_invitation(
                "ci_1111111111111111".to_owned(),
                inviter.clone(),
                local_peer.clone(),
                2_500,
            )
            .await?
    );
    local_peer.local_profile_id = Some("second_profile".to_owned());
    assert!(
        !store
            .consume_invitation(
                "ci_1111111111111111".to_owned(),
                inviter.clone(),
                local_peer.clone(),
                2_501,
            )
            .await?
    );
    let bound_peer = store
        .get_peer(local_peer.machine_id.clone())
        .await?
        .ok_or("expected locally accepted peer")?;
    assert_eq!(
        bound_peer.local_profile_id.as_deref(),
        Some("first_profile")
    );

    store.revoke_profile("owner".to_owned(), 3_000).await?;
    let revoked = store
        .redeem_invitation(
            "ci_0123456789abcdef".to_owned(),
            "secret-hash".to_owned(),
            "owner".to_owned(),
            inviter,
            peer(MachineId::from_sha256_bytes(&[0x34; 32])),
            3_001,
        )
        .await?;
    assert_eq!(revoked, None);
    store.close().await?;
    Ok(())
}

#[tokio::test]
async fn profile_rate_limit_counts_new_ids_but_allows_idempotent_retries() -> TestResult {
    let directory = tempdir()?;
    let store = SqliteContactStore::open(directory.path().join("contact.db")).await?;
    let recipient = MachineId::from_sha256_bytes(&[0x41; 32]);
    for index in 0..30 {
        assert!(
            store
                .authorize_profile_send(
                    "codex".to_owned(),
                    format!("cm_{index:016x}"),
                    recipient.clone(),
                    10_000,
                )
                .await?
        );
    }
    assert!(
        !store
            .authorize_profile_send(
                "codex".to_owned(),
                "cm_0000000000000030".to_owned(),
                recipient.clone(),
                10_001,
            )
            .await?
    );
    assert!(
        store
            .authorize_profile_send(
                "codex".to_owned(),
                "cm_0000000000000000".to_owned(),
                recipient.clone(),
                10_002,
            )
            .await?
    );
    assert!(
        store
            .authorize_profile_send(
                "codex".to_owned(),
                "cm_0000000000000030".to_owned(),
                recipient,
                80_001,
            )
            .await?
    );
    store.close().await?;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn outbound_queue_is_durable_idempotent_ordered_and_bounded() -> TestResult {
    let directory = tempdir()?;
    let store = SqliteContactStore::open(directory.path().join("contact.db")).await?;
    let sender = MachineId::from_sha256_bytes(&[0x51; 32]);
    let recipient = MachineId::from_sha256_bytes(&[0x52; 32]);
    let first_thread = store
        .get_or_create_outbound_thread(
            "codex".to_owned(),
            recipient.clone(),
            "ct_0000000000000051".to_owned(),
            9_000,
        )
        .await?;
    let reused_thread = store
        .get_or_create_outbound_thread(
            "codex".to_owned(),
            recipient.clone(),
            "ct_0000000000000052".to_owned(),
            9_001,
        )
        .await?;
    assert_eq!(first_thread, reused_thread);
    store.revoke_profile("codex".to_owned(), 9_002).await?;
    let replacement_thread = store
        .get_or_create_outbound_thread(
            "codex".to_owned(),
            recipient.clone(),
            "ct_0000000000000053".to_owned(),
            9_003,
        )
        .await?;
    assert_ne!(first_thread, replacement_thread);
    let first = envelope("cm_0000000000000051", &sender, &recipient)?;

    assert_eq!(
        store
            .queue_outbound(
                first.clone(),
                "https://remote.example".to_owned(),
                10_000,
                1,
                0,
            )
            .await?,
        OutboundQueueOutcome::Queued
    );
    assert_eq!(
        store
            .queue_outbound(
                first.clone(),
                "https://remote.example".to_owned(),
                10_001,
                1,
                0,
            )
            .await?,
        OutboundQueueOutcome::Queued
    );
    let mut conflicting_payload = first.clone();
    conflicting_payload.message.parts = vec![ContactMessagePart::Text {
        text: "different content".to_owned(),
    }];
    assert_eq!(
        store
            .queue_outbound(
                conflicting_payload,
                "https://remote.example".to_owned(),
                10_001,
                1,
                0,
            )
            .await?,
        OutboundQueueOutcome::Conflict
    );
    let mut conflicting_profile = first.clone();
    conflicting_profile.message.sender_profile_id = "other-profile".to_owned();
    assert_eq!(
        store
            .queue_outbound(
                conflicting_profile,
                "https://remote.example".to_owned(),
                10_001,
                1,
                0,
            )
            .await?,
        OutboundQueueOutcome::Conflict
    );
    assert!(store.next_outbound(9_999).await?.is_none());
    let queued = store
        .next_outbound(10_001)
        .await?
        .ok_or("expected queued outbound message")?;
    assert_eq!(queued.message_id, "cm_0000000000000051");
    assert_eq!(
        store
            .queue_outbound(
                envelope("cm_0000000000000052", &sender, &recipient)?,
                "https://remote.example".to_owned(),
                10_002,
                1,
                0,
            )
            .await?,
        OutboundQueueOutcome::Full
    );

    store
        .schedule_outbound_retry(queued.message_id.clone(), 1, 11_000, 10_500)
        .await?;
    assert!(store.next_outbound(10_999).await?.is_none());
    assert!(store.next_outbound(11_000).await?.is_some());
    store
        .mark_outbound_delivered(queued.message_id.clone(), 11_001)
        .await?;
    assert_eq!(
        store
            .outbound_status(queued.message_id.clone(), None)
            .await?
            .ok_or("expected delivery status")?
            .status,
        OutboundDeliveryStatus::Delivered
    );
    assert!(
        store
            .outbound_status(queued.message_id.clone(), Some("other".to_owned()))
            .await?
            .is_none()
    );
    assert!(
        store
            .outbound_status(queued.message_id.clone(), Some("codex".to_owned()))
            .await?
            .is_some()
    );
    assert_eq!(
        store
            .queue_outbound(first, "https://remote.example".to_owned(), 11_002, 1, 0,)
            .await?,
        OutboundQueueOutcome::AlreadyDelivered
    );
    assert!(store.get_outbound(queued.message_id).await?.is_none());
    store.close().await?;
    Ok(())
}

#[tokio::test]
async fn profile_credentials_revoke_and_can_be_reissued_without_reusing_old_secret() -> TestResult {
    let directory = tempdir()?;
    let store = SqliteContactStore::open(directory.path().join("contact.db")).await?;
    store
        .create_profile(
            "codex".to_owned(),
            "old-digest".to_owned(),
            Vec::new(),
            vec!["contacts.list".to_owned()],
            1_000,
        )
        .await?;
    assert!(
        store
            .authorize_profile("old-digest".to_owned())
            .await?
            .is_some()
    );
    assert!(store.revoke_profile("codex".to_owned(), 2_000).await?);
    assert!(
        store
            .authorize_profile("old-digest".to_owned())
            .await?
            .is_none()
    );

    store
        .create_profile(
            "codex".to_owned(),
            "new-digest".to_owned(),
            Vec::new(),
            vec!["contacts.list".to_owned()],
            3_000,
        )
        .await?;
    assert!(
        store
            .authorize_profile("old-digest".to_owned())
            .await?
            .is_none()
    );
    assert!(
        store
            .authorize_profile("new-digest".to_owned())
            .await?
            .is_some()
    );
    store.close().await?;
    Ok(())
}
