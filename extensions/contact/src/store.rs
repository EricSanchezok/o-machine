// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private durable Contact state backed by a single-writer SQLite database.

use std::fs;
use std::path::{Path, PathBuf};

use proto::{ContactEnvelope, ContactRelationship, ContactUnsignedEnvelope, MachineId};
use rusqlite::{OptionalExtension as _, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use tokio_rusqlite::Connection as AsyncConnection;

use crate::contract::{ContactError, Result};

const SCHEMA_VERSION: i64 = 3;

/// Authenticated CLI profile data returned after validating a profile credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedProfile {
    pub profile_id: String,
    pub allowed_contacts: Vec<MachineId>,
    pub allowed_operations: Vec<String>,
}

/// Stored peer and receiver-managed policy.
#[allow(clippy::struct_excessive_bools)] // Each flag controls a separate local policy boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRecord {
    pub machine_id: MachineId,
    pub display_name: Option<String>,
    pub local_nickname: Option<String>,
    pub identity_json: String,
    pub endpoint: String,
    /// Remote CLI profiles authorized by local invitation acceptance.
    pub remote_profile_ids: Vec<String>,
    /// Local profile bound to this relationship's invitation.
    pub local_profile_id: Option<String>,
    /// Additional owner-approved Bot capability groups for this relationship.
    pub allowed_capability_groups: Vec<String>,
    pub relationship: ContactRelationship,
    pub allow_messages: bool,
    pub allow_attachments: bool,
    /// Receiver consent for this accepted contact to use the optional local Memory bridge.
    pub memory_enabled: bool,
    pub pending: bool,
}

/// Pending inbox message loaded in FIFO order for durable Bot delivery.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingMessage {
    pub message_id: String,
    pub sender_machine_id: MachineId,
    pub envelope_json: String,
    pub received_at_ms: i64,
    pub bot_id: Option<String>,
}

/// Durable outbound message ready for delivery or a bounded retry.
#[derive(Clone, PartialEq, Eq)]
pub struct QueuedOutboundMessage {
    pub message_id: String,
    pub recipient_machine_id: MachineId,
    pub endpoint: String,
    pub envelope_json: String,
    pub expires_at_ms: i64,
    pub attempts: u32,
    pub next_attempt_at_ms: i64,
}

/// Result of adding a message to the durable outbound queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundQueueOutcome {
    Queued,
    AlreadyDelivered,
    AlreadyFinished,
    Full,
    Conflict,
}

/// Stable status exposed for one sent message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundDeliveryStatus {
    Queued,
    Delivered,
    Rejected,
    Expired,
}

/// Non-sensitive outbound delivery state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessageSummary {
    pub message_id: String,
    pub recipient_machine_id: MachineId,
    pub status: OutboundDeliveryStatus,
    pub attempts: u32,
    pub expires_at_ms: i64,
}

/// Conversation binding looked up by the bound Contact Bot for explicit reply routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationBinding {
    pub peer_machine_id: MachineId,
    pub peer_profile_id: String,
    pub thread_id: String,
    /// Local profile authorized by the contact relationship for replies.
    pub local_profile_id: String,
}

/// Stored message envelope returned only by the explicit local conversation reader.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredConversationMessage {
    pub envelope_json: String,
    pub created_at_ms: i64,
    pub direction: crate::contract::ConversationMessageDirection,
    pub delivery_status: Option<OutboundDeliveryStatus>,
}

/// Durable inbound write result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundInsertOutcome {
    Inserted,
    Duplicate,
    Full,
    RateLimited,
}

/// Invitation redemption state persisted by the inviter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvitationRedemptionOutcome {
    Accepted,
    Duplicate,
}

const MAX_INBOUND_MESSAGES_PER_PEER_PER_MINUTE: i64 = 60;
const MAX_OUTBOUND_MESSAGES_PER_PROFILE_PER_MINUTE: i64 = 30;

/// Persisted, private Contact state.
#[derive(Clone)]
pub struct SqliteContactStore {
    db_path: PathBuf,
    connection: AsyncConnection,
}

impl std::fmt::Debug for SqliteContactStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SqliteContactStore")
            .field("db_path", &self.db_path)
            .finish_non_exhaustive()
    }
}

