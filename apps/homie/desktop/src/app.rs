// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared Tauri managed application state wrapping [`o_machine_homie_core::HomieRuntime`],
//! pure window/overlay state machines, and active native drag coordination.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use o_machine_homie_core::contract::{
    ClientErrorReportInput, DesktopWorkArea, HomieEvent, PetBodyRect, PetBubblePlacement,
    PetOverlayState, PetSatelliteKind, PetSatellitePlacement, PetTrayMode, PetTrayPlacement,
};
use o_machine_homie_core::{HomieLayout, HomieRuntime};
use tauri::{AppHandle, Emitter as _};
use tokio::sync::broadcast::error::RecvError;

use crate::oauth::OAuthLoopbackRegistry;
use crate::windows::{WINDOW_PANEL, WINDOW_PET, WINDOW_PET_BUBBLE, WINDOW_PET_TRAY};

#[derive(Debug, Default)]
struct DragOwnership {
    active: Option<(u64, String)>,
}

/// Managed generation and window ownership tracker for native 120Hz OS-cursor dragging.
///
/// All state transitions (`begin`, `finish_if_current`, `cancel`, `cancel_for`) serialize under a
/// single mutex while mirroring the active generation into an [`AtomicU64`] so the 120Hz cursor
/// loop can check [`Self::is_current`] lock-free.
#[derive(Debug, Default)]
pub struct DesktopDragState {
    active_gen: AtomicU64,
    ownership: Mutex<DragOwnership>,
}

impl DesktopDragState {
    /// Begins a new native drag session for `window_label` and returns its unique generation token.
    pub fn begin(&self, window_label: &str) -> u64 {
        let mut guard = self
            .ownership
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = self
            .active_gen
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        guard.active = Some((generation, window_label.to_owned()));
        generation
    }

    /// Returns `true` if `generation` is still the active drag session (lock-free hot-path check).
    #[inline]
    pub fn is_current(&self, generation: u64) -> bool {
        self.active_gen.load(Ordering::Acquire) == generation
    }

    /// Clears active ownership ONLY if `generation` is still the current drag session.
    pub fn finish_if_current(&self, generation: u64) -> bool {
        let mut guard = self
            .ownership
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .active
            .as_ref()
            .is_some_and(|(active_gen, _)| *active_gen == generation)
        {
            guard.active = None;
            true
        } else {
            false
        }
    }

    /// Cancels any active drag session, returning `(label, generation)` if one was active.
    pub fn cancel(&self) -> Option<(String, u64)> {
        let mut guard = self
            .ownership
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = self.active_gen.fetch_add(1, Ordering::AcqRel);
        guard.active.take().map(|(gen_id, label)| (label, gen_id))
    }

    /// Returns `true` if `window_label` currently owns an in-flight native drag session.
    pub fn is_active_for(&self, window_label: &str) -> bool {
        let guard = self
            .ownership
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .active
            .as_ref()
            .is_some_and(|(_, label)| label == window_label)
    }

    /// Atomically cancels the active drag session ONLY if it currently belongs to `window_label`.
    pub fn cancel_for(&self, window_label: &str) -> Option<(String, u64)> {
        let mut guard = self
            .ownership
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .active
            .as_ref()
            .is_some_and(|(_, label)| label == window_label)
        {
            let _ = self.active_gen.fetch_add(1, Ordering::AcqRel);
            guard.active.take().map(|(gen_id, label)| (label, gen_id))
        } else {
            None
        }
    }
}

/// Pure generation-guarded state machine for Box 2 (`panel`) visibility, active chat tab tracking,
/// frontmost status, delayed blur checks, and macOS Dock unminimize settle windows.
#[derive(Debug)]
pub struct PanelWindowController {
    open: bool,
    frontmost: bool,
    on_chat_tab: bool,
    generation: u64,
    unminimizing_until: Option<Instant>,
}

impl Default for PanelWindowController {
    fn default() -> Self {
        Self {
            open: false,
            frontmost: false,
            on_chat_tab: true,
            generation: 0,
            unminimizing_until: None,
        }
    }
}

impl PanelWindowController {
    /// Records an explicit focus/show/unminimize transition, returning `(generation, transitioned)`.
    pub fn begin_focus(
        &mut self,
        was_minimized: bool,
        settle_window: Duration,
        now: Instant,
    ) -> (u64, bool) {
        self.generation = self.generation.wrapping_add(1);
        self.frontmost = true;
        if was_minimized {
            self.unminimizing_until = Some(now + settle_window);
        }
        let transitioned = !self.open;
        self.open = true;
        (self.generation, transitioned)
    }

