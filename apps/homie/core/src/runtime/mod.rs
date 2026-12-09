// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level [`HomieRuntime`] orchestrating domain services behind a pure-Rust boundary.

pub mod bot;
pub mod chat;
pub mod connection;
pub mod extension;
pub mod reducer;
pub mod workspace;

use std::sync::RwLock;

use crate::contract::{
    AvatarIntent, AvatarInteraction, BotsSnapshot, ChatSnapshot, ExtensionsSnapshot, PairInput,
    SendMessageInput, SettingsSnapshot, SettingsUpdateInput, WindowPreferences,
};
use crate::error::{HomieError, Result};
use crate::layout::HomieLayout;
use crate::store::HomieStore;

pub use bot::BotService;
pub use chat::ChatService;
pub use connection::ConnectionService;
pub use extension::ExtensionService;
pub use reducer::{ForegroundActivity, RuntimeSignals, reduce_avatar_intent};
pub use workspace::WorkspaceSidecarService;

#[derive(Debug)]
struct RuntimeInner {
    store: HomieStore,
    preferences: WindowPreferences,
    connection: ConnectionService,
    chat: ChatService,
    bots: BotService,
    extensions: ExtensionService,
    workspace: WorkspaceSidecarService,
}

/// Thread-safe pure-Rust runtime facade hosted by `apps/homie/desktop`.
#[derive(Debug)]
pub struct HomieRuntime {
    inner: RwLock<RuntimeInner>,
}

impl HomieRuntime {
    /// Constructs a new Phase 0 [`HomieRuntime`] anchored at `layout`.
    pub fn new(layout: HomieLayout) -> Self {
        let store = HomieStore::new(layout);
        Self {
            inner: RwLock::new(RuntimeInner {
                store,
                preferences: WindowPreferences::default(),
                connection: ConnectionService::new(),
                chat: ChatService::new(),
                bots: BotService::new(),
                extensions: ExtensionService::new(),
                workspace: WorkspaceSidecarService::new(),
            }),
        }
    }

    /// Computes the current [`AvatarIntent`] snapshot via [`reduce_avatar_intent`].
    pub fn avatar_intent(&self) -> AvatarIntent {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let signals = RuntimeSignals {
            connection: guard.connection.state(),
            dnd: guard.preferences.dnd,
            bots: guard.bots.snapshot().bots,
            ..RuntimeSignals::default()
        };
        reduce_avatar_intent(&signals)
    }

    /// Accepts a local avatar interaction from the `pet` window.
    pub fn handle_avatar_interaction(&self, interaction: &AvatarInteraction) -> AvatarIntent {
        tracing::debug!(?interaction, "received placeholder avatar interaction");
        self.avatar_intent()
    }

    /// Returns the current [`ChatSnapshot`].
    pub fn chat_snapshot(&self) -> ChatSnapshot {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .chat
            .snapshot()
    }

    /// Forwards a chat send request to [`ChatService`] (Phase 1 implementation seam).
    pub fn send_message(&self, input: &SendMessageInput) -> Result<()> {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .chat
            .send_message(input)
    }

    /// Cancels the active Foreground turn (Phase 1 implementation seam).
    pub fn cancel_turn(&self) -> Result<()> {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .chat
            .cancel_turn()
    }

    /// Returns the current [`BotsSnapshot`].
    pub fn bots_snapshot(&self) -> BotsSnapshot {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .bots
            .snapshot()
    }

    /// Cancels a running specialist Bot by ID (Phase 1 implementation seam).
    pub fn cancel_bot(&self, bot_id: &str) -> Result<()> {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .bots
            .cancel_bot(bot_id)
    }

    /// Returns the combined [`ExtensionsSnapshot`].
    pub fn extensions_snapshot(&self) -> ExtensionsSnapshot {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ExtensionsSnapshot {
            local_workspace: guard.workspace.state(),
            remote_extensions: guard.extensions.items(),
        }
    }

    /// Toggles Homie's optional bundled `oms-ext-workspace` sidecar (Phase 2 implementation seam).
    pub fn set_local_workspace_enabled(
        &self,
        input: &crate::contract::LocalWorkspaceToggleInput,
    ) -> Result<ExtensionsSnapshot> {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = guard.workspace.set_enabled(input)?;
        Ok(ExtensionsSnapshot {
            local_workspace: guard.workspace.state(),
            remote_extensions: guard.extensions.items(),
        })
    }

    /// Returns the current [`SettingsSnapshot`].
    pub fn settings_snapshot(&self) -> SettingsSnapshot {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        SettingsSnapshot {
            preferences: guard.preferences.clone(),
            machines: Vec::new(),
            data_dir: guard.store.layout().root_dir().display().to_string(),
        }
    }

    /// Applies an in-memory preference update (disk persistence lands in Phase 1).
    pub fn update_settings(&self, patch: &SettingsUpdateInput) -> SettingsSnapshot {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(theme) = patch.theme {
            guard.preferences.theme = theme;
        }
        if let Some(ref shortcut) = patch.wake_shortcut
            && !shortcut.trim().is_empty()
        {
            shortcut
                .trim()
                .clone_into(&mut guard.preferences.wake_shortcut);
        }
        if let Some(always_on_top) = patch.pet_always_on_top {
            guard.preferences.pet_always_on_top = always_on_top;
        }
        if let Some(dnd) = patch.dnd {
            guard.preferences.dnd = dnd;
        }
        if let Some(launch_at_login) = patch.launch_at_login {
            guard.preferences.launch_at_login = launch_at_login;
        }
        SettingsSnapshot {
            preferences: guard.preferences.clone(),
            machines: Vec::new(),
            data_dir: guard.store.layout().root_dir().display().to_string(),
        }
    }

    /// Pairs Homie with an O-Machine server (Phase 1 implementation seam).
    pub fn pair_machine(&self, input: &PairInput) -> Result<SettingsSnapshot> {
        if input.pairing_uri.trim().is_empty() {
            return Err(HomieError::InvalidArgument(
                "pairing_uri must not be empty".to_owned(),
            ));
        }
        Err(HomieError::NotImplemented {
            feature: "runtime.pairing.pair_machine",
        })
    }
}
