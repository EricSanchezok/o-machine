// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::contract::{
    AvatarCueKind, AvatarGaze, AvatarInteraction, AvatarMood, AvatarPhase,
    CreatePairingTicketInput, DEFAULT_AVATAR_SIZE, HomieEvent, MAX_AVATAR_SIZE, MIN_AVATAR_SIZE,
    PetDockSide, PetDockState, SendMessageInput, SettingsPatchInput, ThemeMode,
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
            upload_ids: Vec::new(),
            urgent: false,
            reply_to: None,
        })
        .await;
    assert!(matches!(send_err, Err(HomieError::NotConnected)));

    assert!(matches!(
        runtime
            .create_pairing_ticket(&CreatePairingTicketInput::default())
            .await,
        Err(HomieError::NotConnected)
    ));
    assert!(matches!(
        runtime.list_pairing_tickets().await,
        Err(HomieError::NotConnected)
    ));
    assert!(matches!(
        runtime.revoke_pairing_ticket("pt_1").await,
        Err(HomieError::NotConnected)
    ));
    Ok(())
}

#[tokio::test]
async fn poke_happy_boost_and_gaze_deadband_deduplicates() -> TestResult {
    let dir = TempDir::new()?;
    let runtime = HomieRuntime::with_options(HomieLayout::new(dir.path()), None, None);
    let mut rx = runtime.subscribe();

    let avatar = runtime.interact_avatar(&AvatarInteraction::Poke);
    assert_eq!(avatar.mood, AvatarMood::Happy);
    assert!(matches!(rx.try_recv(), Ok(HomieEvent::AvatarChanged(_))));

    // First update changes `is_near` and `dock`: emits BOTH `AvatarGazeChanged` and `AvatarChanged`.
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
    let mut saw_gaze = false;
    let mut saw_avatar = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            HomieEvent::AvatarGazeChanged(_) => saw_gaze = true,
            HomieEvent::AvatarChanged(_) => saw_avatar = true,
            _ => {}
        }
    }
    assert!(saw_gaze, "dock/near transition must emit AvatarGazeChanged");
    assert!(saw_avatar, "dock/near transition must emit AvatarChanged");

    // Tiny jitter inside deadband emits nothing.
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
    assert!(rx.try_recv().is_err());

    // Pure `dx`/`dy` motion (unchanged `is_near` and `dock`) emits ONLY `AvatarGazeChanged`
    // and NEVER triggers a full `AvatarChanged` snapshot broadcast.
    assert!(runtime.update_gaze_and_dock(
        AvatarGaze {
            dx: -0.5,
            dy: 0.3,
            is_near: true,
        },
        Some(PetDockState {
            side: PetDockSide::Right,
            peeking: true,
        }),
    ));
    assert!(matches!(
        rx.try_recv(),
        Ok(HomieEvent::AvatarGazeChanged(g)) if (g.dx - (-0.5)).abs() < 1e-4 && (g.dy - 0.3).abs() < 1e-4
    ));
    assert!(
        rx.try_recv().is_err(),
        "pure dx/dy motion must not emit AvatarChanged"
    );

    let snap = runtime.avatar_snapshot();
    assert_eq!(snap.dock.side, PetDockSide::Right);
    assert!(snap.dock.peeking);
    Ok(())
}

#[test]
fn download_dir_patches_resets_and_confines_reveal_allowlist() -> TestResult {
    let dir = TempDir::new()?;
    let default_dl = dir.path().join("os-downloads");
    let custom_dl = dir.path().join("custom-downloads");
    let outside_dir = dir.path().join("outside-secrets");
    std::fs::create_dir_all(&custom_dl)?;
    std::fs::create_dir_all(&outside_dir)?;
    let custom_file = custom_dl.join("brief.md");
    let outside_file = outside_dir.join("private.key");
    std::fs::write(&custom_file, b"hello")?;
    std::fs::write(&outside_file, b"secret")?;

    let layout = HomieLayout::with_default_downloads(dir.path().join("homie"), &default_dl);
    let runtime = HomieRuntime::with_options(layout, None, None);

    // Starts at OS default downloads directory.
    assert_eq!(
        runtime.settings_snapshot().resolved_download_dir,
        default_dl.display().to_string()
    );
    assert!(
        runtime
            .settings_snapshot()
            .preferences
            .download_dir
            .is_none()
    );

    // Reject relative, control-character, unapproved, and homie-enclosing paths.
    for bad in [
        "relative/downloads".to_owned(),
        "/tmp/bad\0path".to_owned(),
        custom_dl.display().to_string(),
    ] {
        assert!(matches!(
            runtime.patch_settings(&SettingsPatchInput {
                download_dir: Some(bad),
                ..SettingsPatchInput::default()
            }),
            Err(HomieError::InvalidArgument(_))
        ));
    }
    runtime.approve_download_directory(dir.path());
    assert!(matches!(
        runtime.patch_settings(&SettingsPatchInput {
            download_dir: Some(dir.path().display().to_string()),
            ..SettingsPatchInput::default()
        }),
        Err(HomieError::InvalidArgument(_))
    ));

    // Configure Rust-approved custom absolute download directory.
    runtime.approve_download_directory(&custom_dl);
    let updated = runtime.patch_settings(&SettingsPatchInput {
        download_dir: Some(custom_dl.display().to_string()),
        ..SettingsPatchInput::default()
    })?;
    assert_eq!(
        updated.preferences.download_dir.as_deref(),
        Some(custom_dl.display().to_string().as_str())
    );
    assert_eq!(
        updated.resolved_download_dir,
        custom_dl.display().to_string()
    );

    // Reveal allowlist permits files in custom download dir & cache/blobs, rejects outside files.
    assert!(runtime.is_allowed_reveal_path(&custom_file));
    assert!(!runtime.is_allowed_reveal_path(&outside_file));
    assert!(runtime.validate_reveal_path(&custom_file).is_ok());
    assert!(matches!(
        runtime.validate_reveal_path(&outside_file),
        Err(HomieError::InvalidArgument(_))
    ));

    let cached_dir = dir
        .path()
        .join("homie")
        .join("cache")
        .join("blobs")
        .join("abc123");
    std::fs::create_dir_all(&cached_dir)?;
    let cached_file = cached_dir.join("spec.pdf");
    std::fs::write(&cached_file, b"%PDF-1.7")?;
    assert!(runtime.validate_reveal_path(&cached_file).is_ok());

    // Empty string patch resets download_dir back to OS default and persists cleanly.
    let reset = runtime.patch_settings(&SettingsPatchInput {
        download_dir: Some(String::new()),
        ..SettingsPatchInput::default()
    })?;
    assert!(reset.preferences.download_dir.is_none());
    assert_eq!(
        reset.resolved_download_dir,
        default_dl.display().to_string()
    );
    // Validate reveal on uncreated default download dir and logs dir materializes them safely.
    assert!(runtime.validate_reveal_path(&default_dl).is_ok());
    assert!(default_dl.is_dir());

    let logs_dir = dir.path().join("homie").join("logs");
    assert_eq!(
        runtime.settings_snapshot().logs_dir,
        logs_dir.display().to_string()
    );
    assert!(runtime.validate_reveal_path(&logs_dir).is_ok());
    assert!(logs_dir.is_dir());
    Ok(())
}