    /// Finalizes a delayed unminimize focus re-assert if `expected_gen` is still current.
    /// Returns `None` if superseded by a subsequent hide/close/focus transition.
    pub fn complete_unminimize(&mut self, expected_gen: u64) -> Option<bool> {
        if self.generation != expected_gen {
            return None;
        }
        self.unminimizing_until = None;
        self.frontmost = true;
        let transitioned = !self.open;
        self.open = true;
        Some(transitioned)
    }

    /// Records an explicit hide/close transition, returning `true` if `open` changed to `false`.
    pub fn mark_hidden(&mut self) -> bool {
        self.generation = self.generation.wrapping_add(1);
        self.unminimizing_until = None;
        self.frontmost = false;
        let transitioned = self.open;
        self.open = false;
        transitioned
    }

    /// Records OS focus gained on `panel`, returning `true` if `open` changed to `true`.
    pub fn mark_focused(&mut self) -> bool {
        self.generation = self.generation.wrapping_add(1);
        self.unminimizing_until = None;
        self.frontmost = true;
        let transitioned = !self.open;
        self.open = true;
        transitioned
    }

    /// Starts a delayed blur check and returns its generation token.
    pub fn begin_blur_check(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Applies the outcome of a delayed blur check if `expected_gen` is still current.
    /// Returns `Some(new_open)` ONLY when effective `open` transitioned.
    pub fn finish_blur_check(
        &mut self,
        expected_gen: u64,
        any_homie_focused: bool,
        visible_unminimized: bool,
        now: Instant,
    ) -> Option<bool> {
        if self.generation != expected_gen {
            return None;
        }
        if !any_homie_focused {
            self.frontmost = false;
        }
        self.sync_os_visibility(visible_unminimized, false, now)
    }

    /// Reconciles live OS visibility (`is_visible && !is_minimized`) and focus, suppressing
    /// transient `is_minimized == true` glitches while macOS Dock deminiaturization is in flight.
    /// Returns `Some(new_open)` ONLY when effective `open` transitioned.
    pub fn sync_os_visibility(
        &mut self,
        visible_unminimized: bool,
        focused: bool,
        now: Instant,
    ) -> Option<bool> {
        if visible_unminimized {
            if self.unminimizing_until.is_some_and(|until| now >= until) {
                self.unminimizing_until = None;
            }
            if focused {
                self.frontmost = true;
            }
        } else {
            if self.unminimizing_until.is_some_and(|until| now < until) {
                return None;
            }
            self.unminimizing_until = None;
            self.frontmost = false;
        }

        let next_open = self.frontmost;
        if self.open == next_open {
            None
        } else {
            self.open = next_open;
            Some(next_open)
        }
    }

    /// Returns whether Box 2 (`panel`) is currently open and frontmost relative to external apps.
    #[inline]
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Updates whether Box 2 (`panel`) is currently displaying the primary `chat` view, returning
    /// `true` when [`Self::is_viewing_chat`] transitioned.
    pub fn set_on_chat_tab(&mut self, active: bool) -> bool {
        let prev = self.is_viewing_chat();
        self.on_chat_tab = active;
        self.is_viewing_chat() != prev
    }

    /// Returns `true` strictly when Box 2 (`panel`) is open/frontmost AND displaying the `chat` tab.
    #[inline]
    #[must_use]
    pub const fn is_viewing_chat(&self) -> bool {
        self.open && self.on_chat_tab
    }
}

/// Snapshot of live desktop/runtime inputs driving [`PetOverlayController::sync_bubble`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PetBubbleSyncInput<'a> {
    /// Whether desktop conditions permit showing `pet-bubble` (`pet` visible, not DND, Panel not viewing chat).
    pub allow_display: bool,
    /// Whether Foreground is actively streaming/thinking.
    pub streaming: bool,
    /// Whether at least one Pet bubble entry is queued.
    pub has_bubbles: bool,
    /// Identifier of the current top Pet bubble, if any.
    pub top_bubble_id: Option<&'a str>,
    /// Optional freshly computed desktop placement for `pet-bubble`.
    pub placement: Option<PetSatellitePlacement<PetBubblePlacement>>,
}

