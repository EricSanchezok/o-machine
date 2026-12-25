// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::time::{Duration, Instant};

use o_machine_homie_core::contract::{
    DesktopWorkArea, PetBodyRect, PetDockSide, PetDockState, PetSatelliteKind, PetTrayMode,
};
use o_machine_homie_desktop::gaze::{
    GAZE_ACTIVE_INTERVAL, GAZE_IDLE_INTERVAL, GAZE_SLEEP_INTERVAL,
};
use o_machine_homie_desktop::{
    ClientErrorRateLimiter, DesktopDragState, DesktopGeometryCache, PanelWindowController,
    PetBubbleSyncAction, PetBubbleSyncInput, PetOverlayController, WindowBounds,
    next_gaze_poll_interval, validate_external_url,
};

use crate::TestResult;

#[test]
fn panel_controller_guards_unminimize_grace_and_rejects_stale_timers() {
    let mut ctrl = PanelWindowController::default();
    assert!(!ctrl.is_open());

    let t0 = Instant::now();
    let (focus_gen, transitioned) = ctrl.begin_focus(true, Duration::from_millis(320), t0);
    assert!(transitioned);
    assert!(ctrl.is_open());

    // Transient `is_minimized == true` during Dock deminiaturization does not flip `open` to false.
    assert_eq!(
        ctrl.sync_os_visibility(false, false, t0 + Duration::from_millis(80)),
        None
    );
    assert!(ctrl.is_open());

    // Explicit hide supersedes the in-flight unminimize timer generation.
    assert!(ctrl.mark_hidden());
    assert!(!ctrl.is_open());
    assert_eq!(ctrl.complete_unminimize(focus_gen), None);
    assert!(!ctrl.is_open());

    // Re-focus -> blur check started -> re-focused before timer fires rejects stale blur check.
    assert!(ctrl.mark_focused());
    let stale_blur_gen = ctrl.begin_blur_check();
    assert!(!ctrl.mark_focused());
    assert_eq!(
        ctrl.finish_blur_check(stale_blur_gen, false, true, t0 + Duration::from_millis(400)),
        None
    );
    assert!(ctrl.is_open());

    // Current blur check when external app took focus marks panel no longer open/frontmost.
    let active_blur_gen = ctrl.begin_blur_check();
    assert_eq!(
        ctrl.finish_blur_check(
            active_blur_gen,
            false,
            true,
            t0 + Duration::from_millis(500),
        ),
        Some(false)
    );
    assert!(!ctrl.is_open());

    // After settle window expires, real OS minimization clears open state cleanly.
    let (focus_gen2, transitioned2) = ctrl.begin_focus(
        true,
        Duration::from_millis(200),
        t0 + Duration::from_millis(600),
    );
    assert!(transitioned2);
    assert_eq!(ctrl.complete_unminimize(focus_gen2), Some(false));
    assert_eq!(
        ctrl.sync_os_visibility(false, false, t0 + Duration::from_millis(900)),
        Some(false)
    );
    assert!(!ctrl.is_open());
}

#[test]
fn panel_controller_tracks_viewing_chat_strictly_across_open_and_tab_switches() {
    let mut ctrl = PanelWindowController::default();
    assert!(!ctrl.is_viewing_chat());

    // Default tab is `chat`: focusing Panel activates `is_viewing_chat`.
    assert!(ctrl.mark_focused());
    assert!(ctrl.is_viewing_chat());

    // Switching off `chat` tab clears `is_viewing_chat` while keeping `open == true`.
    assert!(ctrl.set_on_chat_tab(false));
    assert!(ctrl.is_open());
    assert!(!ctrl.is_viewing_chat());
    assert!(!ctrl.set_on_chat_tab(false));

    // Switching back to `chat` tab re-activates `is_viewing_chat`.
    assert!(ctrl.set_on_chat_tab(true));
    assert!(ctrl.is_viewing_chat());

    // Hiding Panel clears `is_viewing_chat`; switching tabs while closed does not trigger transition.
    assert!(ctrl.mark_hidden());
    assert!(!ctrl.is_viewing_chat());
    assert!(!ctrl.set_on_chat_tab(false));
    assert!(!ctrl.set_on_chat_tab(true));
}

