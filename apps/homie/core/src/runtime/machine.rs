// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 1 (`machine`) runtime operations: KERI pairing, direct connect, multi-machine
//! selection, profile removal, and session reconnection.

use sdk::{ClientConfig, OMachineClient, PairOptions};

use crate::contract::{
    ConnectionState, DirectConnectInput, HomieEvent, MachineSnapshot, PairMachineInput,
    RenameMachineInput,
};
use crate::error::{HomieError, Result};
use crate::runtime::{HomieRuntime, chat};
use crate::store::{MachineProfile, StoredToken, derive_machine_name, normalize_machine_label};

impl HomieRuntime {
    /// Returns the current [`MachineSnapshot`].
    pub fn machine_snapshot(&self) -> MachineSnapshot {
        self.shared.read_state().machine_snapshot()
    }

    /// Redeems an `om://p/...` KERI pairing ticket, saves the verified profile and `0600` token,
    /// activates the new machine, and starts resilient Data + Signal connections.
    pub async fn pair_machine(&self, input: &PairMachineInput) -> Result<MachineSnapshot> {
        let uri = input.pairing_uri.trim();
        if uri.is_empty() {
            return Err(HomieError::InvalidArgument(
                "pairing_uri must not be empty".to_owned(),
            ));
        }

        let label = input
            .device_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Homie")
            .to_owned();
        let mut opts = PairOptions::for_surface("desktop", Some(label));
        opts.allow_insecure_http = input.allow_insecure_http;

        let custom_label = normalize_machine_label(input.label.as_deref())?;
        let paired = OMachineClient::pair_from_uri(uri, opts).await?;
        let existing = self.shared.store.load_machines()?;
        let hint = paired
            .identity
            .profile
            .profile
            .display_name
            .as_deref()
            .or(paired.identity.profile.profile.handle.as_deref())
            .unwrap_or_else(|| paired.machine_id.as_str());
        let machine_name =
            derive_machine_name(input.machine_name.as_deref(), hint, &existing.machines)?;

        let profile = MachineProfile {
            machine_id: Some(paired.machine_id),
            endpoints: paired.client.endpoints(),
            source_id: paired.source_id,
            device_label: paired.label,
            token_id: paired.token_id,
            label: custom_label,
            display_name: paired.identity.profile.profile.display_name,
            handle: paired.identity.profile.profile.handle,
            planes: paired.planes,
            paired_at_ms: chat::now_epoch_ms(),
            profile_version: paired.identity.profile.profile.version,
            allow_insecure_http: input.allow_insecure_http,
            workspace_extension_id: None,
        };
        let token = StoredToken::new(paired.token)?;
        let saved_name = self
            .shared
            .store
            .upsert_machine(&machine_name, profile, &token, true)?;
        let loaded = self.shared.store.load_machine(&saved_name)?;
        self.switch_active_session(&loaded).await
    }

    /// Connects directly to an `oms` endpoint using a bearer token, verifies identity via
    /// `token.whoami` (and `/v1/identity` when initialized), persists `0600` credentials, and
    /// activates the session.
    pub async fn connect_direct(&self, input: &DirectConnectInput) -> Result<MachineSnapshot> {
        let endpoint = input.endpoint.trim();
        let raw_token = input.token.trim();
        if endpoint.is_empty() {
            return Err(HomieError::InvalidArgument(
                "endpoint must not be empty".to_owned(),
            ));
        }
        if raw_token.is_empty() {
            return Err(HomieError::InvalidArgument(
                "token must not be empty".to_owned(),
            ));
        }

        let custom_label = normalize_machine_label(input.label.as_deref())?;
        let mut cfg = ClientConfig::new(endpoint, raw_token);
        cfg.allow_insecure_http = input.allow_insecure_http;
        let probe_client = OMachineClient::new(cfg)?;
        let whoami = probe_client.tokens().whoami().await?;

        let (machine_id, endpoints, display_name, handle, profile_version) =
            match probe_client.identity().fetch(true).await {
                Ok(snapshot) => (
                    Some(snapshot.machine_id),
                    probe_client.endpoints(),
                    snapshot.profile.profile.display_name,
                    snapshot.profile.profile.handle,
                    snapshot.profile.profile.version,
                ),
                Err(_) => (
                    whoami.machine_id.clone(),
                    probe_client.endpoints(),
                    None,
                    None,
                    0,
                ),
            };

        let existing = self.shared.store.load_machines()?;
        let hint = display_name
            .as_deref()
            .or(handle.as_deref())
            .or_else(|| machine_id.as_ref().map(proto::MachineId::as_str))
            .unwrap_or("direct");
        let machine_name =
            derive_machine_name(input.machine_name.as_deref(), hint, &existing.machines)?;

        let profile = MachineProfile {
            machine_id,
            endpoints,
            source_id: whoami.source_id,
            device_label: whoami.label,
            token_id: whoami.token_id,
            label: custom_label,
            display_name,
            handle,
            planes: whoami.planes,
            paired_at_ms: chat::now_epoch_ms(),
            profile_version,
            allow_insecure_http: input.allow_insecure_http,
            workspace_extension_id: None,
        };
        let token = StoredToken::new(raw_token)?;
        let saved_name = self
            .shared
            .store
            .upsert_machine(&machine_name, profile, &token, true)?;
        let loaded = self.shared.store.load_machine(&saved_name)?;
        self.switch_active_session(&loaded).await
    }

