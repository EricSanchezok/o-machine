// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Read-time payload upcasting primitives for zero-downtime JSON and Event Log evolution.
//!
//! Historical event payloads (`events.kind_json`, `state.value_json`) are **never rewritten in
//! place** across storage migrations when a type evolves. Instead, legacy representations live
//! alongside their owning domain types (here in `proto::compat` for wire/event contracts) and
//! convert on read via [`Upcast`] in O(1) memory per record, independent of storage backend.

use serde::de::DeserializeOwned;

/// Current canonical JSON/wire contract version baseline for `proto` payloads.
pub const WIRE_SCHEMA_VERSION: u32 = 1;

/// Pure, infallible read-time conversion from a historical persisted payload representation into
/// the current in-memory domain contract `Target`.
pub trait Upcast<Target> {
    /// Upgrades a legacy persisted payload into its current domain representation.
    fn upcast(self) -> Target;
}

impl<T> Upcast<T> for T {
    #[inline]
    fn upcast(self) -> T {
        self
    }
}

/// Deserializes a JSON value through a compatibility envelope `Compat` (which may deserialize
/// either the current shape or legacy variants) and upcasts it into `Target`.
pub fn from_json_upcast<Compat, Target>(raw: &str) -> serde_json::Result<Target>
where
    Compat: DeserializeOwned + Upcast<Target>,
{
    serde_json::from_str::<Compat>(raw).map(Upcast::upcast)
}