/// Outcome of synchronizing `pet-bubble` visibility and auto-unfold state from live runtime signals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PetBubbleSyncAction {
    /// No visibility or overlay state change required.
    None,
    /// Show (or update) `pet-bubble` with the new overlay state.
    Show {
        /// Authoritative overlay state to broadcast.
        state: PetOverlayState,
        /// `true` when transitioning from hidden to visible.
        force_show: bool,
    },
    /// Hide (or update while hidden) `pet-bubble`.
    Hide {
        /// Authoritative overlay state to broadcast.
        state: PetOverlayState,
        /// Generation token guarding the delayed post-exit-animation hide fallback.
        hide_gen: Option<u64>,
    },
}

/// Single-source transient overlay state and satellite hide-generation guards for `pet-tray` & `pet-bubble`.
#[derive(Debug, Default)]
pub struct PetOverlayController {
    /// Authoritative overlay state broadcast identically to `pet`, `pet-tray`, and `pet-bubble`.
    pub(crate) state: PetOverlayState,
    /// Last seen top bubble ID so incoming replies automatically unfold `pet-bubble`.
    last_top_bubble_id: Option<String>,
    /// Monotonic generation bumped on every `pet-tray` open/close transition.
    tray_gen: u64,
    /// Monotonic generation bumped on every `pet-bubble` show/hide transition.
    bubble_gen: u64,
    /// `true` while `pet-bubble` is logically active and should remain visible.
    bubble_visible: bool,
    /// `true` while Box 1 (`pet`) is being dragged so satellites stay cleanly hidden.
    dragging_hidden: bool,
}

impl PetOverlayController {
    /// Transitions `pet-tray` (`closed` | `actions` | `composer`), returning the updated overlay
    /// state and (when transitioning from open to closed) the hide-fallback generation token.
    pub fn set_tray(
        &mut self,
        mode: PetTrayMode,
        placement: Option<PetSatellitePlacement<PetTrayPlacement>>,
    ) -> (PetOverlayState, Option<u64>) {
        if mode == PetTrayMode::Closed {
            if self.state.tray == PetTrayMode::Closed {
                return (self.state.clone(), None);
            }
            self.state.tray = PetTrayMode::Closed;
            self.tray_gen = self.tray_gen.wrapping_add(1);
            return (self.state.clone(), Some(self.tray_gen));
        }

        self.state.tray = mode;
        if let Some(place) = placement {
            self.apply_tray_placement(place);
        }
        self.tray_gen = self.tray_gen.wrapping_add(1);
        (self.state.clone(), None)
    }

    pub(crate) fn apply_tray_placement(&mut self, place: PetSatellitePlacement<PetTrayPlacement>) {
        self.state.tray_placement = place.placement;
        self.state.tray_anchor_x_pt = place.anchor_x_pt;
        self.state.tray_align = place.align;
    }

    pub(crate) fn apply_bubble_placement(
        &mut self,
        place: PetSatellitePlacement<PetBubblePlacement>,
    ) {
        self.state.bubble_placement = place.placement;
        self.state.bubble_anchor_x_pt = place.anchor_x_pt;
        self.state.bubble_anchor_y_pt = place.anchor_y_pt;
        self.state.bubble_align = place.align;
    }

    /// Returns the active `tray_gen` if the tray is currently open, or `None` when closed.
    #[must_use]
    pub fn open_tray_generation(&self) -> Option<u64> {
        (self.state.tray != PetTrayMode::Closed).then_some(self.tray_gen)
    }

    /// Returns `true` only if `expected_gen` still matches an open tray.
    #[must_use]
    pub fn should_close_tray_for_blur(&self, expected_gen: u64) -> bool {
        self.tray_gen == expected_gen && self.state.tray != PetTrayMode::Closed
    }

    /// Returns `true` when the named satellite is currently closed/hidden and safe to hide after
    /// its frontend exit animation completes.
    #[must_use]
    pub fn can_hide_satellite(&self, kind: PetSatelliteKind) -> bool {
        match kind {
            PetSatelliteKind::Tray => self.state.tray == PetTrayMode::Closed,
            PetSatelliteKind::Bubble => !self.bubble_visible,
        }
    }

