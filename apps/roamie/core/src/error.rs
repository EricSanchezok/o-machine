// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stable, payload-free errors. Hosts own localized explanations and retry scheduling.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub type Result<T> = std::result::Result<T, RoamieError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryAction {
    CorrectInput,
    AwaitNetwork,
    AwaitConnection,
    Reconnect,
    ReconcileDelivery,
    RefreshSnapshot,
    Reauthenticate,
    PairAgain,
    VerifyMachineIdentity,
    RequestPermission,
    FreeStorage,
    ChooseAnotherInput,
    Stop,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoamieError {
    #[error("the identifier is invalid")]
    InvalidIdentifier,
    #[error("the operation counter is exhausted")]
    CounterExhausted,
    #[error("the host must supply separate absolute directories")]
    InvalidDirectoryLayout,
    #[error("the pairing ticket is invalid")]
    InvalidPairingTicket,
    #[error("the pairing ticket expired")]
    PairingTicketExpired,
    #[error("the machine identity differs from the paired machine")]
    MachineIdentityMismatch,
    #[error("the callback belongs to an inactive session")]
    StaleSession,
    #[error("the operation is no longer active")]
    StaleOperation,
    #[error("the requested channel differs from the active channel")]
    ChannelMismatch,
    #[error("the message must include text or an attachment")]
    EmptyMessage,
    #[error("the attachment is invalid or unresolved")]
    InvalidAttachment,
    #[error("the local message identifier is already in use")]
    DuplicateMessage,
    #[error("the message is missing from the current state")]
    MessageNotFound,
    #[error("the requested transition is unavailable in this state")]
    InvalidTransition,
    #[error("the event conflicts with the channel history")]
    ConflictingEvent,
    #[error("the pending messages contain inconsistent recovery data")]
    InvalidRecoveryState,
    #[error("the history page is malformed or stale")]
    InvalidHistoryPage,
    #[error("the network is unavailable")]
    NetworkUnavailable,
    #[error("the data connection is unavailable")]
    ConnectionUnavailable,
    #[error("the session must be authenticated again")]
    AuthenticationExpired,
    #[error("the paired credential was revoked")]
    TokenRevoked,
    #[error("the active trajectory set exceeds the protocol limit")]
    TrajectoryLimitExceeded,
    #[error("the gateway reported a failure without an active delivery")]
    UnattributedDataError,
    #[error("the data connection must be renewed before another attempt")]
    DeliveryReconciliationRequired,
    #[error("the trajectory cannot be cancelled in this channel")]
    CancellationUnavailable,
    #[error("the channel is read-only")]
    ReadOnlyChannel,
    #[error("storage capacity was exceeded")]
    StorageCapacityExceeded,
    #[error("the delivery outcome is unknown")]
    DeliveryOutcomeUnknown,
    #[error("microphone permission is required")]
    MicrophonePermissionDenied,
    #[error("the speech operation is unavailable")]
    SpeechUnavailable,
    #[error("the audio recording exceeded its limit")]
    AudioTooLong,
    #[error("the operation was cancelled")]
    OperationCancelled,
}

impl RoamieError {
    pub const fn recovery_action(self) -> RecoveryAction {
        use RecoveryAction as Action;
        match self {
            Self::InvalidIdentifier
            | Self::EmptyMessage
            | Self::InvalidAttachment
            | Self::InvalidPairingTicket
            | Self::InvalidTransition => Action::CorrectInput,
            Self::InvalidHistoryPage
            | Self::MessageNotFound
            | Self::DuplicateMessage
            | Self::CancellationUnavailable => Action::RefreshSnapshot,
            Self::NetworkUnavailable => Action::AwaitNetwork,
            Self::ConnectionUnavailable => Action::AwaitConnection,
            Self::UnattributedDataError | Self::TrajectoryLimitExceeded => Action::Reconnect,
            Self::DeliveryOutcomeUnknown | Self::DeliveryReconciliationRequired => {
                Action::ReconcileDelivery
            }
            Self::AuthenticationExpired => Action::Reauthenticate,
            Self::TokenRevoked | Self::PairingTicketExpired => Action::PairAgain,
            Self::MachineIdentityMismatch => Action::VerifyMachineIdentity,
            Self::MicrophonePermissionDenied => Action::RequestPermission,
            Self::StorageCapacityExceeded => Action::FreeStorage,
            Self::SpeechUnavailable | Self::AudioTooLong => Action::ChooseAnotherInput,
            Self::StaleSession | Self::StaleOperation | Self::OperationCancelled => Action::Ignore,
            Self::InvalidRecoveryState
            | Self::InvalidDirectoryLayout
            | Self::ConflictingEvent
            | Self::ChannelMismatch
            | Self::ReadOnlyChannel
            | Self::CounterExhausted => Action::Stop,
        }
    }
}
