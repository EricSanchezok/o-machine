// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeSet;

use o_machine_homie_core::contract::{
    ALL_IPC_COMMANDS, ALL_IPC_EVENTS, AvatarIntent, AvatarInteraction, BotsSnapshot, ChatSnapshot,
    ExtensionsSnapshot, PairInput, SendMessageInput, SettingsSnapshot, SettingsUpdateInput,
    ThemeMode,
};
use o_machine_homie_core::{HomieError, HomieLayout, HomieRuntime};

use crate::TestResult;

#[test]
fn ipc_command_and_event_names_are_unique_and_prefixed() {
    let mut cmd_names = BTreeSet::new();
    for (key, name) in ALL_IPC_COMMANDS {
        assert!(
            name.starts_with("homie_"),
            "command {key} ({name}) must start with 'homie_'"
        );
        assert!(
            cmd_names.insert(*name),
            "duplicate IPC command name '{name}'"
        );
    }

    let mut event_names = BTreeSet::new();
    for (key, name) in ALL_IPC_EVENTS {
        assert!(
            name.starts_with("homie://"),
            "event {key} ({name}) must start with 'homie://'"
        );
        assert!(
            event_names.insert(*name),
            "duplicate IPC event name '{name}'"
        );
    }
}

#[test]
fn pair_input_debug_redacts_secret_uri() {
    let input = PairInput {
        pairing_uri: "om://p/top-secret-ticket-123".to_owned(),
        device_label: Some("Homie Mac".to_owned()),
    };
    let rendered = format!("{input:?}");
    assert!(!rendered.contains("top-secret-ticket-123"));
    assert!(rendered.contains("[REDACTED]"));
}

#[test]
fn default_snapshots_round_trip_json() -> TestResult {
    let avatar: AvatarIntent =
        serde_json::from_str(&serde_json::to_string(&AvatarIntent::default())?)?;
    assert_eq!(avatar, AvatarIntent::default());

    let chat: ChatSnapshot =
        serde_json::from_str(&serde_json::to_string(&ChatSnapshot::default())?)?;
    assert_eq!(chat, ChatSnapshot::default());

    let bots: BotsSnapshot =
        serde_json::from_str(&serde_json::to_string(&BotsSnapshot::default())?)?;
    assert_eq!(bots, BotsSnapshot::default());

    let exts: ExtensionsSnapshot =
        serde_json::from_str(&serde_json::to_string(&ExtensionsSnapshot::default())?)?;
    assert_eq!(exts, ExtensionsSnapshot::default());

    let settings: SettingsSnapshot =
        serde_json::from_str(&serde_json::to_string(&SettingsSnapshot::default())?)?;
    assert_eq!(settings, SettingsSnapshot::default());

    let interaction = AvatarInteraction::DropFiles {
        paths: vec!["/tmp/sample.png".to_owned()],
    };
    let decoded: AvatarInteraction = serde_json::from_str(&serde_json::to_string(&interaction)?)?;
    assert_eq!(decoded, interaction);
    Ok(())
}

#[test]
fn runtime_placeholder_methods_preserve_contracts() {
    let runtime = HomieRuntime::new(HomieLayout::new("/tmp/homie-test"));
    let updated = runtime.update_settings(&SettingsUpdateInput {
        theme: Some(ThemeMode::Dark),
        dnd: Some(true),
        ..SettingsUpdateInput::default()
    });
    assert_eq!(updated.preferences.theme, ThemeMode::Dark);
    assert!(updated.preferences.dnd);
    assert!(runtime.avatar_intent().dnd);

    let send_err = runtime.send_message(&SendMessageInput {
        text: "hello homie".to_owned(),
        attachment_paths: Vec::new(),
        urgent: false,
    });
    assert!(matches!(send_err, Err(HomieError::NotImplemented { .. })));

    let empty_err = runtime.send_message(&SendMessageInput {
        text: "   ".to_owned(),
        attachment_paths: Vec::new(),
        urgent: false,
    });
    assert!(matches!(empty_err, Err(HomieError::InvalidArgument(_))));
}