#[test]
fn desktop_drag_state_enforces_atomic_window_ownership_and_generations() {
    let drag = DesktopDragState::default();

    let g1 = drag.begin("pet");
    assert!(drag.is_current(g1));
    assert!(drag.is_active_for("pet"));
    assert!(!drag.is_active_for("panel"));

    // Canceling another window never interferes with the active owner.
    assert!(drag.cancel_for("panel").is_none());
    assert!(drag.is_current(g1));
    assert!(drag.is_active_for("pet"));

    // A superseding drag invalidates `g1` so its finishing loop cannot clear the newer owner.
    let g2 = drag.begin("panel");
    assert_ne!(g1, g2);
    assert!(!drag.is_current(g1));
    assert!(drag.is_current(g2));
    assert!(!drag.finish_if_current(g1));
    assert!(drag.is_active_for("panel"));

    assert!(drag.finish_if_current(g2));
    assert!(!drag.is_active_for("panel"));
    assert!(drag.cancel_for("panel").is_none());

    let g3 = drag.begin("pet");
    let cancelled = drag.cancel_for("pet");
    assert_eq!(cancelled, Some(("pet".to_owned(), g3)));
    assert!(!drag.is_current(g3));
    assert!(!drag.is_active_for("pet"));
}

#[test]
fn pet_overlay_controller_tracks_generations_and_hides_satellites_synchronously() -> TestResult {
    let mut overlay = PetOverlayController::default();
    assert_eq!(overlay.open_tray_generation(), None);
    assert!(!overlay.should_close_tray_for_blur(0));
    assert!(overlay.can_hide_satellite(PetSatelliteKind::Tray));
    assert!(overlay.can_hide_satellite(PetSatelliteKind::Bubble));

    // Opening the tray mints a live blur generation; stale generations cannot close it.
    let (opened_tray, open_hide_gen) = overlay.set_tray(PetTrayMode::Actions, None);
    assert_eq!(opened_tray.tray, PetTrayMode::Actions);
    assert_eq!(open_hide_gen, None);
    let tray_gen = overlay
        .open_tray_generation()
        .ok_or("expected open tray generation")?;
    assert!(overlay.should_close_tray_for_blur(tray_gen));
    assert!(!overlay.should_close_tray_for_blur(tray_gen.wrapping_sub(1)));
    assert!(!overlay.can_hide_satellite(PetSatelliteKind::Tray));

    // Closing then reopening invalidates the earlier delayed hide-fallback generation.
    let (closed_tray, first_hide_gen) = overlay.set_tray(PetTrayMode::Closed, None);
    assert_eq!(closed_tray.tray, PetTrayMode::Closed);
    let first_hide_gen = first_hide_gen.ok_or("closing open tray must return hide fallback gen")?;
    assert!(overlay.should_complete_hide_fallback(PetSatelliteKind::Tray, first_hide_gen));
    let (reopened_tray, _) = overlay.set_tray(PetTrayMode::Composer, None);
    assert_eq!(reopened_tray.tray, PetTrayMode::Composer);
    assert!(!overlay.should_complete_hide_fallback(PetSatelliteKind::Tray, first_hide_gen));
    let reopened_gen = overlay
        .open_tray_generation()
        .ok_or("expected reopened tray generation")?;
    assert_ne!(reopened_gen, tray_gen);

    // Syncing an incoming reply displays the bubble; folding hides it until a newer reply arrives.
    let visible_reply = PetBubbleSyncInput {
        allow_display: true,
        has_bubbles: true,
        top_bubble_id: Some("bubble_1"),
        ..PetBubbleSyncInput::default()
    };
    assert!(matches!(
        overlay.sync_bubble(visible_reply),
        PetBubbleSyncAction::Show { ref state, force_show: true } if state.bubble_visible
    ));
    assert!(!overlay.can_hide_satellite(PetSatelliteKind::Bubble));

    overlay.set_bubble_folded(true);
    let fold_hide_gen = match overlay.sync_bubble(visible_reply) {
        PetBubbleSyncAction::Hide { state, hide_gen } => {
            assert!(!state.bubble_visible);
            hide_gen.ok_or("hiding visible bubble must return fallback generation")?
        }
        other => return Err(format!("expected Hide after folding, got {other:?}").into()),
    };
    assert!(overlay.should_complete_hide_fallback(PetSatelliteKind::Bubble, fold_hide_gen));

    // A new reply auto-unfolds the bubble and invalidates the previous hide-fallback timer.
    let newer_reply = PetBubbleSyncInput {
        top_bubble_id: Some("bubble_2"),
        ..visible_reply
    };
    assert!(matches!(
        overlay.sync_bubble(newer_reply),
        PetBubbleSyncAction::Show { ref state, force_show: true }
            if state.bubble_visible && !state.bubble_folded
    ));
    assert!(!overlay.should_complete_hide_fallback(PetSatelliteKind::Bubble, fold_hide_gen));

    // Drag start hides both satellites immediately, suppresses bubble re-show until drag ends,
    // and invalidates prior blur generations.
    let hidden = overlay.hide_satellites_immediately(true);
    assert_eq!(hidden.tray, PetTrayMode::Closed);
    assert!(!hidden.bubble_visible);
    assert_eq!(overlay.open_tray_generation(), None);
    assert!(!overlay.should_close_tray_for_blur(reopened_gen));
    assert!(overlay.can_hide_satellite(PetSatelliteKind::Tray));
    assert!(overlay.can_hide_satellite(PetSatelliteKind::Bubble));
    assert_eq!(overlay.sync_bubble(newer_reply), PetBubbleSyncAction::None);

    overlay.resume_after_drag();
    assert!(matches!(
        overlay.sync_bubble(newer_reply),
        PetBubbleSyncAction::Show { ref state, force_show: true } if state.bubble_visible
    ));
    Ok(())
}

