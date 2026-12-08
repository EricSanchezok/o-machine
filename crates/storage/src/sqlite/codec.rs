// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure type conversion, saturating integer clamping, `COLLATE BINARY` prefix-range bounds, and
//! error mapping helpers shared across SQLite store implementations.

use kernel::store::{BotStatus, Timeline};
use kernel::{KernelError, Result, StoreErrorKind};
use proto::event::EventStream;
use proto::{BotId, SourceId};

pub(crate) const STREAM_FOREGROUND: i64 = 0;
pub(crate) const STREAM_BOT: i64 = 1;
pub(crate) const STREAM_CHANNEL: i64 = 2;

/// Saturating `u64 -> i64` conversion for SQLite signed 64-bit integer columns and predicates.
///
/// Prevents `u64::MAX` bounds from wrapping to `-1` in SQL comparisons.
#[inline]
#[must_use]
pub(crate) fn u64_to_i64_sat(val: u64) -> i64 {
    i64::try_from(val).unwrap_or(i64::MAX)
}

/// Saturating `usize -> i64` conversion for SQLite `LIMIT` clauses.
///
/// Prevents `usize::MAX` from wrapping to `-1` (which SQLite interprets as unlimited rows!).
#[inline]
#[must_use]
pub(crate) fn usize_to_i64_sat(val: usize) -> i64 {
    i64::try_from(val).unwrap_or(i64::MAX)
}

/// Safe `i64 -> u64` conversion clamping negative corruption to `0`.
#[inline]
#[must_use]
pub(crate) fn i64_to_u64_sat(val: i64) -> u64 {
    u64::try_from(val).unwrap_or(0)
}

/// Computes the tightest valid UTF-8 exclusive upper bound for a `COLLATE BINARY` prefix scan
/// (`key >= prefix AND key < upper`).
///
/// Returns `None` for an empty prefix or a prefix composed exclusively of `char::MAX`.
#[must_use]
pub(crate) fn prefix_upper_bound(prefix: &str) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        if let Some(next) = next_unicode_scalar(last) {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

fn next_unicode_scalar(ch: char) -> Option<char> {
    let code = u32::from(ch);
    if code == 0xD7FF {
        char::from_u32(0xE000)
    } else {
        code.checked_add(1).and_then(char::from_u32)
    }
}

/// Encodes an [`EventStream`] into `(stream_kind, stream_key)` SQL column values.
#[inline]
pub(crate) fn encode_stream(stream: &EventStream) -> (i64, &str) {
    match stream {
        EventStream::Foreground => (STREAM_FOREGROUND, ""),
        EventStream::Bot(id) => (STREAM_BOT, id.as_str()),
        EventStream::Channel(id) => (STREAM_CHANNEL, id.as_str()),
    }
}

/// Encodes a [`Timeline`] selector into `(stream_kind, stream_key)` SQL filter values.
#[inline]
pub(crate) const fn encode_timeline(timeline: Timeline<'_>) -> (i64, &str) {
    match timeline {
        Timeline::Foreground => (STREAM_FOREGROUND, ""),
        Timeline::Bot(id) => (STREAM_BOT, id),
        Timeline::Channel(id) => (STREAM_CHANNEL, id),
    }
}

/// Decodes `(stream_kind, stream_key)` SQL columns back into an [`EventStream`].
pub(crate) fn decode_stream(kind: i64, key: &str) -> Result<EventStream> {
    match kind {
        STREAM_FOREGROUND => Ok(EventStream::Foreground),
        STREAM_BOT => BotId::new(key).map(EventStream::Bot).map_err(|err| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("corrupt bot stream_key '{key}': {err}"),
            )
        }),
        STREAM_CHANNEL => SourceId::new(key).map(EventStream::Channel).map_err(|err| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("corrupt channel stream_key '{key}': {err}"),
            )
        }),
        other => Err(KernelError::store(
            StoreErrorKind::Serialization,
            format!("unknown event stream_kind '{other}'"),
        )),
    }
}

/// Canonical SQL text representation for [`BotStatus`].
#[inline]
pub(crate) const fn encode_bot_status(status: BotStatus) -> &'static str {
    match status {
        BotStatus::Idle => "idle",
        BotStatus::Running => "running",
        BotStatus::Failed => "failed",
        BotStatus::Cancelled => "cancelled",
        BotStatus::Closed => "closed",
    }
}

/// Parses a stored SQL [`BotStatus`] string.
pub(crate) fn decode_bot_status(raw: &str) -> Result<BotStatus> {
    match raw {
        "idle" => Ok(BotStatus::Idle),
        "running" => Ok(BotStatus::Running),
        "failed" => Ok(BotStatus::Failed),
        "cancelled" => Ok(BotStatus::Cancelled),
        "closed" => Ok(BotStatus::Closed),
        other => Err(KernelError::store(
            StoreErrorKind::Serialization,
            format!("unknown bot status '{other}'"),
        )),
    }
}

/// Maps a [`rusqlite::Error`] into a structured [`KernelError::Store`].
pub(crate) fn map_sqlite_err(context: &str, err: &rusqlite::Error) -> KernelError {
    if let rusqlite::Error::SqliteFailure(code, _) = err
        && matches!(
            code.code,
            rusqlite::ErrorCode::ConstraintViolation | rusqlite::ErrorCode::DatabaseBusy
        )
    {
        let kind = if code.code == rusqlite::ErrorCode::ConstraintViolation {
            StoreErrorKind::Conflict
        } else {
            StoreErrorKind::Unavailable
        };
        return KernelError::store(kind, format!("{context}: {err}"));
    }
    KernelError::store(StoreErrorKind::Internal, format!("{context}: {err}"))
}

/// Maps a JSON serialization/deserialization error into [`StoreErrorKind::Serialization`].
pub(crate) fn map_json_err(context: &str, err: &serde_json::Error) -> KernelError {
    KernelError::store(StoreErrorKind::Serialization, format!("{context}: {err}"))
}
