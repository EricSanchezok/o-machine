// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 1 (`machine`): pairing, direct connect, and multi-machine switching.

use o_machine_homie_core::contract::{
    CreatePairingTicketInput, DirectConnectInput, IssuedPairingTicket, MachineSnapshot,
    PairMachineInput, PendingPairingTicket, RenameMachineInput,
};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::State;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Returns the current [`MachineSnapshot`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_machine_snapshot(state: State<'_, HomieAppState>) -> MachineSnapshot {
    state.runtime().machine_snapshot()
}

/// Pairs Homie with an O-Machine server via an `om://p/...` pairing URI.
#[tauri::command]
pub(crate) async fn homie_machine_pair(
    state: State<'_, HomieAppState>,
    input: PairMachineInput,
) -> Result<MachineSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .pair_machine(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Connects directly to an O-Machine server via endpoint URL and bearer token.
#[tauri::command]
pub(crate) async fn homie_machine_connect_direct(
    state: State<'_, HomieAppState>,
    input: DirectConnectInput,
) -> Result<MachineSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .connect_direct(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Switches the active paired O-Machine server profile.
#[tauri::command]
pub(crate) async fn homie_machine_select(
    state: State<'_, HomieAppState>,
    name: String,
) -> Result<MachineSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .select_machine(&name)
        .await
        .map_err(|err| map_err(&err))
}

/// Updates or clears the local display nickname for a paired O-Machine server profile.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_machine_rename(
    state: State<'_, HomieAppState>,
    input: RenameMachineInput,
) -> Result<MachineSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .rename_machine(&input)
        .map_err(|err| map_err(&err))
}

/// Removes a paired O-Machine server profile and its local `0600` token files.
#[tauri::command]
pub(crate) async fn homie_machine_remove(
    state: State<'_, HomieAppState>,
    name: String,
) -> Result<MachineSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .remove_machine(&name)
        .await
        .map_err(|err| map_err(&err))
}

/// Forces a clean reconnection to the active paired O-Machine server.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_machine_reconnect(
    state: State<'_, HomieAppState>,
) -> Result<MachineSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .reconnect_machine()
        .map_err(|err| map_err(&err))
}

/// Mints a short-lived, single-use KERI pairing ticket (`pair.create`) with SVG QR vector geometry.
#[tauri::command]
pub(crate) async fn homie_machine_create_pairing_ticket(
    state: State<'_, HomieAppState>,
    input: CreatePairingTicketInput,
) -> Result<IssuedPairingTicket, HomieErrorPayload> {
    state
        .runtime()
        .create_pairing_ticket(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Lists currently active unredeemed pairing tickets on the active server (`pair.list`).
#[tauri::command]
pub(crate) async fn homie_machine_list_pairing_tickets(
    state: State<'_, HomieAppState>,
) -> Result<Vec<PendingPairingTicket>, HomieErrorPayload> {
    state
        .runtime()
        .list_pairing_tickets()
        .await
        .map_err(|err| map_err(&err))
}

/// Revokes an active unredeemed pairing ticket on the active server (`pair.revoke`).
#[tauri::command]
pub(crate) async fn homie_machine_revoke_pairing_ticket(
    state: State<'_, HomieAppState>,
    ticket_id: String,
) -> Result<bool, HomieErrorPayload> {
    state
        .runtime()
        .revoke_pairing_ticket(&ticket_id)
        .await
        .map_err(|err| map_err(&err))
}