    /// Returns `true` when a delayed hide-fallback timer for `expected_gen` is still current.
    #[must_use]
    pub fn should_complete_hide_fallback(&self, kind: PetSatelliteKind, expected_gen: u64) -> bool {
        match kind {
            PetSatelliteKind::Tray => {
                self.tray_gen == expected_gen && self.state.tray == PetTrayMode::Closed
            }
            PetSatelliteKind::Bubble => self.bubble_gen == expected_gen && !self.bubble_visible,
        }
    }

    /// Folds (`true`) or unfolds (`false`) active replies between `pet-bubble` and Homie's badge.
    pub fn set_bubble_folded(&mut self, folded: bool) {
        self.state.bubble_folded = folded;
    }

    /// Synchronizes `pet-bubble` visibility, auto-unfold on new replies, and placement anchors.
    pub fn sync_bubble(&mut self, input: PetBubbleSyncInput<'_>) -> PetBubbleSyncAction {
        let prev_state = self.state.clone();
        let was_visible = self.bubble_visible;

        match (input.top_bubble_id, &self.last_top_bubble_id) {
            (None, _) => {
                self.last_top_bubble_id = None;
                self.state.bubble_folded = false;
            }
            (Some(new_id), prev) if prev.as_deref() != Some(new_id) => {
                self.last_top_bubble_id = Some(new_id.to_owned());
                self.state.bubble_folded = false;
            }
            _ => {}
        }
        if input.streaming {
            self.state.bubble_folded = false;
        }

        let should_show = !self.dragging_hidden
            && input.allow_display
            && (input.streaming || (input.has_bubbles && !self.state.bubble_folded));

        if let Some(place) = input.placement {
            self.apply_bubble_placement(place);
        }

        if should_show {
            self.bubble_visible = true;
            self.state.bubble_visible = true;
            if !was_visible {
                self.bubble_gen = self.bubble_gen.wrapping_add(1);
            }
            if !was_visible || self.state != prev_state {
                return PetBubbleSyncAction::Show {
                    state: self.state.clone(),
                    force_show: !was_visible,
                };
            }
            return PetBubbleSyncAction::None;
        }

        self.bubble_visible = false;
        self.state.bubble_visible = false;
        if was_visible {
            self.bubble_gen = self.bubble_gen.wrapping_add(1);
            PetBubbleSyncAction::Hide {
                state: self.state.clone(),
                hide_gen: Some(self.bubble_gen),
            }
        } else if self.state != prev_state {
            PetBubbleSyncAction::Hide {
                state: self.state.clone(),
                hide_gen: None,
            }
        } else {
            PetBubbleSyncAction::None
        }
    }

    /// Immediately resets both satellites to hidden, optionally setting `dragging_hidden`.
    pub fn hide_satellites_immediately(&mut self, mark_dragging: bool) -> PetOverlayState {
        if mark_dragging {
            self.dragging_hidden = true;
        }
        self.state.tray = PetTrayMode::Closed;
        self.state.bubble_visible = false;
        self.bubble_visible = false;
        self.tray_gen = self.tray_gen.wrapping_add(1);
        self.bubble_gen = self.bubble_gen.wrapping_add(1);
        self.state.clone()
    }

    /// Clears drag-suppression after Box 1 (`pet`) finishes moving so bubbles can re-show.
    pub fn resume_after_drag(&mut self) {
        self.dragging_hidden = false;
    }
}

/// Cached logical visibility and desktop bounds of one satellite window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowBounds {
    /// Whether the satellite window is currently visible on screen.
    pub visible: bool,
    /// Last sampled logical desktop rectangle in points.
    pub rect: PetBodyRect,
}

impl Default for WindowBounds {
    fn default() -> Self {
        Self {
            visible: false,
            rect: PetBodyRect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            },
        }
    }
}

impl WindowBounds {
    /// Returns `true` when visible and `(cx, cy)` falls within `pad` points of this window.
    #[must_use]
    pub fn contains_point(self, cx: f64, cy: f64, pad: f64) -> bool {
        self.visible
            && self.rect.width > 0.0
            && self.rect.height > 0.0
            && cx >= self.rect.x - pad
            && cx <= self.rect.x + self.rect.width + pad
            && cy >= self.rect.y - pad
            && cy <= self.rect.y + self.rect.height + pad
    }
}

