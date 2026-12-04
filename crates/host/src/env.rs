// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure environment-registry descriptors, home directory resolution, and terminal graphics
//! protocol detection with **zero** direct `std::env` reads.
//!
//! Each O-Machine executable (`apps/server/src/env.rs`, `apps/cli/src/env.rs`, etc.) remains the
//! single authoritative owner of process `std::env` access and feeds lookups into these helpers.

use std::ffi::OsString;
use std::path::PathBuf;

/// Standard cross-CLI convention disabling ANSI colors when set to any value.
pub const NO_COLOR: &str = "NO_COLOR";
/// Standard Unix user home directory variable.
pub const ENV_HOME: &str = "HOME";
/// Standard Windows user profile home directory variable.
pub const ENV_USERPROFILE: &str = "USERPROFILE";

const ENV_TERM: &str = "TERM";
const ENV_TERM_PROGRAM: &str = "TERM_PROGRAM";
const ENV_KITTY_WINDOW_ID: &str = "KITTY_WINDOW_ID";
const ENV_GHOSTTY_RESOURCES_DIR: &str = "GHOSTTY_RESOURCES_DIR";
const ENV_WEZTERM_EXECUTABLE: &str = "WEZTERM_EXECUTABLE";
const ENV_TMUX: &str = "TMUX";
const ENV_STY: &str = "STY";

/// Supported inline terminal graphics protocol detected from standard terminal environment vars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalGraphics {
    /// iTerm2 / `WezTerm` inline image protocol (`OSC 1337`).
    ITerm2,
    /// Kitty / Ghostty graphics protocol (`APC G`).
    Kitty,
    /// Universal Unicode half-block fallback (plain SSH, tmux/screen, non-TTY, or `NO_COLOR`).
    UnicodeFallback,
}

/// Static descriptor documenting one environment variable honored by an O-Machine executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvVarSpec {
    /// Exact environment variable name.
    pub name: &'static str,
    /// Owning config section or operational domain.
    pub scope: &'static str,
    /// Effective fallback when unset.
    pub default_hint: &'static str,
    /// When `true`, live inspection (`config env`) masks the value as `[SET]` instead of printing it.
    pub sensitive: bool,
    /// Concise operator description.
    pub description: &'static str,
}

/// Live presence state reported by [`env_status_snapshot_from`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvVarStatus {
    /// Variable is not set in the current environment.
    Unset,
    /// Non-sensitive variable is set to the displayed value.
    Set(String),
    /// Sensitive variable is set (value masked for safety).
    SetRedacted,
}

/// Authoritative provenance of a resolved static credential variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvSource {
    /// Supplied by the live process environment (Docker `-e`, systemd, shell `export`).
    Process,
    /// Loaded from `<data-dir>/secrets.env` (`0600`).
    SecretsFile,
    /// Staged in-memory during interactive onboarding prior to atomic disk persistence.
    Staged,
}

impl EnvSource {
    /// Human-readable short provenance label rendered in CLI tables and wizard prompts.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::SecretsFile => "secrets.env",
            Self::Staged => "staged",
        }
    }
}

/// Captures live presence status for every entry in `specs`, masking sensitive entries.
#[must_use]
pub fn env_status_snapshot_from(
    specs: &'static [EnvVarSpec],
    lookup: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static EnvVarSpec, EnvVarStatus)> {
    specs
        .iter()
        .map(|spec| {
            let status = match lookup(spec.name) {
                None => EnvVarStatus::Unset,
                Some(_) if spec.sensitive => EnvVarStatus::SetRedacted,
                Some(val) => EnvVarStatus::Set(val),
            };
            (spec, status)
        })
        .collect()
}

/// Pure testable detection of inline terminal graphics capability using an injectable env lookup.
#[must_use]
pub fn detect_terminal_graphics_from(
    is_tty: bool,
    lookup: impl Fn(&str) -> Option<String>,
) -> TerminalGraphics {
    if !is_tty || lookup(NO_COLOR).is_some() {
        return TerminalGraphics::UnicodeFallback;
    }
    // Terminal multiplexers strip or mangle raw inline image escape sequences unless
    // passthrough is explicitly configured; prefer clean Unicode half-blocks inside them.
    if lookup(ENV_TMUX).is_some() || lookup(ENV_STY).is_some() {
        return TerminalGraphics::UnicodeFallback;
    }

    let term_program = lookup(ENV_TERM_PROGRAM)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let term = lookup(ENV_TERM).unwrap_or_default().to_ascii_lowercase();

    if term_program == "iterm.app"
        || term_program == "wezterm"
        || lookup(ENV_WEZTERM_EXECUTABLE).is_some()
    {
        return TerminalGraphics::ITerm2;
    }
    if term_program == "ghostty"
        || term == "xterm-ghostty"
        || term == "xterm-kitty"
        || lookup(ENV_GHOSTTY_RESOURCES_DIR).is_some()
        || lookup(ENV_KITTY_WINDOW_ID).is_some()
    {
        return TerminalGraphics::Kitty;
    }
    TerminalGraphics::UnicodeFallback
}

/// Resolves `$HOME/<subdir>`, `$USERPROFILE/<subdir>`, or relative `<subdir>` using an injectable lookup.
#[must_use]
pub fn resolve_home_subdir_from(
    subdir: &str,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> PathBuf {
    lookup(ENV_HOME)
        .or_else(|| lookup(ENV_USERPROFILE))
        .filter(|val| !val.is_empty())
        .map_or_else(
            || PathBuf::from(subdir),
            |home| PathBuf::from(home).join(subdir),
        )
}
