// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host facts, connection identity and resource limits.

use super::VoiceCapabilities;
use crate::Failure;
use o_machine_roamie_core::{
    RoamieError,
    contract::{connection, lifecycle, machine},
    layout::RoamieLayout,
    runtime::{self, RuntimeError},
    storage,
};
use std::time::Duration;

mirror_enum!(
    ApplicationState,
    lifecycle::ApplicationState,
    Foreground,
    Inactive,
    Background
);
mirror_enum!(
    NetworkState,
    lifecycle::NetworkState,
    Unknown,
    Offline,
    Online
);
mirror_enum!(MobilePlatform, runtime::MobilePlatform, Ios, Android);
mirror_enum!(
    AuthenticationState,
    connection::AuthenticationState,
    Authenticated,
    Expired,
    Revoked,
    IdentityMismatch
);
mirror_enum!(
    ConnectionState,
    connection::ConnectionState,
    Disconnected,
    Connecting,
    Connected,
    Reconnecting
);
mirror_enum!(
    SynchronizationState,
    connection::SynchronizationState,
    Pending,
    CatchingUp,
    Current
);

#[derive(Clone, uniffi::Record)]
pub struct StorageDirectories {
    pub data_directory: String,
    pub cache_directory: String,
    pub log_directory: String,
}