/// Event-updated cache of Box 1 (`pet`) and companion satellite logical window geometry so
/// `gaze.rs` and `overlay.rs` avoid redundant cross-thread `AppKit` / `NSScreen` queries.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct DesktopGeometryCache {
    /// Whether Box 1 (`pet`) was visible at the last sample or lifecycle event.
    pub pet_visible: bool,
    /// Cached logical desktop rectangle of Box 1 (`pet`).
    pub pet_rect: Option<PetBodyRect>,
    /// Cached logical work area of the monitor hosting Box 1 (`pet`).
    pub pet_work_area: Option<DesktopWorkArea>,
    /// Cached backing scale factor of the primary monitor (for `tao`'s `cursor_position()`).
    pub primary_scale: Option<f64>,
    /// Monotonic timestamp when geometry was last refreshed from OS windows.
    pub refreshed_at: Option<Instant>,
}

impl DesktopGeometryCache {
    /// Returns `true` when cached `pet` geometry and primary scale are populated and within `ttl`.
    #[must_use]
    pub fn is_fresh(&self, now: Instant, ttl: Duration) -> bool {
        self.pet_rect.is_some()
            && self.primary_scale.is_some()
            && self
                .refreshed_at
                .is_some_and(|at| now.saturating_duration_since(at) < ttl)
    }

    /// Records a refreshed geometry snapshot sampled on the OS main thread.
    pub fn record_pet_snapshot(
        &mut self,
        visible: bool,
        rect: Option<PetBodyRect>,
        work_area: Option<DesktopWorkArea>,
        primary_scale: Option<f64>,
        now: Instant,
    ) {
        self.pet_visible = visible;
        if let Some(next_rect) = rect {
            self.pet_rect = Some(next_rect);
        }
        if let Some(area) = work_area {
            self.pet_work_area = Some(area);
        }
        if let Some(scale) = primary_scale {
            self.primary_scale = Some(scale);
        }
        self.refreshed_at = Some(now);
    }

    /// Clears freshness so the next gaze tick or overlay sync re-reads live OS bounds once.
    pub fn invalidate(&mut self) {
        self.refreshed_at = None;
    }
}

const CLIENT_ERROR_WINDOW: Duration = Duration::from_secs(60);
const CLIENT_ERROR_MAX_PER_WINDOW: usize = 20;
const CLIENT_ERROR_MAX_TAG_CHARS: usize = 64;
const CLIENT_ERROR_MAX_BODY_CHARS: usize = 512;

/// Sliding-window rate limiter protecting rolling disk logs from runaway `WebView` error loops.
#[derive(Debug, Default)]
pub struct ClientErrorRateLimiter {
    recent: VecDeque<Instant>,
}

impl ClientErrorRateLimiter {
    /// Returns `true` when a new report at `now` is admitted under the per-minute cap.
    pub fn allow(&mut self, now: Instant) -> bool {
        while self
            .recent
            .front()
            .is_some_and(|ts| now.saturating_duration_since(*ts) >= CLIENT_ERROR_WINDOW)
        {
            self.recent.pop_front();
        }
        if self.recent.len() >= CLIENT_ERROR_MAX_PER_WINDOW {
            return false;
        }
        self.recent.push_back(now);
        true
    }
}

/// Managed desktop application state injected into Tauri IPC commands and window event handlers.
#[derive(Debug, Clone)]
pub(crate) struct HomieAppState {
    runtime: HomieRuntime,
    drag_state: Arc<DesktopDragState>,
    panel_ctrl: Arc<Mutex<PanelWindowController>>,
    pet_overlay: Arc<Mutex<PetOverlayController>>,
    geometry: Arc<Mutex<DesktopGeometryCache>>,
    client_errors: Arc<Mutex<ClientErrorRateLimiter>>,
    tray_blur_suspend_count: Arc<AtomicUsize>,
    shutdown_flag: Arc<AtomicBool>,
    oauth_loopback: Arc<OAuthLoopbackRegistry>,
}

/// RAII guard keeping `pet-tray` auto-close on blur suspended while an OS modal dialog is open.
pub(crate) struct TrayBlurSuspendGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for TrayBlurSuspendGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

