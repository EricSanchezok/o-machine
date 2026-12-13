// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::contract::{
    AvatarCueKind, AvatarGaze, AvatarInteraction, AvatarMood, AvatarPhase, DEFAULT_AVATAR_SIZE,
    MAX_AVATAR_SIZE, MIN_AVATAR_SIZE, PetDockSide, PetDockState, SendMessageInput,
    SettingsPatchInput, ThemeMode,
};
use o_machine_homie_core::{HomieError, HomieLayout, HomieRuntime};
use tempfile::TempDir;

use crate::TestResult;

#[tokio::test]
async fn unpaired_runtime_persists_settings_and_rejects_online_ops_cleanly() -> TestResult {
    let dir = TempDir::new()?;
    let runtime = HomieRuntime::with_options(HomieLayout::new(dir.path()), None, None);
    assert_eq!(runtime.avatar_size(), DEFAULT_AVATAR_SIZE);

    let updated = runtime.patch_settings(&SettingsPatchInput {
        theme: Some(ThemeMode::Dark),
        panel_skin: Some("glass".to_owned()),
        avatar_skin: Some("1010".to_owned()),
        avatar_roundness: Some(72),
        avatar_size: Some(124),
        dnd: Some(true),
        ..SettingsPatchInput::default()
    })?;
    assert_eq!(updated.preferences.theme, ThemeMode::Dark);
    assert_eq!(updated.preferences.panel_skin, "glass");
    assert_eq!(updated.preferences.avatar_skin, "1010");
    assert_eq!(updated.preferences.avatar_roundness, 72);
    assert_eq!(updated.preferences.avatar_size, 124);
    assert_eq!(runtime.avatar_size(), 124);
    assert!(updated.preferences.dnd);
    assert!(runtime.avatar_snapshot().dnd);

    // Extreme avatar sizes clamp strictly to MIN_AVATAR_SIZE..=MAX_AVATAR_SIZE.
    let too_small = runtime.patch_settings(&SettingsPatchInput {
        avatar_size: Some(24),
        ..SettingsPatchInput::default()
    })?;
    assert_eq!(too_small.preferences.avatar_size, MIN_AVATAR_SIZE);
    let too_large = runtime.patch_settings(&SettingsPatchInput {
        avatar_size: Some(400),
        ..SettingsPatchInput::default()
    })?;
    assert_eq!(too_large.preferences.avatar_size, MAX_AVATAR_SIZE);
    let _ = runtime.patch_settings(&SettingsPatchInput {
        avatar_size: Some(124),
        ..SettingsPatchInput::default()
    })?;

    let bad_skin = runtime.patch_settings(&SettingsPatchInput {
        panel_skin: Some("../invalid".to_owned()),
        ..SettingsPatchInput::default()
    });
    assert!(matches!(bad_skin, Err(HomieError::InvalidArgument(_))));

    let bad_avatar_skin = runtime.patch_settings(&SettingsPatchInput {
        avatar_skin: Some("nope".to_owned()),
        ..SettingsPatchInput::default()
    });
    assert!(matches!(
        bad_avatar_skin,
        Err(HomieError::InvalidArgument(_))
    ));

    // Turning DND off emits a monotonic Wake cue.
    let _ = runtime.patch_settings(&SettingsPatchInput {
        dnd: Some(false),
        ..SettingsPatchInput::default()
    })?;
    assert_eq!(
        runtime.avatar_snapshot().cue.map(|c| c.kind),
        Some(AvatarCueKind::Wake)
    );

    // Reloading a fresh runtime from the same directory preserves persisted settings.
    let reloaded = HomieRuntime::with_options(HomieLayout::new(dir.path()), None, None);
    assert_eq!(
        reloaded.settings_snapshot().preferences.theme,
        ThemeMode::Dark
    );
    assert_eq!(reloaded.settings_snapshot().preferences.panel_skin, "glass");
    assert_eq!(reloaded.settings_snapshot().preferences.avatar_skin, "1010");
    assert_eq!(
        reloaded.settings_snapshot().preferences.avatar_roundness,
        72
    );
    assert_eq!(reloaded.settings_snapshot().preferences.avatar_size, 124);
    assert!(!reloaded.settings_snapshot().preferences.dnd);

    // Typing interaction drives AvatarPhase::Typing without mutating panel focus.
    let typing = runtime.interact_avatar(&AvatarInteraction::Typing { active: true });
    assert_eq!(typing.phase, AvatarPhase::Typing);
    let stopped = runtime.interact_avatar(&AvatarInteraction::Typing { active: false });
    assert_eq!(stopped.phase, AvatarPhase::Idle);

    // Dismissing bubbles when empty is idempotent and leaves unread_count at 0.
    let dismissed_one = runtime.dismiss_bubble(Some("missing"));
    assert_eq!(dismissed_one.unread_count, 0);
    let dismissed_all = runtime.dismiss_bubble(None);
    assert_eq!(dismissed_all.unread_count, 0);

    let send_err = runtime
        .send_message(&SendMessageInput {
            text: "hello homie".to_owned(),
            attachment_paths: Vec::new(),
            urgent: false,
            reply_to: None,
        })
        .await;
    assert!(matches!(send_err, Err(HomieError::NotConnected)));
    Ok(())
}

#[tokio::test]
async fn poke_happy_boost_and_gaze_deadband_deduplicates() -> TestResult {
    let dir = TempDir::new()?;
    let runtime = HomieRuntime::with_options(HomieLayout::new(dir.path()), None, None);

    let avatar = runtime.interact_avatar(&AvatarInteraction::Poke);
    assert_eq!(avatar.mood, AvatarMood::Happy);

    // Gaze deadband deduplicates tiny jitter but emits meaningful updates & dock transitions.
    assert!(runtime.update_gaze_and_dock(
        AvatarGaze {
            dx: 0.4,
            dy: -0.2,
            is_near: true,
        },
        Some(PetDockState {
            side: PetDockSide::Right,
            peeking: true,
        }),
    ));
    assert!(!runtime.update_gaze_and_dock(
        AvatarGaze {
            dx: 0.405,
            dy: -0.195,
            is_near: true,
        },
        Some(PetDockState {
            side: PetDockSide::Right,
            peeking: true,
        }),
    ));
    let snap = runtime.avatar_snapshot();
    assert_eq!(snap.dock.side, PetDockSide::Right);
    assert!(snap.dock.peeking);
    Ok(())
}