impl SqliteContactStore {
    /// Opens a private WAL database and applies the current Contact schema.
    // Keep the schema and pragma transaction visible at the storage boundary.
    #[allow(clippy::too_many_lines)]
    pub async fn open(db_path: impl Into<PathBuf>) -> Result<Self> {
        let db_path = db_path.into();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_private_dir(parent)?;
        }
        let connection = AsyncConnection::open(&db_path)
            .await
            .map_err(|error| ContactError::Storage(format!("open contact database: {error}")))?;
        connection
            .call(|connection| {
                connection
                    .execute_batch(
                        "PRAGMA journal_mode = WAL;
                         PRAGMA synchronous = NORMAL;
                         PRAGMA foreign_keys = ON;
                         PRAGMA busy_timeout = 5000;
                         CREATE TABLE IF NOT EXISTS contact_meta (
                             key TEXT PRIMARY KEY,
                             value TEXT NOT NULL
                         );
                         CREATE TABLE IF NOT EXISTS cli_profiles (
                             profile_id TEXT PRIMARY KEY,
                             token_sha256 TEXT NOT NULL,
                             allowed_contacts_json TEXT NOT NULL,
                             allowed_operations_json TEXT NOT NULL,
                             created_at_ms INTEGER NOT NULL,
                             revoked_at_ms INTEGER
                         );
                         CREATE TABLE IF NOT EXISTS peers (
                             machine_id TEXT PRIMARY KEY,
                             display_name TEXT,
                             local_nickname TEXT,
                             identity_json TEXT NOT NULL,
                             endpoint TEXT NOT NULL,
                             remote_profile_ids_json TEXT NOT NULL,
                             local_profile_id TEXT,
                             capability_groups_json TEXT NOT NULL,
                             relationship TEXT NOT NULL,
                             allow_messages INTEGER NOT NULL,
                             allow_attachments INTEGER NOT NULL,
                             memory_enabled INTEGER NOT NULL DEFAULT 0,
                             pending INTEGER NOT NULL,
                             updated_at_ms INTEGER NOT NULL
                         );
                         CREATE TABLE IF NOT EXISTS invitations_used (
                             invitation_id TEXT PRIMARY KEY,
                             inviter_machine_id TEXT NOT NULL,
                             accepted_at_ms INTEGER NOT NULL
                         );
                         CREATE TABLE IF NOT EXISTS issued_invitations (
                             invitation_id TEXT PRIMARY KEY,
                             secret_sha256 TEXT NOT NULL,
                             profile_id TEXT NOT NULL,
                             inviter_machine_id TEXT NOT NULL,
                             expires_at_ms INTEGER NOT NULL,
                             redeemed_by_machine_id TEXT,
                             redeemed_at_ms INTEGER
                         );
                         CREATE TABLE IF NOT EXISTS profile_outbound_rate (
                             profile_id TEXT NOT NULL,
                             message_id TEXT NOT NULL,
                             recipient_machine_id TEXT NOT NULL,
                             created_at_ms INTEGER NOT NULL,
                             PRIMARY KEY(profile_id, message_id, recipient_machine_id)
                         );
                         CREATE INDEX IF NOT EXISTS profile_outbound_rate_window
                             ON profile_outbound_rate(profile_id, created_at_ms);
                         CREATE TABLE IF NOT EXISTS inbox (
                             message_id TEXT PRIMARY KEY,
                             sender_machine_id TEXT NOT NULL,
                             sender_profile_id TEXT NOT NULL,
                             thread_id TEXT NOT NULL,
                             envelope_json TEXT NOT NULL,
                             received_at_ms INTEGER NOT NULL,
                             expires_at_ms INTEGER NOT NULL,
                             status TEXT NOT NULL,
                             rejection_code TEXT,
                             bot_id TEXT
                         );
                         CREATE INDEX IF NOT EXISTS inbox_pending_fifo
                             ON inbox(status, received_at_ms, message_id);
                         CREATE INDEX IF NOT EXISTS inbox_peer_time
                             ON inbox(sender_machine_id, received_at_ms DESC);
                         CREATE TABLE IF NOT EXISTS outbox (
                             message_id TEXT PRIMARY KEY,
                             recipient_machine_id TEXT NOT NULL,
                             sender_profile_id TEXT NOT NULL,
                             endpoint TEXT NOT NULL,
                             envelope_json TEXT NOT NULL,
                             expires_at_ms INTEGER NOT NULL,
                             attempts INTEGER NOT NULL,
                             next_attempt_at_ms INTEGER NOT NULL,
                             status TEXT NOT NULL,
                             created_at_ms INTEGER NOT NULL,
                             updated_at_ms INTEGER NOT NULL
                         );
                         CREATE INDEX IF NOT EXISTS outbox_retry_order
                             ON outbox(status, next_attempt_at_ms, created_at_ms);
                         CREATE TABLE IF NOT EXISTS outbound_threads (
                             profile_id TEXT NOT NULL,
                             recipient_machine_id TEXT NOT NULL,
                             thread_id TEXT NOT NULL,
                             updated_at_ms INTEGER NOT NULL,
                             PRIMARY KEY(profile_id, recipient_machine_id)
                         );
                         CREATE TABLE IF NOT EXISTS conversations (
                             sender_machine_id TEXT NOT NULL,
                             sender_profile_id TEXT NOT NULL,
                             thread_id TEXT NOT NULL,
                             bot_id TEXT NOT NULL UNIQUE,
                             local_profile_id TEXT NOT NULL,
                             created_at_ms INTEGER NOT NULL,
                             PRIMARY KEY(sender_machine_id, sender_profile_id, thread_id)
                         );
                         ",
                    )
                    .map_err(map_sql_error)?;
                let schema_version: i64 = connection
                    .pragma_query_value(None, "user_version", |row| row.get(0))
                    .map_err(map_sql_error)?;
                if schema_version > SCHEMA_VERSION {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                let columns = {
                    let mut statement = connection
                        .prepare("PRAGMA table_info(peers)")
                        .map_err(map_sql_error)?;
                    statement
                        .query_map([], |row| row.get::<_, String>(1))
                        .map_err(map_sql_error)?
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(map_sql_error)?
                };
                if !columns.iter().any(|column| column == "memory_enabled") {
                    connection
                        .execute(
                            "ALTER TABLE peers ADD COLUMN memory_enabled INTEGER NOT NULL DEFAULT 0",
                            [],
                        )
                        .map_err(map_sql_error)?;
                }
                if !columns.iter().any(|column| column == "local_nickname") {
                    connection
                        .execute("ALTER TABLE peers ADD COLUMN local_nickname TEXT", [])
                        .map_err(map_sql_error)?;
                }
                connection
                    .pragma_update(None, "user_version", SCHEMA_VERSION)
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)?;
        set_file_private(&db_path)?;
        Ok(Self {
            db_path,
            connection,
        })
    }

    /// Returns the private database path for diagnostics.
    pub fn path(&self) -> &Path {
        &self.db_path
    }

    /// Closes the SQLite writer after the delivery worker stops.
    pub async fn close(self) -> Result<()> {
        self.connection.close().await.map_err(map_writer_error)
    }

    /// Creates a profile credential hash; the plaintext credential is never persisted.
    pub async fn create_profile(
        &self,
        profile_id: String,
        credential_sha256: String,
        allowed_contacts: Vec<MachineId>,
        allowed_operations: Vec<String>,
        now_ms: i64,
    ) -> Result<()> {
        let allowed_contacts_json = encode_json(&allowed_contacts, "allowed contacts")?;
        let allowed_operations_json = encode_json(&allowed_operations, "allowed operations")?;
        self.connection
            .call(move |connection| {
                connection
                    .execute(
                        "INSERT INTO cli_profiles
                         (profile_id, token_sha256, allowed_contacts_json, allowed_operations_json, created_at_ms, revoked_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, NULL)
                         ON CONFLICT(profile_id) DO UPDATE SET
                           token_sha256 = excluded.token_sha256,
                           allowed_contacts_json = excluded.allowed_contacts_json,
                           allowed_operations_json = excluded.allowed_operations_json,
                           created_at_ms = excluded.created_at_ms,
                           revoked_at_ms = NULL",
                        params![profile_id, credential_sha256, allowed_contacts_json, allowed_operations_json, now_ms],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)
    }

    /// Authenticates a profile credential using its SHA-256 digest.
    pub async fn authorize_profile(
        &self,
        credential_sha256: String,
    ) -> Result<Option<AuthorizedProfile>> {
        self.connection
            .call(move |connection| {
                let row = connection
                    .query_row(
                        "SELECT profile_id, allowed_contacts_json, allowed_operations_json
                         FROM cli_profiles WHERE token_sha256 = ?1 AND revoked_at_ms IS NULL",
                        [credential_sha256],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                row.map(|(profile_id, contacts_json, operations_json)| {
                    let allowed_contacts = decode_json(&contacts_json, "profile contacts")?;
                    let allowed_operations = decode_json(&operations_json, "profile operations")?;
                    Ok(AuthorizedProfile {
                        profile_id,
                        allowed_contacts,
                        allowed_operations,
                    })
                })
                .transpose()
            })
            .await
            .map_err(map_writer_error)
    }

    /// Revokes a named local CLI profile.
    pub async fn revoke_profile(&self, profile_id: String, now_ms: i64) -> Result<bool> {
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                let changed = transaction
                    .execute(
                        "UPDATE cli_profiles SET revoked_at_ms = ?2
                         WHERE profile_id = ?1 AND revoked_at_ms IS NULL",
                        params![profile_id, now_ms],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "UPDATE outbox SET status = 'rejected', updated_at_ms = ?2
                         WHERE sender_profile_id = ?1 AND status = 'queued'",
                        params![profile_id, now_ms],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "DELETE FROM outbound_threads WHERE profile_id = ?1",
                        [&profile_id],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "DELETE FROM conversations WHERE local_profile_id = ?1",
                        [&profile_id],
                    )
                    .map_err(map_sql_error)?;
                transaction.commit().map_err(map_sql_error)?;
                Ok(changed > 0)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Replaces the operation grants for an active CLI profile without rotating its credential.
    pub async fn set_profile_operations(
        &self,
        profile_id: String,
        allowed_operations: Vec<String>,
    ) -> Result<bool> {
        let operations_json = encode_json(&allowed_operations, "allowed operations")?;
        self.connection
            .call(move |connection| {
                let changed = connection
                    .execute(
                        "UPDATE cli_profiles SET allowed_operations_json = ?2
                         WHERE profile_id = ?1 AND revoked_at_ms IS NULL",
                        params![profile_id, operations_json],
                    )
                    .map_err(map_sql_error)?;
                Ok(changed > 0)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Returns Bots whose replies are bound to a local profile credential.
    pub async fn conversation_bots_for_profile(&self, profile_id: String) -> Result<Vec<String>> {
        self.connection
            .call(move |connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT bot_id FROM conversations WHERE local_profile_id = ?1 ORDER BY bot_id",
                    )
                    .map_err(map_sql_error)?;
                statement
                    .query_map([profile_id], |row| row.get(0))
                    .map_err(map_sql_error)?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Checks whether a profile exists and remains active without exposing its credential digest.
    pub async fn profile_exists(&self, profile_id: String) -> Result<bool> {
        self.connection
            .call(move |connection| {
                connection
                    .query_row(
                        "SELECT 1 FROM cli_profiles WHERE profile_id = ?1 AND revoked_at_ms IS NULL",
                        [profile_id],
                        |_| Ok(()),
                    )
                    .optional()
                    .map(|value| value.is_some())
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Applies a per-profile outbound rate limit while keeping message retries idempotent.
    pub async fn authorize_profile_send(
        &self,
        profile_id: String,
        message_id: String,
        recipient_machine_id: MachineId,
        now_ms: i64,
    ) -> Result<bool> {
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "DELETE FROM profile_outbound_rate WHERE created_at_ms < ?1",
                        [now_ms.saturating_sub(7 * 86_400_000)],
                    )
                    .map_err(map_sql_error)?;
                let exists = transaction
                    .query_row(
                        "SELECT 1 FROM profile_outbound_rate
                         WHERE profile_id = ?1 AND message_id = ?2 AND recipient_machine_id = ?3",
                        params![profile_id, message_id, recipient_machine_id.as_str()],
                        |_| Ok(()),
                    )
                    .optional()
                    .map_err(map_sql_error)?
                    .is_some();
                if exists {
                    transaction.commit().map_err(map_sql_error)?;
                    return Ok(true);
                }
                let recent_count: i64 = transaction
                    .query_row(
                        "SELECT COUNT(*) FROM profile_outbound_rate
                         WHERE profile_id = ?1 AND created_at_ms > ?2",
                        params![profile_id, now_ms.saturating_sub(60_000)],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)?;
                if recent_count >= MAX_OUTBOUND_MESSAGES_PER_PROFILE_PER_MINUTE {
                    transaction.commit().map_err(map_sql_error)?;
                    return Ok(false);
                }
                transaction
                    .execute(
                        "INSERT INTO profile_outbound_rate(profile_id, message_id, recipient_machine_id, created_at_ms)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![profile_id, message_id, recipient_machine_id.as_str(), now_ms],
                    )
                    .map_err(map_sql_error)?;
                transaction.commit().map_err(map_sql_error)?;
                Ok(true)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Commits an outbound envelope before the sender attempts network delivery.
    pub async fn queue_outbound(
        &self,
        envelope: ContactEnvelope,
        endpoint: String,
        now_ms: i64,
        max_pending: usize,
        retention_cutoff_ms: i64,
    ) -> Result<OutboundQueueOutcome> {
        let envelope_json = encode_json(&envelope, "outbound contact envelope")?;
        let message = envelope.message;
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "UPDATE outbox SET status = 'expired', updated_at_ms = ?1
                         WHERE status = 'queued' AND expires_at_ms <= ?1",
                        [now_ms],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "DELETE FROM outbox WHERE status != 'queued' AND created_at_ms < ?1",
                        [retention_cutoff_ms],
                    )
                    .map_err(map_sql_error)?;
                let existing = transaction
                    .query_row(
                        "SELECT envelope_json, status FROM outbox WHERE message_id = ?1",
                        [&message.message_id],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if let Some((existing_envelope_json, status)) = existing {
                    let existing_envelope: ContactEnvelope =
                        serde_json::from_str(&existing_envelope_json)
                            .map_err(|_| rusqlite::Error::InvalidQuery)?;
                    if !same_outbound_message(&existing_envelope.message, &message) {
                        transaction.commit().map_err(map_sql_error)?;
                        return Ok(OutboundQueueOutcome::Conflict);
                    }
                    transaction.commit().map_err(map_sql_error)?;
                    return Ok(match status.as_str() {
                        "queued" => OutboundQueueOutcome::Queued,
                        "delivered" => OutboundQueueOutcome::AlreadyDelivered,
                        _ => OutboundQueueOutcome::AlreadyFinished,
                    });
                }
                let queued_count: i64 = transaction
                    .query_row(
                        "SELECT COUNT(*) FROM outbox WHERE status = 'queued'",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)?;
                if usize::try_from(queued_count).unwrap_or(usize::MAX) >= max_pending {
                    transaction.commit().map_err(map_sql_error)?;
                    return Ok(OutboundQueueOutcome::Full);
                }
                transaction
                    .execute(
                        "INSERT INTO outbox
                         (message_id, recipient_machine_id, sender_profile_id, endpoint, envelope_json, expires_at_ms,
                          attempts, next_attempt_at_ms, status, created_at_ms, updated_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, 'queued', ?7, ?7)",
                        params![
                            message.message_id,
                            message.recipient_machine_id.as_str(),
                            message.sender_profile_id,
                            endpoint,
                            envelope_json,
                            message.expires_at_ms,
                            now_ms
                        ],
                    )
                    .map_err(map_sql_error)?;
                transaction.commit().map_err(map_sql_error)?;
                Ok(OutboundQueueOutcome::Queued)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Gets or creates a stable local CLI conversation thread for one profile and peer.
    pub async fn get_or_create_outbound_thread(
        &self,
        profile_id: String,
        recipient_machine_id: MachineId,
        proposed_thread_id: String,
        now_ms: i64,
    ) -> Result<String> {
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "INSERT INTO outbound_threads(profile_id, recipient_machine_id, thread_id, updated_at_ms)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(profile_id, recipient_machine_id) DO NOTHING",
                        params![
                            profile_id,
                            recipient_machine_id.as_str(),
                            proposed_thread_id,
                            now_ms
                        ],
                    )
                    .map_err(map_sql_error)?;
                let thread_id = transaction
                    .query_row(
                        "SELECT thread_id FROM outbound_threads
                         WHERE profile_id = ?1 AND recipient_machine_id = ?2",
                        params![profile_id, recipient_machine_id.as_str()],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)?;
                transaction.commit().map_err(map_sql_error)?;
                Ok(thread_id)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Loads one queued envelope for an immediate send or status retry.
    pub async fn get_outbound(&self, message_id: String) -> Result<Option<QueuedOutboundMessage>> {
        self.connection
            .call(move |connection| {
                connection
                    .query_row(
                        "SELECT message_id, recipient_machine_id, endpoint, envelope_json,
                                expires_at_ms, attempts, next_attempt_at_ms
                         FROM outbox WHERE message_id = ?1 AND status = 'queued'",
                        [message_id],
                        row_to_outbound,
                    )
                    .optional()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Returns the next due outbox message in stable FIFO order.
    pub async fn next_outbound(&self, now_ms: i64) -> Result<Option<QueuedOutboundMessage>> {
        self.connection
            .call(move |connection| {
                connection
                    .query_row(
                        "SELECT message_id, recipient_machine_id, endpoint, envelope_json,
                                expires_at_ms, attempts, next_attempt_at_ms
                         FROM outbox WHERE status = 'queued' AND next_attempt_at_ms <= ?1
                         ORDER BY next_attempt_at_ms, created_at_ms, message_id LIMIT 1",
                        [now_ms],
                        row_to_outbound,
                    )
                    .optional()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Persists an updated endpoint after the peer's live identity is verified.
    pub async fn update_outbound_endpoint(
        &self,
        message_id: String,
        endpoint: String,
        now_ms: i64,
    ) -> Result<()> {
        self.connection
            .call(move |connection| {
                connection
                    .execute(
                        "UPDATE outbox SET endpoint = ?2, updated_at_ms = ?3
                         WHERE message_id = ?1 AND status = 'queued'",
                        params![message_id, endpoint, now_ms],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)
    }

    /// Marks a durably queued message as delivered after the recipient receipt is verified.
    pub async fn mark_outbound_delivered(&self, message_id: String, now_ms: i64) -> Result<()> {
        self.update_outbound_status(message_id, "delivered", now_ms)
            .await
    }

    /// Marks a queued message rejected after a non-retryable response.
    pub async fn reject_outbound(&self, message_id: String, now_ms: i64) -> Result<()> {
        self.update_outbound_status(message_id, "rejected", now_ms)
            .await
    }

    /// Marks an expired queued message as complete.
    pub async fn expire_outbound(&self, message_id: String, now_ms: i64) -> Result<()> {
        self.update_outbound_status(message_id, "expired", now_ms)
            .await
    }

    /// Persists an exponential retry time without extending the signed message expiry.
    pub async fn schedule_outbound_retry(
        &self,
        message_id: String,
        attempts: u32,
        next_attempt_at_ms: i64,
        now_ms: i64,
    ) -> Result<()> {
        let attempts = i64::from(attempts);
        self.connection
            .call(move |connection| {
                connection
                    .execute(
                        "UPDATE outbox SET attempts = ?2, next_attempt_at_ms = ?3, updated_at_ms = ?4
                         WHERE message_id = ?1 AND status = 'queued' AND expires_at_ms > ?4",
                        params![message_id, attempts, next_attempt_at_ms, now_ms],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)
    }

    /// Reads one non-sensitive outbound delivery status.
    pub async fn outbound_status(
        &self,
        message_id: String,
        profile_id: Option<String>,
    ) -> Result<Option<OutboundMessageSummary>> {
        self.connection
            .call(move |connection| {
                connection
                    .query_row(
                        "SELECT message_id, recipient_machine_id, status, attempts, expires_at_ms
                         FROM outbox WHERE message_id = ?1
                         AND (?2 IS NULL OR sender_profile_id = ?2)",
                        params![message_id, profile_id],
                        |row| {
                            let machine = MachineId::new(row.get::<_, String>(1)?)
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            let attempts = u32::try_from(row.get::<_, i64>(3)?)
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            Ok(OutboundMessageSummary {
                                message_id: row.get(0)?,
                                recipient_machine_id: machine,
                                status: parse_outbound_status(&row.get::<_, String>(2)?)?,
                                attempts,
                                expires_at_ms: row.get(4)?,
                            })
                        },
                    )
                    .optional()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    async fn update_outbound_status(
        &self,
        message_id: String,
        status: &'static str,
        now_ms: i64,
    ) -> Result<()> {
        self.connection
            .call(move |connection| {
                connection
                    .execute(
                        "UPDATE outbox SET status = ?2, updated_at_ms = ?3
                         WHERE message_id = ?1 AND status = 'queued'",
                        params![message_id, status, now_ms],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)
    }

    /// Inserts or replaces a peer after invitation acceptance or policy update.
    pub async fn put_peer(&self, peer: PeerRecord, now_ms: i64) -> Result<()> {
        let remote_profile_ids_json =
            encode_json(&peer.remote_profile_ids, "authorized peer profiles")?;
        let capability_groups_json = encode_json(
            &peer.allowed_capability_groups,
            "Contact Bot capability groups",
        )?;
        let recipient_machine_id = peer.machine_id.as_str().to_owned();
        let allow_messages = peer.allow_messages;
        let memory_enabled = peer.memory_enabled;
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "INSERT INTO peers
                         (machine_id, display_name, identity_json, endpoint, remote_profile_ids_json, local_profile_id, capability_groups_json, relationship, allow_messages, allow_attachments, memory_enabled, pending, updated_at_ms, local_nickname)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                         ON CONFLICT(machine_id) DO UPDATE SET
                           display_name = excluded.display_name,
                           identity_json = excluded.identity_json,
                           endpoint = excluded.endpoint,
                           remote_profile_ids_json = excluded.remote_profile_ids_json,
                           local_profile_id = excluded.local_profile_id,
                           capability_groups_json = excluded.capability_groups_json,
                           relationship = excluded.relationship,
                           allow_messages = excluded.allow_messages,
                           allow_attachments = excluded.allow_attachments,
                           memory_enabled = excluded.memory_enabled,
                           local_nickname = COALESCE(excluded.local_nickname, peers.local_nickname),
                           pending = excluded.pending,
                           updated_at_ms = excluded.updated_at_ms",
                        params![
                            peer.machine_id.as_str(), peer.display_name, peer.identity_json,
                            peer.endpoint, remote_profile_ids_json,
                            peer.local_profile_id, capability_groups_json,
                            relationship_to_string(peer.relationship),
                            peer.allow_messages, peer.allow_attachments, memory_enabled, peer.pending, now_ms, peer.local_nickname
                        ],
                    )
                    .map_err(map_sql_error)?;
                if !allow_messages {
                    transaction
                        .execute(
                            "UPDATE outbox SET status = 'rejected', updated_at_ms = ?2
                             WHERE recipient_machine_id = ?1 AND status = 'queued'",
                            params![recipient_machine_id, now_ms],
                        )
                        .map_err(map_sql_error)?;
                }
                transaction.commit().map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)
    }

    /// Atomically changes a peer's relationship policy and invalidates its current Bot bindings.
    pub async fn update_peer_policy(&self, peer: PeerRecord, now_ms: i64) -> Result<()> {
        let recipient_machine_id = peer.machine_id.as_str().to_owned();
        let allow_messages = peer.allow_messages;
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                upsert_peer(&transaction, &peer, now_ms)?;
                transaction
                    .execute(
                        "DELETE FROM conversations WHERE sender_machine_id = ?1",
                        [&recipient_machine_id],
                    )
                    .map_err(map_sql_error)?;
                if !allow_messages {
                    transaction
                        .execute(
                            "UPDATE outbox SET status = 'rejected', updated_at_ms = ?2
                             WHERE recipient_machine_id = ?1 AND status = 'queued'",
                            params![recipient_machine_id, now_ms],
                        )
                        .map_err(map_sql_error)?;
                }
                transaction.commit().map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)
    }

    /// Reads one peer and its receiver-managed relationship policy.
    pub async fn get_peer(&self, machine_id: MachineId) -> Result<Option<PeerRecord>> {
        self.connection
            .call(move |connection| {
                connection
                    .query_row(
                        "SELECT machine_id, display_name, identity_json, endpoint, relationship, allow_messages, allow_attachments, pending, remote_profile_ids_json, local_profile_id, capability_groups_json, memory_enabled, local_nickname
                         FROM peers WHERE machine_id = ?1",
                        [machine_id.as_str()],
                        row_to_peer,
                    )
                    .optional()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Sets or clears a peer's receiver-local nickname.
    pub async fn set_peer_nickname(
        &self,
        machine_id: MachineId,
        nickname: Option<String>,
        now_ms: i64,
    ) -> Result<Option<PeerRecord>> {
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                let changed = transaction
                    .execute(
                        "UPDATE peers SET local_nickname = ?2, updated_at_ms = ?3
                         WHERE machine_id = ?1",
                        params![machine_id.as_str(), nickname, now_ms],
                    )
                    .map_err(map_sql_error)?;
                let peer = if changed == 0 {
                    None
                } else {
                    Some(
                        transaction
                            .query_row(
                                "SELECT machine_id, display_name, identity_json, endpoint, relationship, allow_messages, allow_attachments, pending, remote_profile_ids_json, local_profile_id, capability_groups_json, memory_enabled, local_nickname
                                 FROM peers WHERE machine_id = ?1",
                                [machine_id.as_str()],
                                row_to_peer,
                            )
                            .map_err(map_sql_error)?,
                    )
                };
                transaction.commit().map_err(map_sql_error)?;
                Ok(peer)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Lists peers ordered by display name and identity.
    pub async fn list_peers(&self) -> Result<Vec<PeerRecord>> {
        self.connection
            .call(|connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT machine_id, display_name, identity_json, endpoint, relationship, allow_messages, allow_attachments, pending, remote_profile_ids_json, local_profile_id, capability_groups_json, memory_enabled, local_nickname
                         FROM peers ORDER BY COALESCE(display_name, machine_id), machine_id",
                    )
                    .map_err(map_sql_error)?;
                statement
                    .query_map([], row_to_peer)
                    .map_err(map_sql_error)?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Removes a peer, its conversations, and pending inbox work in one transaction.
    pub async fn revoke_peer(&self, machine_id: MachineId, now_ms: i64) -> Result<bool> {
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                let changed = transaction
                    .execute(
                        "DELETE FROM peers WHERE machine_id = ?1",
                        [machine_id.as_str()],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "UPDATE inbox SET status = 'rejected', rejection_code = 'contact_revoked'
                         WHERE sender_machine_id = ?1 AND status = 'pending'",
                        [machine_id.as_str()],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "UPDATE outbox SET status = 'rejected', updated_at_ms = ?2
                         WHERE recipient_machine_id = ?1 AND status = 'queued'",
                        params![machine_id.as_str(), now_ms],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "DELETE FROM conversations WHERE sender_machine_id = ?1",
                        [machine_id.as_str()],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "DELETE FROM outbound_threads WHERE recipient_machine_id = ?1",
                        [machine_id.as_str()],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "INSERT INTO contact_meta(key, value) VALUES (?1, ?2)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        params![
                            format!("revoked:{}", machine_id.as_str()),
                            now_ms.to_string()
                        ],
                    )
                    .map_err(map_sql_error)?;
                transaction.commit().map_err(map_sql_error)?;
                Ok(changed > 0)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Returns every Bot bound to a peer so the service can cancel work before deleting bindings.
    pub async fn conversation_bots_for_peer(&self, machine_id: MachineId) -> Result<Vec<String>> {
        self.connection
            .call(move |connection| {
                let mut statement = connection
                    .prepare("SELECT bot_id FROM conversations WHERE sender_machine_id = ?1")
                    .map_err(map_sql_error)?;
                statement
                    .query_map([machine_id.as_str()], |row| row.get(0))
                    .map_err(map_sql_error)?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Removes every durable peer-to-Bot binding after local Memory consent changes.
    pub async fn clear_conversations_for_peer(&self, machine_id: MachineId) -> Result<()> {
        self.connection
            .call(move |connection| {
                connection
                    .execute(
                        "DELETE FROM conversations WHERE sender_machine_id = ?1",
                        [machine_id.as_str()],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)
    }

    /// Marks an invitation identifier consumed on this receiver.
    pub async fn consume_invitation(
        &self,
        invitation_id: String,
        inviter_machine_id: MachineId,
        peer: PeerRecord,
        now_ms: i64,
    ) -> Result<bool> {
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                let inserted = transaction
                    .execute(
                        "INSERT INTO invitations_used(invitation_id, inviter_machine_id, accepted_at_ms)
                         VALUES (?1, ?2, ?3) ON CONFLICT(invitation_id) DO NOTHING",
                        params![invitation_id, inviter_machine_id.as_str(), now_ms],
                    )
                    .map_err(map_sql_error)?;
                let stored_inviter: String = transaction
                    .query_row(
                        "SELECT inviter_machine_id FROM invitations_used WHERE invitation_id = ?1",
                        [&invitation_id],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)?;
                if stored_inviter != inviter_machine_id.as_str() {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                if inserted == 0 {
                    transaction.commit().map_err(map_sql_error)?;
                    return Ok(false);
                }
                upsert_peer(&transaction, &peer, now_ms)?;
                transaction.commit().map_err(map_sql_error)?;
                Ok(true)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Persists an invitation digest before the one-time invitation is returned to its creator.
    pub async fn issue_invitation(
        &self,
        invitation_id: String,
        secret_sha256: String,
        profile_id: String,
        inviter_machine_id: MachineId,
        expires_at_ms: i64,
    ) -> Result<()> {
        self.connection
            .call(move |connection| {
                connection
                    .execute(
                        "INSERT INTO issued_invitations
                         (invitation_id, secret_sha256, profile_id, inviter_machine_id, expires_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            invitation_id,
                            secret_sha256,
                            profile_id,
                            inviter_machine_id.as_str(),
                            expires_at_ms
                        ],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)
    }

    /// Atomically checks the one-time invitation credential and binds its first accepter.
    pub async fn redeem_invitation(
        &self,
        invitation_id: String,
        secret_sha256: String,
        acceptor_profile_id: String,
        inviter_machine_id: MachineId,
        peer: PeerRecord,
        now_ms: i64,
    ) -> Result<Option<InvitationRedemptionOutcome>> {
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                let row = transaction
                    .query_row(
                        "SELECT secret_sha256, expires_at_ms, profile_id, inviter_machine_id, redeemed_by_machine_id
                         FROM issued_invitations WHERE invitation_id = ?1",
                        [&invitation_id],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, i64>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                                row.get::<_, Option<String>>(4)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                let Some((stored_secret_hash, expires_at_ms, stored_profile_id, stored_machine_id, redeemed_by)) = row else {
                    return Ok(None);
                };
                let profile_active = transaction
                    .query_row(
                        "SELECT 1 FROM cli_profiles WHERE profile_id = ?1 AND revoked_at_ms IS NULL",
                        [&stored_profile_id],
                        |_| Ok(()),
                    )
                    .optional()
                    .map_err(map_sql_error)?
                    .is_some();
                if stored_secret_hash != secret_sha256
                    || stored_machine_id != inviter_machine_id.as_str()
                    || expires_at_ms <= now_ms
                    || !profile_active
                {
                    return Ok(None);
                }
                let mut peer = peer;
                peer.remote_profile_ids = vec![acceptor_profile_id];
                peer.local_profile_id = Some(stored_profile_id);
                if let Some(redeemed_by) = redeemed_by {
                    if redeemed_by == peer.machine_id.as_str() {
                        transaction.commit().map_err(map_sql_error)?;
                        return Ok(Some(InvitationRedemptionOutcome::Duplicate));
                    }
                    return Ok(None);
                }
                transaction
                    .execute(
                        "UPDATE issued_invitations
                         SET redeemed_by_machine_id = ?2, redeemed_at_ms = ?3
                         WHERE invitation_id = ?1 AND redeemed_by_machine_id IS NULL",
                        params![invitation_id, peer.machine_id.as_str(), now_ms],
                    )
                    .map_err(map_sql_error)?;
                upsert_peer(&transaction, &peer, now_ms)?;
                transaction.commit().map_err(map_sql_error)?;
                Ok(Some(InvitationRedemptionOutcome::Accepted))
            })
            .await
            .map_err(map_writer_error)
    }

    /// Checks whether this receiver has already accepted an invitation.
    pub async fn invitation_was_used(&self, invitation_id: String) -> Result<bool> {
        self.connection
            .call(move |connection| {
                connection
                    .query_row(
                        "SELECT 1 FROM invitations_used WHERE invitation_id = ?1",
                        [invitation_id],
                        |_| Ok(()),
                    )
                    .optional()
                    .map(|value| value.is_some())
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Durably accepts an incoming message or reports an idempotent retry.
    pub async fn accept_inbound(
        &self,
        envelope: ContactEnvelope,
        received_at_ms: i64,
        status: &str,
        max_messages: usize,
        retention_cutoff_ms: i64,
    ) -> Result<InboundInsertOutcome> {
        let envelope_json = encode_json(&envelope, "contact envelope")?;
        let message = envelope.message;
        let status = status.to_owned();
        self.connection
            .call(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_error)?;
                let existing = transaction
                    .query_row(
                        "SELECT sender_machine_id FROM inbox WHERE message_id = ?1",
                        [&message.message_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if let Some(existing_sender) = existing {
                    if existing_sender != message.sender_machine_id.as_str() {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    transaction.commit().map_err(map_sql_error)?;
                    return Ok(InboundInsertOutcome::Duplicate);
                }
                let recent_count: i64 = transaction
                    .query_row(
                        "SELECT COUNT(*) FROM inbox
                         WHERE sender_machine_id = ?1 AND received_at_ms > ?2",
                        params![
                            message.sender_machine_id.as_str(),
                            received_at_ms.saturating_sub(60_000)
                        ],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)?;
                if recent_count >= MAX_INBOUND_MESSAGES_PER_PEER_PER_MINUTE {
                    return Ok(InboundInsertOutcome::RateLimited);
                }
                transaction
                    .execute(
                        "UPDATE inbox SET status = 'rejected', rejection_code = 'expired'
                         WHERE status = 'pending' AND expires_at_ms <= ?1",
                        [received_at_ms],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute(
                        "DELETE FROM inbox WHERE status != 'pending' AND received_at_ms < ?1",
                        [retention_cutoff_ms],
                    )
                    .map_err(map_sql_error)?;
                let row_count: i64 = transaction
                    .query_row("SELECT COUNT(*) FROM inbox", [], |row| row.get(0))
                    .map_err(map_sql_error)?;
                if usize::try_from(row_count).unwrap_or(usize::MAX) >= max_messages {
                    transaction.commit().map_err(map_sql_error)?;
                    return Ok(InboundInsertOutcome::Full);
                }
                transaction
                    .execute(
                        "INSERT INTO inbox
                         (message_id, sender_machine_id, sender_profile_id, thread_id, envelope_json, received_at_ms, expires_at_ms, status)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        params![
                            message.message_id, message.sender_machine_id.as_str(),
                            message.sender_profile_id, message.thread_id, envelope_json,
                            received_at_ms, message.expires_at_ms, status
                        ],
                    )
                    .map_err(map_sql_error)?;
                transaction.commit().map_err(map_sql_error)?;
                Ok(InboundInsertOutcome::Inserted)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Reads the next durable pending message in global receive order.
    pub async fn next_pending(&self) -> Result<Option<PendingMessage>> {
        self.connection
            .call(|connection| {
                connection
                    .query_row(
                        "SELECT message_id, sender_machine_id, envelope_json, received_at_ms, bot_id
                         FROM inbox WHERE status = 'pending'
                         ORDER BY received_at_ms, message_id LIMIT 1",
                        [],
                        |row| {
                            let sender = row.get::<_, String>(1)?;
                            let sender_machine_id = MachineId::new(sender)
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            Ok(PendingMessage {
                                message_id: row.get(0)?,
                                sender_machine_id,
                                envelope_json: row.get(2)?,
                                received_at_ms: row.get(3)?,
                                bot_id: row.get(4)?,
                            })
                        },
                    )
                    .optional()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Loads the stable Bot bound to a peer profile and thread.
    pub async fn get_conversation_bot(
        &self,
        peer_machine_id: MachineId,
        sender_profile_id: String,
        thread_id: String,
    ) -> Result<Option<String>> {
        self.connection
            .call(move |connection| {
                connection
                    .query_row(
                        "SELECT bot_id FROM conversations
                         WHERE sender_machine_id = ?1 AND sender_profile_id = ?2 AND thread_id = ?3",
                        params![peer_machine_id.as_str(), sender_profile_id, thread_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Finds the peer and thread bound to a Contact Bot before accepting its explicit reply.
    pub async fn get_conversation_for_bot(
        &self,
        bot_id: String,
    ) -> Result<Option<ConversationBinding>> {
        self.connection
            .call(move |connection| {
                connection
                    .query_row(
                        "SELECT sender_machine_id, sender_profile_id, thread_id, local_profile_id
                         FROM conversations WHERE bot_id = ?1",
                        [bot_id],
                        |row| {
                            let machine = MachineId::new(row.get::<_, String>(0)?)
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            Ok(ConversationBinding {
                                peer_machine_id: machine,
                                peer_profile_id: row.get(1)?,
                                thread_id: row.get(2)?,
                                local_profile_id: row.get(3)?,
                            })
                        },
                    )
                    .optional()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Creates a durable peer-thread Bot binding if absent.
    pub async fn bind_conversation_bot(
        &self,
        peer_machine_id: MachineId,
        sender_profile_id: String,
        thread_id: String,
        local_profile_id: String,
        bot_id: String,
        now_ms: i64,
    ) -> Result<String> {
        self.connection
            .call(move |connection| {
                connection
                    .execute(
                        "INSERT INTO conversations(sender_machine_id, sender_profile_id, thread_id, bot_id, local_profile_id, created_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                         ON CONFLICT(sender_machine_id, sender_profile_id, thread_id) DO NOTHING",
                        params![peer_machine_id.as_str(), sender_profile_id, thread_id, bot_id, local_profile_id, now_ms],
                    )
                    .map_err(map_sql_error)?;
                connection
                    .query_row(
                        "SELECT bot_id FROM conversations
                         WHERE sender_machine_id = ?1 AND sender_profile_id = ?2 AND thread_id = ?3",
                        params![peer_machine_id.as_str(), sender_profile_id, thread_id],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Marks an inbox message routed and records its Bot binding.
    pub async fn mark_routed(&self, message_id: String, bot_id: String) -> Result<()> {
        self.connection
            .call(move |connection| {
                connection
                    .execute(
                        "UPDATE inbox SET status = 'routed', bot_id = ?2
                         WHERE message_id = ?1 AND status = 'pending'",
                        params![message_id, bot_id],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)
    }

    /// Marks an inbox message rejected with a stable non-sensitive reason code.
    pub async fn reject_message(&self, message_id: String, reason_code: String) -> Result<()> {
        self.connection
            .call(move |connection| {
                connection
                    .execute(
                        "UPDATE inbox SET status = 'rejected', rejection_code = ?2
                         WHERE message_id = ?1 AND status = 'pending'",
                        params![message_id, reason_code],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .await
            .map_err(map_writer_error)
    }

    /// Lists a bounded inbox page, optionally for one sender.
    pub async fn list_inbox(
        &self,
        limit: usize,
        peer_machine_id: Option<MachineId>,
        local_profile_id: Option<String>,
    ) -> Result<Vec<crate::contract::InboxMessageSummary>> {
        let bounded_limit = i64::try_from(limit.clamp(1, 100)).unwrap_or(100);
        self.connection
            .call(move |connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT message_id, sender_machine_id, sender_profile_id, thread_id,
                                received_at_ms, status
                         FROM inbox WHERE (?1 IS NULL OR sender_machine_id = ?1)
                         AND (?3 IS NULL OR EXISTS (
                             SELECT 1 FROM peers
                             WHERE peers.machine_id = inbox.sender_machine_id
                               AND peers.local_profile_id = ?3
                         ))
                         ORDER BY received_at_ms DESC, message_id DESC LIMIT ?2",
                    )
                    .map_err(map_sql_error)?;
                statement
                    .query_map(
                        params![
                            peer_machine_id.as_ref().map(MachineId::as_str),
                            bounded_limit,
                            local_profile_id
                        ],
                        |row| {
                            let machine = MachineId::new(row.get::<_, String>(1)?)
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            Ok(crate::contract::InboxMessageSummary {
                                message_id: row.get(0)?,
                                sender_machine_id: machine,
                                sender_profile_id: row.get(2)?,
                                thread_id: row.get(3)?,
                                received_at_utc: proto::time::format_utc_rfc3339(row.get(4)?),
                                status: row.get(5)?,
                            })
                        },
                    )
                    .map_err(map_sql_error)?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(map_sql_error)
            })
            .await
            .map_err(map_writer_error)
    }

    /// Reads a bounded page of message bodies for an explicitly authorized local profile.
    pub async fn conversation_messages(
        &self,
        peer_machine_id: MachineId,
        profile_id: String,
        thread_id: Option<String>,
        limit: usize,
    ) -> Result<Vec<StoredConversationMessage>> {
        let bounded_limit = i64::try_from(limit.clamp(1, 20)).unwrap_or(20);
        self.connection
            .call(move |connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT envelope_json, created_at_ms, direction, delivery_status FROM (
                             SELECT envelope_json, received_at_ms AS created_at_ms,
                                    'incoming' AS direction, NULL AS delivery_status,
                                    thread_id
                             FROM inbox
                             WHERE sender_machine_id = ?1 AND status != 'rejected'
                               AND (?4 IS NULL OR thread_id = ?4)
                               AND EXISTS (
                                   SELECT 1 FROM peers
                                   WHERE peers.machine_id = inbox.sender_machine_id
                                     AND peers.local_profile_id = ?2 AND peers.pending = 0
                               )
                             UNION ALL
                             SELECT envelope_json, created_at_ms AS created_at_ms,
                                    'outgoing' AS direction, status AS delivery_status,
                                    json_extract(envelope_json, '$.thread_id') AS thread_id
                             FROM outbox
                             WHERE recipient_machine_id = ?1 AND sender_profile_id = ?2
                               AND (?4 IS NULL OR json_extract(envelope_json, '$.thread_id') = ?4)
                         ) ORDER BY created_at_ms DESC LIMIT ?3",
                    )
                    .map_err(map_sql_error)?;
                let mut messages = statement
                    .query_map(
                        params![
                            peer_machine_id.as_str(),
                            profile_id,
                            bounded_limit,
                            thread_id
                        ],
                        |row| {
                            let direction = match row.get::<_, String>(2)?.as_str() {
                                "incoming" => {
                                    crate::contract::ConversationMessageDirection::Incoming
                                }
                                "outgoing" => {
                                    crate::contract::ConversationMessageDirection::Outgoing
                                }
                                _ => return Err(rusqlite::Error::InvalidQuery),
                            };
                            let delivery_status = row
                                .get::<_, Option<String>>(3)?
                                .map(|status| parse_outbound_status(&status))
                                .transpose()?;
                            Ok(StoredConversationMessage {
                                envelope_json: row.get(0)?,
                                created_at_ms: row.get(1)?,
                                direction,
                                delivery_status,
                            })
                        },
                    )
                    .map_err(map_sql_error)?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(map_sql_error)?;
                messages.reverse();
                Ok(messages)
            })
            .await
            .map_err(map_writer_error)
    }
}

fn same_outbound_message(left: &ContactUnsignedEnvelope, right: &ContactUnsignedEnvelope) -> bool {
    left.version == right.version
        && left.message_id == right.message_id
        && left.sender_machine_id == right.sender_machine_id
        && left.sender_profile_id == right.sender_profile_id
        && left.sender_source_id == right.sender_source_id
        && left.recipient_machine_id == right.recipient_machine_id
        && left.recipient_profile_id == right.recipient_profile_id
        && left.thread_id == right.thread_id
        && left.reply_to == right.reply_to
        && left.parts == right.parts
}

fn row_to_peer(row: &rusqlite::Row<'_>) -> rusqlite::Result<PeerRecord> {
    let machine_id =
        MachineId::new(row.get::<_, String>(0)?).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let relationship = match row.get::<_, String>(4)?.as_str() {
        "stranger" => ContactRelationship::Stranger,
        "friend" => ContactRelationship::Friend,
        "family" => ContactRelationship::Family,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(PeerRecord {
        machine_id,
        display_name: row.get(1)?,
        local_nickname: row.get(12)?,
        identity_json: row.get(2)?,
        endpoint: row.get(3)?,
        remote_profile_ids: decode_json(&row.get::<_, String>(8)?, "authorized peer profiles")?,
        local_profile_id: row.get(9)?,
        allowed_capability_groups: decode_json(
            &row.get::<_, String>(10)?,
            "Contact Bot capability groups",
        )?,
        relationship,
        allow_messages: row.get(5)?,
        allow_attachments: row.get(6)?,
        memory_enabled: row.get(11)?,
        pending: row.get(7)?,
    })
}

fn row_to_outbound(row: &rusqlite::Row<'_>) -> rusqlite::Result<QueuedOutboundMessage> {
    let recipient_machine_id =
        MachineId::new(row.get::<_, String>(1)?).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let attempts =
        u32::try_from(row.get::<_, i64>(5)?).map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok(QueuedOutboundMessage {
        message_id: row.get(0)?,
        recipient_machine_id,
        endpoint: row.get(2)?,
        envelope_json: row.get(3)?,
        expires_at_ms: row.get(4)?,
        attempts,
        next_attempt_at_ms: row.get(6)?,
    })
}

fn parse_outbound_status(value: &str) -> rusqlite::Result<OutboundDeliveryStatus> {
    match value {
        "queued" => Ok(OutboundDeliveryStatus::Queued),
        "delivered" => Ok(OutboundDeliveryStatus::Delivered),
        "rejected" => Ok(OutboundDeliveryStatus::Rejected),
        "expired" => Ok(OutboundDeliveryStatus::Expired),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn relationship_to_string(value: ContactRelationship) -> &'static str {
    match value {
        ContactRelationship::Stranger => "stranger",
        ContactRelationship::Friend => "friend",
        ContactRelationship::Family => "family",
    }
}

fn upsert_peer(
    transaction: &rusqlite::Transaction<'_>,
    peer: &PeerRecord,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let remote_profile_ids_json = serde_json::to_string(&peer.remote_profile_ids)
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let capability_groups_json = serde_json::to_string(&peer.allowed_capability_groups)
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    transaction.execute(
        "INSERT INTO peers
         (machine_id, display_name, identity_json, endpoint, remote_profile_ids_json, local_profile_id, capability_groups_json, relationship, allow_messages, allow_attachments, memory_enabled, pending, updated_at_ms, local_nickname)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(machine_id) DO UPDATE SET
           display_name = excluded.display_name,
           identity_json = excluded.identity_json,
           endpoint = excluded.endpoint,
           remote_profile_ids_json = excluded.remote_profile_ids_json,
           local_profile_id = excluded.local_profile_id,
           capability_groups_json = excluded.capability_groups_json,
           relationship = excluded.relationship,
           allow_messages = excluded.allow_messages,
           allow_attachments = excluded.allow_attachments,
           memory_enabled = excluded.memory_enabled,
           local_nickname = COALESCE(excluded.local_nickname, peers.local_nickname),
           pending = excluded.pending,
           updated_at_ms = excluded.updated_at_ms",
        params![
            peer.machine_id.as_str(), peer.display_name, peer.identity_json,
            peer.endpoint, remote_profile_ids_json, peer.local_profile_id, capability_groups_json,
            relationship_to_string(peer.relationship), peer.allow_messages,
            peer.allow_attachments, peer.memory_enabled, peer.pending, now_ms, peer.local_nickname
        ],
    )?;
    Ok(())
}

fn encode_json<T: Serialize>(value: &T, label: &str) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|error| ContactError::Storage(format!("encode {label}: {error}")))
}

fn decode_json<T: for<'de> Deserialize<'de>>(value: &str, label: &str) -> rusqlite::Result<T> {
    serde_json::from_str(value).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("invalid {label} JSON"),
            )),
        )
    })
}

fn map_sql_error(error: rusqlite::Error) -> rusqlite::Error {
    error
}

// Used directly as the ownership-taking callback expected by `Result::map_err`.
#[allow(clippy::needless_pass_by_value)]
fn map_writer_error(error: tokio_rusqlite::Error) -> ContactError {
    ContactError::Storage(format!("contact SQLite operation failed: {error}"))
}

fn ensure_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|error| {
        ContactError::Storage(format!(
            "create data directory '{}': {error}",
            path.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|error| {
            ContactError::Storage(format!(
                "secure data directory '{}': {error}",
                path.display()
            ))
        })?;
    }
    Ok(())
}

fn set_file_private(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|error| {
            ContactError::Storage(format!(
                "secure Contact database '{}': {error}",
                path.display()
            ))
        })?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