impl HomieAppState {
    /// Initializes a new [`HomieAppState`] with a pre-built [`HomieLayout`] and optional sidecar
    /// paths injected by the desktop binary entrypoint.
    pub(crate) fn new(
        layout: HomieLayout,
        workspace_bin_override: Option<PathBuf>,
        current_exe_dir: Option<PathBuf>,
    ) -> Self {
        let runtime = HomieRuntime::with_options(layout, workspace_bin_override, current_exe_dir);
        Self {
            runtime,
            drag_state: Arc::new(DesktopDragState::default()),
            panel_ctrl: Arc::new(Mutex::new(PanelWindowController::default())),
            pet_overlay: Arc::new(Mutex::new(PetOverlayController::default())),
            geometry: Arc::new(Mutex::new(DesktopGeometryCache::default())),
            client_errors: Arc::new(Mutex::new(ClientErrorRateLimiter::default())),
            tray_blur_suspend_count: Arc::new(AtomicUsize::new(0)),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
            oauth_loopback: Arc::new(OAuthLoopbackRegistry::default()),
        }
    }

    /// Borrows the underlying pure-Rust [`HomieRuntime`].
    #[inline]
    pub(crate) const fn runtime(&self) -> &HomieRuntime {
        &self.runtime
    }

    /// Borrows the managed native drag coordinator.
    #[inline]
    pub(crate) const fn drag_state(&self) -> &Arc<DesktopDragState> {
        &self.drag_state
    }

    /// Borrows the managed ephemeral `127.0.0.1` OAuth loopback callback registry.
    #[inline]
    pub(crate) const fn oauth_loopback(&self) -> &Arc<OAuthLoopbackRegistry> {
        &self.oauth_loopback
    }

    /// Mutates or inspects the managed [`PanelWindowController`] under a single lock.
    pub(crate) fn with_panel_ctrl<R>(&self, f: impl FnOnce(&mut PanelWindowController) -> R) -> R {
        let mut guard = self
            .panel_ctrl
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }

    /// Returns a cloned snapshot of the current single-source [`PetOverlayState`].
    pub(crate) fn pet_overlay_snapshot(&self) -> PetOverlayState {
        self.pet_overlay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state
            .clone()
    }

    /// Mutates or inspects the managed [`PetOverlayController`] under a single lock.
    pub(crate) fn with_pet_overlay<R>(&self, f: impl FnOnce(&mut PetOverlayController) -> R) -> R {
        let mut guard = self
            .pet_overlay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }

    /// Mutates or inspects the cached desktop window geometry under a single lock.
    pub(crate) fn with_geometry<R>(&self, f: impl FnOnce(&mut DesktopGeometryCache) -> R) -> R {
        let mut guard = self
            .geometry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }

    /// Marks cached window geometry stale after any move, resize, scale, or visibility transition.
    pub(crate) fn invalidate_geometry(&self) {
        self.with_geometry(DesktopGeometryCache::invalidate);
    }

    /// Logs a bounded, rate-limited `WebView` error report into Homie's rolling diagnostic log.
    pub(crate) fn record_client_error(&self, input: &ClientErrorReportInput) {
        let allowed = self
            .client_errors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .allow(Instant::now());
        if !allowed {
            return;
        }
        let surface = sanitize_client_error_field(&input.surface, CLIENT_ERROR_MAX_TAG_CHARS);
        let kind = sanitize_client_error_field(&input.kind, CLIENT_ERROR_MAX_TAG_CHARS);
        let message = sanitize_client_error_field(&input.message, CLIENT_ERROR_MAX_BODY_CHARS);
        let detail = input
            .detail
            .as_deref()
            .map(|d| sanitize_client_error_field(d, CLIENT_ERROR_MAX_BODY_CHARS))
            .filter(|s| !s.is_empty());
        if let Some(detail) = detail {
            tracing::error!(
                target: "homie::webview",
                surface = %surface,
                kind = %kind,
                message = %message,
                detail = %detail,
                "webview uncaught error"
            );
        } else {
            tracing::error!(
                target: "homie::webview",
                surface = %surface,
                kind = %kind,
                message = %message,
                "webview uncaught error"
            );
        }
    }

    /// Suspends `pet-tray` auto-close on blur until the returned RAII guard is dropped.
    pub(crate) fn suspend_tray_blur(&self) -> TrayBlurSuspendGuard {
        self.tray_blur_suspend_count.fetch_add(1, Ordering::AcqRel);
        TrayBlurSuspendGuard {
            counter: Arc::clone(&self.tray_blur_suspend_count),
        }
    }

    /// Returns `true` while `pet-tray` auto-close on blur is temporarily suspended.
    #[inline]
    pub(crate) fn is_tray_blur_suspended(&self) -> bool {
        self.tray_blur_suspend_count.load(Ordering::Acquire) > 0
    }