impl TryFrom<StorageDirectories> for RoamieLayout {
    type Error = RoamieError;
    fn try_from(paths: StorageDirectories) -> Result<Self, Self::Error> {
        Self::new(
            paths.data_directory.into(),
            paths.cache_directory.into(),
            paths.log_directory.into(),
        )
    }
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct RuntimeConfig {
    pub history_window: u32,
    pub sync_page_size: u32,
    pub concurrent_uploads: u32,
    pub upload_memory_budget_bytes: u64,
    pub media_budget_bytes: u64,
    pub response_timeout_ms: u64,
    pub reply_wait_timeout_ms: u64,
    pub idle_interval_ms: u64,
    pub reconnect_initial_delay_ms: u64,
    pub reconnect_max_delay_ms: u64,
    pub reconnect_max_attempts: Option<u32>,
}

fn milliseconds(value: Duration) -> u64 {
    u64::try_from(value.as_millis()).unwrap_or(u64::MAX)
}

#[uniffi::export]
pub fn default_runtime_config() -> RuntimeConfig {
    let config = runtime::RuntimeConfig::default();
    RuntimeConfig {
        history_window: u32::try_from(config.history_window).unwrap_or(u32::MAX),
        sync_page_size: config.sync_page_size,
        concurrent_uploads: u32::try_from(config.concurrent_uploads).unwrap_or(u32::MAX),
        upload_memory_budget_bytes: config.upload_memory_budget_bytes as u64,
        media_budget_bytes: config.media_budget_bytes as u64,
        response_timeout_ms: milliseconds(config.response_timeout),
        reply_wait_timeout_ms: milliseconds(config.reply_wait_timeout),
        idle_interval_ms: milliseconds(config.idle_interval),
        reconnect_initial_delay_ms: milliseconds(config.reconnect.initial_delay),
        reconnect_max_delay_ms: milliseconds(config.reconnect.max_delay),
        reconnect_max_attempts: config.reconnect.max_attempts,
    }
}

impl TryFrom<RuntimeConfig> for runtime::RuntimeConfig {
    type Error = RuntimeError;
    fn try_from(config: RuntimeConfig) -> Result<Self, Self::Error> {
        let mut reconnect = Self::default().reconnect;
        reconnect.initial_delay = Duration::from_millis(config.reconnect_initial_delay_ms);
        reconnect.max_delay = Duration::from_millis(config.reconnect_max_delay_ms);
        reconnect.max_attempts = config.reconnect_max_attempts;
        Ok(Self {
            history_window: config.history_window as usize,
            sync_page_size: config.sync_page_size,
            concurrent_uploads: config.concurrent_uploads as usize,
            upload_memory_budget_bytes: usize::try_from(config.upload_memory_budget_bytes)
                .map_err(|_| RuntimeError::InvalidConfiguration)?,
            media_budget_bytes: usize::try_from(config.media_budget_bytes)
                .map_err(|_| RuntimeError::InvalidConfiguration)?,
            response_timeout: Duration::from_millis(config.response_timeout_ms),
            reply_wait_timeout: Duration::from_millis(config.reply_wait_timeout_ms),
            idle_interval: Duration::from_millis(config.idle_interval_ms),
            reconnect,
        })
    }
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct DeviceCapabilities {
    pub voice: VoiceCapabilities,
    pub notifications_permitted: bool,
}

impl From<DeviceCapabilities> for lifecycle::DeviceCapabilities {
    fn from(device: DeviceCapabilities) -> Self {
        Self {
            voice: device.voice.into(),
            notifications_permitted: device.notifications_permitted,
        }
    }
}

impl From<lifecycle::DeviceCapabilities> for DeviceCapabilities {
    fn from(device: lifecycle::DeviceCapabilities) -> Self {
        Self {
            voice: device.voice.into(),
            notifications_permitted: device.notifications_permitted,
        }
    }
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct HostState {
    pub application: ApplicationState,
    pub network: NetworkState,
    pub device: DeviceCapabilities,
}

impl From<HostState> for runtime::HostState {
    fn from(host: HostState) -> Self {
        Self {
            application: host.application.into(),
            network: host.network.into(),
            device: host.device.into(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct ChannelIdentity {
    pub machine_id: String,
    pub source_id: String,
}

impl From<&machine::ChannelIdentity> for ChannelIdentity {
    fn from(channel: &machine::ChannelIdentity) -> Self {
        Self {
            machine_id: channel.machine_id.to_string(),
            source_id: channel.source_id.to_string(),
        }
    }
}

impl TryFrom<ChannelIdentity> for machine::ChannelIdentity {
    type Error = proto::IdError;
    fn try_from(channel: ChannelIdentity) -> Result<Self, Self::Error> {
        Ok(Self {
            machine_id: channel.machine_id.try_into()?,
            source_id: channel.source_id.try_into()?,
        })
    }
}

#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct SessionId {
    pub channel: ChannelIdentity,
    pub generation: String,
}

impl From<&machine::SessionId> for SessionId {
    fn from(id: &machine::SessionId) -> Self {
        Self {
            channel: (&id.channel).into(),
            generation: id.generation.into(),
        }
    }
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct PlaneAccess {
    pub data: bool,
    pub control: bool,
    pub extension: bool,
}

impl From<proto::PlaneAccess> for PlaneAccess {
    fn from(planes: proto::PlaneAccess) -> Self {
        Self {
            data: planes.data,
            control: planes.control,
            extension: planes.extension,
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct MachineProfile {
    pub channel: ChannelIdentity,
    pub display_name: String,
    pub planes: PlaneAccess,
}

impl From<&machine::MachineProfile> for MachineProfile {
    fn from(profile: &machine::MachineProfile) -> Self {
        Self {
            channel: (&profile.channel).into(),
            display_name: profile.display_name.clone(),
            planes: profile.planes.into(),
        }
    }
}

#[derive(uniffi::Record)]
pub struct PairingPreview {
    pub machine_id: String,
    pub expires_at_ms: i64,
}

#[derive(uniffi::Enum)]
pub enum RemovalStatus {
    Complete,
    CredentialsPending { failure: Failure },
}

impl From<storage::RemovalStatus> for RemovalStatus {
    fn from(status: storage::RemovalStatus) -> Self {
        match status {
            storage::RemovalStatus::Complete => Self::Complete,
            storage::RemovalStatus::CredentialsPending(error) => Self::CredentialsPending {
                failure: error.into(),
            },
        }
    }
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct SessionEnvironment {
    pub application: ApplicationState,
    pub network: NetworkState,
    pub authentication: AuthenticationState,
    pub planes: PlaneAccess,
    pub data: ConnectionState,
    pub signal: ConnectionState,
    pub device: DeviceCapabilities,
}

impl From<connection::SessionEnvironment> for SessionEnvironment {
    fn from(state: connection::SessionEnvironment) -> Self {
        Self {
            application: state.application.into(),
            network: state.network.into(),
            authentication: state.authentication.into(),
            planes: state.planes.into(),
            data: state.data.into(),
            signal: state.signal.into(),
            device: state.device.into(),
        }
    }
}

mirror_enum!(
    LocationPurpose,
    runtime::LocationPurpose,
    Permission,
    Coarse,
    Current
);
mirror_enum!(
    LocationPermission,
    runtime::LocationPermission,
    Undetermined,
    Denied,
    Approximate,
    Precise
);

#[derive(Clone, Copy, uniffi::Record)]
pub struct LocationFix {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy_m: f64,
    pub observed_age_ms: u64,
}

impl From<LocationFix> for runtime::LocationFix {
    fn from(fix: LocationFix) -> Self {
        Self {
            latitude: fix.latitude,
            longitude: fix.longitude,
            accuracy_m: fix.accuracy_m,
            observed_age_ms: fix.observed_age_ms,
        }
    }
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct LocationReading {
    pub permission: LocationPermission,
    pub fix: Option<LocationFix>,
}

impl From<LocationReading> for runtime::LocationReading {
    fn from(reading: LocationReading) -> Self {
        Self {
            permission: reading.permission.into(),
            fix: reading.fix.map(Into::into),
        }
    }
}
