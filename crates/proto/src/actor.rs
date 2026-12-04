// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified actor identity shared across hooks, observations, and billing telemetry.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::id::{BotId, ExtensionId, SourceId};

/// Canonical execution actor across Foreground, specialist Bots, out-of-process extensions,
/// and Control Plane operators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Actor {
    /// Singleton Foreground consciousness.
    Foreground,
    /// Specialist sub-agent `Bot`.
    Bot {
        /// Persistent bot identifier.
        id: BotId,
        /// Human-readable bot handle.
        name: String,
        /// Bot responsibility summary when available (e.g. during `BeforeInfer`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        /// Current peer-to-peer delegation hop depth.
        #[serde(default)]
        hop: u8,
    },
    /// Out-of-process extension invoking host services (e.g. `inference.generate`).
    Extension {
        /// Canonical extension identifier.
        id: ExtensionId,
    },
    /// Full Control Plane operator invoking host services directly.
    Control {
        /// Authenticated operator `SourceId`.
        source_id: SourceId,
    },
}

impl Actor {
    /// Returns `true` when this actor is [`Actor::Foreground`].
    #[inline]
    #[must_use]
    pub const fn is_foreground(&self) -> bool {
        matches!(self, Self::Foreground)
    }

    /// Returns `true` when this actor is [`Actor::Bot`].
    #[inline]
    #[must_use]
    pub const fn is_bot(&self) -> bool {
        matches!(self, Self::Bot { .. })
    }

    /// Returns the persistent [`BotId`] when this actor is [`Actor::Bot`].
    #[inline]
    #[must_use]
    pub const fn bot_id(&self) -> Option<&BotId> {
        match self {
            Self::Bot { id, .. } => Some(id),
            _ => None,
        }
    }

    /// Returns the human-readable bot handle when this actor is [`Actor::Bot`].
    #[inline]
    #[must_use]
    pub fn bot_name(&self) -> Option<&str> {
        match self {
            Self::Bot { name, .. } => Some(name.as_str()),
            _ => None,
        }
    }

    /// Returns the canonical [`ExtensionId`] when this actor is [`Actor::Extension`].
    #[inline]
    #[must_use]
    pub const fn extension_id(&self) -> Option<&ExtensionId> {
        match self {
            Self::Extension { id } => Some(id),
            _ => None,
        }
    }

    /// Returns the authenticated [`SourceId`] when this actor is [`Actor::Control`].
    #[inline]
    #[must_use]
    pub const fn source_id(&self) -> Option<&SourceId> {
        match self {
            Self::Control { source_id } => Some(source_id),
            _ => None,
        }
    }

    /// Canonical compact attribution tag used in telemetry and observability (`"foreground"`,
    /// `"bot:<id>"`, `"ext:<id>"`, `"control:<source_id>"`).
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Foreground => "foreground".to_owned(),
            Self::Bot { id, .. } => format!("bot:{id}"),
            Self::Extension { id } => format!("ext:{id}"),
            Self::Control { source_id } => format!("control:{source_id}"),
        }
    }
}

impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Foreground => f.write_str("foreground"),
            Self::Bot { id, .. } => write!(f, "bot:{id}"),
            Self::Extension { id } => write!(f, "ext:{id}"),
            Self::Control { source_id } => write!(f, "control:{source_id}"),
        }
    }
}