    /// Switches the active paired machine profile and reconnects cleanly.
    pub async fn select_machine(&self, name: &str) -> Result<MachineSnapshot> {
        let loaded = self.shared.store.select_machine(name)?;
        self.switch_active_session(&loaded).await
    }

    /// Updates or clears the local user-assigned display nickname for any paired machine profile
    /// (works offline and for standby machines) and broadcasts the refreshed [`MachineSnapshot`].
    pub fn rename_machine(&self, input: &RenameMachineInput) -> Result<MachineSnapshot> {
        self.shared
            .store
            .rename_machine(&input.name, input.label.as_deref())?;
        let (active, machines) = self.shared.store.list_machine_summaries()?;
        let machine_snap = {
            let mut guard = self.shared.write_state();
            guard.active_machine = active;
            guard.machines = machines;
            guard.machine_snapshot()
        };
        self.shared
            .emit(HomieEvent::MachineChanged(machine_snap.clone()));
        Ok(machine_snap)
    }

    /// Removes a paired machine profile and its `0600` device/workspace token files.
    pub async fn remove_machine(&self, name: &str) -> Result<MachineSnapshot> {
        let was_active = self.shared.read_state().active_machine.as_deref() == Some(name.trim());
        let next_active = self.shared.store.remove_machine(name)?;

        if was_active {
            self.stop_active_session_and_workspace().await;
            if let Some(ref next_name) = next_active {
                let loaded = self.shared.store.load_machine(next_name)?;
                return self.switch_active_session(&loaded).await;
            }
            let (active, machines) = self.shared.store.list_machine_summaries()?;
            let (machine_snap, chat_snap, bots_snap, ext_snap, avatar_snap) = {
                let mut guard = self.shared.write_state();
                guard.active_machine = active;
                guard.machines = machines;
                guard.connection = ConnectionState::Unpaired;
                guard.clear_session_projections();
                (
                    guard.machine_snapshot(),
                    guard.chat.snapshot(),
                    guard.bots.snapshot(),
                    guard.extensions.snapshot(),
                    guard.avatar_intent(),
                )
            };
            self.shared
                .emit(HomieEvent::MachineChanged(machine_snap.clone()));
            self.shared.emit(HomieEvent::ChatChanged(chat_snap));
            self.shared.emit(HomieEvent::BotChanged(bots_snap));
            self.shared.emit(HomieEvent::ExtensionChanged(ext_snap));
            self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
            return Ok(machine_snap);
        }

        let (active, machines) = self.shared.store.list_machine_summaries()?;
        let machine_snap = {
            let mut guard = self.shared.write_state();
            guard.active_machine = active;
            guard.machines = machines;
            guard.machine_snapshot()
        };
        self.shared
            .emit(HomieEvent::MachineChanged(machine_snap.clone()));
        Ok(machine_snap)
    }

    /// Forces a fresh reconnect to the active paired O-Machine server, preserving the current
    /// channel cursor so `Sync { since_id }` catches up seamlessly.
    pub fn reconnect_machine(&self) -> Result<MachineSnapshot> {
        let loaded = self
            .shared
            .store
            .load_active_machine()?
            .ok_or(HomieError::NotConnected)?;
        let since_id = self.shared.read_state().chat.last_seen_event_id();
        self.launch_session(&loaded, since_id)?;
        Ok(self.machine_snapshot())
    }
}