    /// Returns `true` once desktop shutdown has begun so background samplers exit cleanly.
    #[inline]
    pub(crate) fn is_shutting_down(&self) -> bool {
        self.shutdown_flag.load(Ordering::Acquire)
    }

    /// Subscribes to [`HomieRuntime::subscribe`] and spawns the single event-bridge task that
    /// routes every [`HomieEvent`] strictly to the webview windows that consume it (and keeps
    /// `pet-bubble` synced on semantic [`HomieEvent::AvatarChanged`] updates), then starts the runtime.
    pub(crate) fn start_background_bridge(&self, app: AppHandle) {
        let mut rx = self.runtime.subscribe();
        let emit_app = app;
        tauri::async_runtime::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        let sync_bubble = matches!(event, HomieEvent::AvatarChanged(_));
                        emit_homie_event(&emit_app, &event);
                        if let HomieEvent::BlobUploadsChanged(ref uploads) = event {
                            crate::windows::reconcile_pet_staged_uploads(&emit_app, uploads);
                        }
                        if sync_bubble {
                            crate::windows::sync_pet_bubble_from_runtime(&emit_app);
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "desktop event forwarder lagged behind runtime");
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });

        let runtime = self.runtime.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(err) = runtime.start().await {
                tracing::warn!(error = %err, "homie runtime startup encountered an error");
            }
        });
    }

    /// Synchronously cancels active OAuth loopback listeners and shuts down [`HomieRuntime`]
    /// during application exit so WebSocket sessions and any bundled sidecar terminate cleanly.
    pub(crate) fn shutdown_blocking(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        self.oauth_loopback.cancel_all();
        let runtime = self.runtime.clone();
        tauri::async_runtime::block_on(async move {
            runtime.shutdown().await;
        });
    }
}

const ALL_SURFACES: &[&str] = &[WINDOW_PANEL, WINDOW_PET, WINDOW_PET_TRAY, WINDOW_PET_BUBBLE];
const PANEL_ONLY: &[&str] = &[WINDOW_PANEL];
const PANEL_AND_TRAY: &[&str] = &[WINDOW_PANEL, WINDOW_PET_TRAY];
const PET_ONLY: &[&str] = &[WINDOW_PET];

fn emit_to_targets<T: serde::Serialize + Clone>(
    app: &AppHandle,
    targets: &[&str],
    channel: &str,
    payload: &T,
) {
    for &label in targets {
        if let Err(err) = app.emit_to(label, channel, payload.clone()) {
            tracing::warn!(
                channel,
                label,
                error = %err,
                "failed to emit targeted runtime event"
            );
        }
    }
}

fn emit_homie_event(app: &AppHandle, event: &HomieEvent) {
    let channel = event.ipc_name();
    match event {
        HomieEvent::MachineChanged(payload) => emit_to_targets(app, PANEL_ONLY, channel, payload),
        HomieEvent::ChatChanged(payload) => emit_to_targets(app, PANEL_ONLY, channel, payload),
        HomieEvent::BotChanged(payload) => emit_to_targets(app, PANEL_ONLY, channel, payload),
        HomieEvent::BotThreadChanged(payload) => {
            emit_to_targets(app, PANEL_ONLY, channel, &payload.as_deref());
        }
        HomieEvent::ExtensionChanged(payload) => emit_to_targets(app, PANEL_ONLY, channel, payload),
        HomieEvent::ExtensionSignal(payload) => emit_to_targets(app, PANEL_ONLY, channel, payload),
        HomieEvent::WorkspaceChanged(payload) => emit_to_targets(app, PANEL_ONLY, channel, payload),
        HomieEvent::OracleChanged(payload) => emit_to_targets(app, PANEL_ONLY, channel, payload),
        HomieEvent::BlobUploadsChanged(payload) => {
            emit_to_targets(app, PANEL_AND_TRAY, channel, payload);
        }
        HomieEvent::AvatarGazeChanged(payload) => emit_to_targets(app, PET_ONLY, channel, payload),
        HomieEvent::AvatarChanged(payload) => emit_to_targets(app, ALL_SURFACES, channel, payload),
        HomieEvent::SettingsChanged(payload) => {
            emit_to_targets(app, ALL_SURFACES, channel, payload);
        }
    }
}

fn sanitize_client_error_field(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(max_chars)
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}