#[test]
fn validate_external_url_allows_only_well_formed_http_and_https() {
    assert_eq!(
        validate_external_url(" https://example.com/docs?q=1 ")
            .ok()
            .as_deref(),
        Some("https://example.com/docs?q=1")
    );
    assert_eq!(
        validate_external_url("http://127.0.0.1:8080/callback")
            .ok()
            .as_deref(),
        Some("http://127.0.0.1:8080/callback")
    );

    for bad in [
        "",
        "   ",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "mailto:test@example.com",
        "https://",
        "http://",
        "https://example.com/ok\nLocation: evil",
        "https://example.com/\r\n",
    ] {
        assert!(
            validate_external_url(bad).is_err(),
            "expected URL '{bad:?}' to be rejected"
        );
    }
}

#[test]
fn desktop_geometry_cache_tracks_ttl_invalidation_and_satellite_hit_testing() {
    let mut cache = DesktopGeometryCache::default();
    let t0 = Instant::now();
    let ttl = Duration::from_secs(2);
    assert!(!cache.is_fresh(t0, ttl));

    cache.record_pet_snapshot(
        true,
        Some(PetBodyRect {
            x: 100.0,
            y: 100.0,
            width: 140.0,
            height: 140.0,
        }),
        Some(DesktopWorkArea {
            left: 0.0,
            top: 0.0,
            right: 1440.0,
            bottom: 900.0,
        }),
        Some(2.0),
        t0,
    );
    assert!(cache.is_fresh(t0 + Duration::from_millis(500), ttl));
    assert!(!cache.is_fresh(t0 + Duration::from_secs(2), ttl));

    let tray = WindowBounds {
        visible: true,
        rect: PetBodyRect {
            x: 200.0,
            y: 250.0,
            width: 180.0,
            height: 44.0,
        },
    };
    assert!(tray.contains_point(250.0, 270.0, 8.0));
    assert!(tray.contains_point(194.0, 270.0, 8.0));
    assert!(!tray.contains_point(10.0, 10.0, 8.0));

    cache.invalidate();
    assert!(!cache.is_fresh(t0 + Duration::from_millis(100), ttl));
}

#[test]
fn client_error_rate_limiter_enforces_sliding_window_cap() {
    let mut limiter = ClientErrorRateLimiter::default();
    let t0 = Instant::now();
    for _ in 0..20 {
        assert!(limiter.allow(t0));
    }
    assert!(
        !limiter.allow(t0 + Duration::from_secs(30)),
        "21st report within 60s window must be dropped"
    );
    assert!(
        limiter.allow(t0 + Duration::from_secs(61)),
        "reports must resume cleanly once sliding window elapses"
    );
}

#[test]
fn gaze_poll_interval_downclocks_when_idle_hidden_or_dnd_undocked() {
    let undocked = PetDockState::default();
    let tucked = PetDockState {
        side: PetDockSide::Right,
        peeking: false,
    };
    let peeking = PetDockState {
        side: PetDockSide::Right,
        peeking: true,
    };

    assert_eq!(
        next_gaze_poll_interval(false, false, undocked, false),
        GAZE_SLEEP_INTERVAL
    );
    assert_eq!(
        next_gaze_poll_interval(true, false, undocked, false),
        GAZE_ACTIVE_INTERVAL
    );
    assert_eq!(
        next_gaze_poll_interval(true, false, peeking, true),
        GAZE_ACTIVE_INTERVAL
    );
    assert_eq!(
        next_gaze_poll_interval(true, false, undocked, true),
        GAZE_IDLE_INTERVAL
    );
    assert_eq!(
        next_gaze_poll_interval(true, true, tucked, true),
        GAZE_IDLE_INTERVAL
    );
    assert_eq!(
        next_gaze_poll_interval(true, true, undocked, true),
        GAZE_SLEEP_INTERVAL
    );
}
