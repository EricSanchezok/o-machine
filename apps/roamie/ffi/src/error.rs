// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A finite vocabulary for native recovery. No OS, callback or transport strings cross it.

use o_machine_roamie_core::{
    RecoveryAction as DomainRecovery, RoamieError,
    runtime::RuntimeError,
    storage::{StorageError, VaultError},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCode {
    InvalidIdentifier,
    CounterExhausted,
    InvalidDirectoryLayout,
    InvalidPairingTicket,
    PairingTicketExpired,
    MachineIdentityMismatch,
    StaleSession,
    StaleOperation,
    ChannelMismatch,
    EmptyMessage,
    InvalidAttachment,
    DuplicateMessage,
    MessageNotFound,
    InvalidTransition,
    ConflictingEvent,
    InvalidRecoveryState,
    InvalidHistoryPage,
    NetworkUnavailable,
    ConnectionUnavailable,
    AuthenticationExpired,
    TokenRevoked,
    TrajectoryLimitExceeded,
    UnattributedDataError,
    DeliveryReconciliationRequired,
    CancellationUnavailable,
    ReadOnlyChannel,
    StorageCapacityExceeded,
    DeliveryOutcomeUnknown,
    MicrophonePermissionDenied,
    SpeechUnavailable,
    AudioTooLong,
    OperationCancelled,
    Closed,
    RuntimeUnavailable,
    InvalidConfiguration,
    InvalidEndpoint,
    MissingCredential,
    PermissionDenied,
    Refused,
    Interrupted,
    TimedOut,
    Protocol,
    AtCapacity,
    StorageUnavailable,
    StorageBusy,
    ForeignDatabase,
    UpgradeRequired,
    StorageCorrupt,
    PairingRemoved,
    AlreadyPaired,
    ReloadRequired,
    MediaTooLarge,
    InvalidWindow,
    PendingDeliveries,
    VaultLocked,
    VaultUnavailable,
    InvalidCredential,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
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
    WaitForCapacity,
    WaitForStorage,
    UnlockDevice,
    UpgradeApplication,
    ResolvePendingDeliveries,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct Failure {
    pub code: FailureCode,
    pub recovery: RecoveryAction,
    pub pending_deliveries: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum BridgeError {
    #[error("Roamie could not complete the request")]
    Failed { failure: Failure },
}

impl BridgeError {
    pub const fn failure(self) -> Failure {
        let Self::Failed { failure } = self;
        failure
    }
}

impl From<RuntimeError> for BridgeError {
    fn from(value: RuntimeError) -> Self {
        Self::Failed {
            failure: value.into(),
        }
    }
}

impl From<RoamieError> for BridgeError {
    fn from(value: RoamieError) -> Self {
        RuntimeError::from(value).into()
    }
}

impl From<proto::IdError> for BridgeError {
    fn from(_: proto::IdError) -> Self {
        RoamieError::InvalidIdentifier.into()
    }
}

impl From<RuntimeError> for Failure {
    fn from(error: RuntimeError) -> Self {
        use FailureCode as Code;
        use RecoveryAction as Action;
        let (code, recovery) = match error {
            RuntimeError::Domain(domain) => (domain.into(), domain.recovery_action().into()),
            RuntimeError::Storage(error) => match error {
                StorageError::Domain(domain) => (domain.into(), domain.recovery_action().into()),
                StorageError::Vault(error) => return error.into(),
                StorageError::PendingDeliveries { count } => {
                    return Self {
                        code: Code::PendingDeliveries,
                        recovery: Action::ResolvePendingDeliveries,
                        pending_deliveries: Some(count),
                    };
                }
                StorageError::Unavailable => (Code::StorageUnavailable, Action::Stop),
                StorageError::Busy => (Code::StorageBusy, Action::WaitForStorage),
                StorageError::ForeignDatabase => (Code::ForeignDatabase, Action::Stop),
                StorageError::UpgradeRequired => {
                    (Code::UpgradeRequired, Action::UpgradeApplication)
                }
                StorageError::Corrupt => (Code::StorageCorrupt, Action::Stop),
                StorageError::PairingRemoved => (Code::PairingRemoved, Action::RefreshSnapshot),
                StorageError::AlreadyPaired => (Code::AlreadyPaired, Action::RefreshSnapshot),
                StorageError::ReloadRequired => (Code::ReloadRequired, Action::RefreshSnapshot),
                StorageError::MediaTooLarge => (Code::MediaTooLarge, Action::ChooseAnotherInput),
                StorageError::InvalidWindow => (Code::InvalidWindow, Action::CorrectInput),
            },
            RuntimeError::Closed => (Code::Closed, Action::Stop),
            RuntimeError::RuntimeUnavailable => (Code::RuntimeUnavailable, Action::Stop),
            RuntimeError::InvalidConfiguration => {
                (Code::InvalidConfiguration, Action::CorrectInput)
            }
            RuntimeError::InvalidEndpoint => (Code::InvalidEndpoint, Action::CorrectInput),
            RuntimeError::MissingCredential => (Code::MissingCredential, Action::PairAgain),
            RuntimeError::PermissionDenied => (Code::PermissionDenied, Action::RequestPermission),
            RuntimeError::Refused => (Code::Refused, Action::Stop),
            RuntimeError::Interrupted => (Code::Interrupted, Action::AwaitConnection),
            RuntimeError::TimedOut => (Code::TimedOut, Action::AwaitConnection),
            RuntimeError::Protocol => (Code::Protocol, Action::Stop),
            RuntimeError::AtCapacity => (Code::AtCapacity, Action::WaitForCapacity),
        };
        Self {
            code,
            recovery,
            pending_deliveries: None,
        }
    }
}

impl From<VaultError> for Failure {
    fn from(error: VaultError) -> Self {
        let (code, recovery) = match error {
            VaultError::Locked => (FailureCode::VaultLocked, RecoveryAction::UnlockDevice),
            VaultError::Unavailable => (FailureCode::VaultUnavailable, RecoveryAction::Stop),
            VaultError::InvalidCredential => {
                (FailureCode::InvalidCredential, RecoveryAction::PairAgain)
            }
        };
        Self {
            code,
            recovery,
            pending_deliveries: None,
        }
    }
}

impl From<RoamieError> for FailureCode {
    fn from(error: RoamieError) -> Self {
        match error {
            RoamieError::InvalidIdentifier => Self::InvalidIdentifier,
            RoamieError::CounterExhausted => Self::CounterExhausted,
            RoamieError::InvalidDirectoryLayout => Self::InvalidDirectoryLayout,
            RoamieError::InvalidPairingTicket => Self::InvalidPairingTicket,
            RoamieError::PairingTicketExpired => Self::PairingTicketExpired,
            RoamieError::MachineIdentityMismatch => Self::MachineIdentityMismatch,
            RoamieError::StaleSession => Self::StaleSession,
            RoamieError::StaleOperation => Self::StaleOperation,
            RoamieError::ChannelMismatch => Self::ChannelMismatch,
            RoamieError::EmptyMessage => Self::EmptyMessage,
            RoamieError::InvalidAttachment => Self::InvalidAttachment,
            RoamieError::DuplicateMessage => Self::DuplicateMessage,
            RoamieError::MessageNotFound => Self::MessageNotFound,
            RoamieError::InvalidTransition => Self::InvalidTransition,
            RoamieError::ConflictingEvent => Self::ConflictingEvent,
            RoamieError::InvalidRecoveryState => Self::InvalidRecoveryState,
            RoamieError::InvalidHistoryPage => Self::InvalidHistoryPage,
            RoamieError::NetworkUnavailable => Self::NetworkUnavailable,
            RoamieError::ConnectionUnavailable => Self::ConnectionUnavailable,
            RoamieError::AuthenticationExpired => Self::AuthenticationExpired,
            RoamieError::TokenRevoked => Self::TokenRevoked,
            RoamieError::TrajectoryLimitExceeded => Self::TrajectoryLimitExceeded,
            RoamieError::UnattributedDataError => Self::UnattributedDataError,
            RoamieError::DeliveryReconciliationRequired => Self::DeliveryReconciliationRequired,
            RoamieError::CancellationUnavailable => Self::CancellationUnavailable,
            RoamieError::ReadOnlyChannel => Self::ReadOnlyChannel,
            RoamieError::StorageCapacityExceeded => Self::StorageCapacityExceeded,
            RoamieError::DeliveryOutcomeUnknown => Self::DeliveryOutcomeUnknown,
            RoamieError::MicrophonePermissionDenied => Self::MicrophonePermissionDenied,
            RoamieError::SpeechUnavailable => Self::SpeechUnavailable,
            RoamieError::AudioTooLong => Self::AudioTooLong,
            RoamieError::OperationCancelled => Self::OperationCancelled,
        }
    }
}

impl FailureCode {
    pub(crate) const fn to_runtime_error(self) -> Option<RuntimeError> {
        match self {
            Self::Refused => Some(RuntimeError::Refused),
            Self::TimedOut => Some(RuntimeError::TimedOut),
            Self::Interrupted => Some(RuntimeError::Interrupted),
            Self::AtCapacity => Some(RuntimeError::AtCapacity),
            Self::Protocol => Some(RuntimeError::Protocol),
            Self::SpeechUnavailable => Some(RuntimeError::Domain(RoamieError::SpeechUnavailable)),
            Self::AudioTooLong => Some(RuntimeError::Domain(RoamieError::AudioTooLong)),
            Self::StaleOperation => Some(RuntimeError::Domain(RoamieError::StaleOperation)),
            Self::StaleSession => Some(RuntimeError::Domain(RoamieError::StaleSession)),
            Self::OperationCancelled => Some(RuntimeError::Domain(RoamieError::OperationCancelled)),
            Self::AuthenticationExpired => {
                Some(RuntimeError::Domain(RoamieError::AuthenticationExpired))
            }
            Self::TokenRevoked => Some(RuntimeError::Domain(RoamieError::TokenRevoked)),
            Self::PermissionDenied => Some(RuntimeError::PermissionDenied),
            Self::NetworkUnavailable => Some(RuntimeError::Domain(RoamieError::NetworkUnavailable)),
            Self::ConnectionUnavailable => {
                Some(RuntimeError::Domain(RoamieError::ConnectionUnavailable))
            }
            Self::InvalidAttachment => Some(RuntimeError::Domain(RoamieError::InvalidAttachment)),
            _ => None,
        }
    }
}

impl From<DomainRecovery> for RecoveryAction {
    fn from(action: DomainRecovery) -> Self {
        match action {
            DomainRecovery::CorrectInput => Self::CorrectInput,
            DomainRecovery::AwaitNetwork => Self::AwaitNetwork,
            DomainRecovery::AwaitConnection => Self::AwaitConnection,
            DomainRecovery::Reconnect => Self::Reconnect,
            DomainRecovery::ReconcileDelivery => Self::ReconcileDelivery,
            DomainRecovery::RefreshSnapshot => Self::RefreshSnapshot,
            DomainRecovery::Reauthenticate => Self::Reauthenticate,
            DomainRecovery::PairAgain => Self::PairAgain,
            DomainRecovery::VerifyMachineIdentity => Self::VerifyMachineIdentity,
            DomainRecovery::RequestPermission => Self::RequestPermission,
            DomainRecovery::FreeStorage => Self::FreeStorage,
            DomainRecovery::ChooseAnotherInput => Self::ChooseAnotherInput,
            DomainRecovery::Stop => Self::Stop,
            DomainRecovery::Ignore => Self::Ignore,
        }
    }
}
