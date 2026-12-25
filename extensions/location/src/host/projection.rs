// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::devices::{Devices, PendingOutcome, StoredCoarseFix, denied};
use crate::contract::LocationPermission;
use proto::{CapabilityOutput, Value, time::format_utc_rfc3339};
use serde_json::json;
use tokio::time::Instant;

fn approximate(fix: StoredCoarseFix) -> Value {
    json!({
        "precision":"approximate",
        "latitude":f64::from(fix.latitude_e2)/100.0,
        "longitude":f64::from(fix.longitude_e2)/100.0,
        "accuracy_m":u32::from(fix.accuracy_km)*1000,
        "observed_at":format_utc_rfc3339(fix.observed_at_ms)
    })
}

pub(super) fn snapshot(devices: &Devices, now: Instant, budget: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for (id, device) in devices.iter() {
        let state = match (device.live(now), device.permission) {
            (_, LocationPermission::Denied) => "denied",
            (false, _) => "unavailable",
            (true, LocationPermission::Undetermined) => "may_prompt",
            (true, LocationPermission::Approximate) => "approximate_only",
            (true, LocationPermission::Precise) => "precise_allowed",
        };
        lines.push(
            json!({
                "device": id,
                "platform": device.platform,
                "message_source": device.source.as_str(),
                "live_fix": state,
                "last_observation": device.coarse.map(approximate)
            })
            .to_string(),
        );
    }
    // An empty current list supersedes devices mentioned in older turns.
    let count = lines.len();
    // Source IDs are opaque. Preserve their JSON value without allowing
    // markup in a source to delimit the hook.
    let body = lines
        .join(",\n")
        .replace('&', r"\u0026")
        .replace('<', r"\u003c")
        .replace('>', r"\u003e");
    let text = format!("<device_locations count=\"{count}\">\n[{body}]\n</device_locations>");
    // Never silently hide a candidate and make an ambiguous choice look unique.
    if text.len() <= budget {
        return vec![text];
    }
    // Emit a compact superseding marker so stale prior-turn lists are not reused.
    let marker = format!("<device_locations status=\"budget_exceeded\" count=\"{count}\" />");
    if marker.len() <= budget {
        vec![marker]
    } else {
        Vec::new()
    }
}

pub(super) fn tool_result(device: &str, outcome: PendingOutcome) -> CapabilityOutput {
    let mut value = match outcome {
        PendingOutcome::Precise(fix) => json!({
            "latitude":fix.latitude, "longitude":fix.longitude, "accuracy_m":fix.accuracy_m,
            "observed_at":format_utc_rfc3339(fix.observed_at_ms), "precision":"precise"
        }),
        PendingOutcome::Approximate(fix) => approximate(fix),
        PendingOutcome::Denied => return denied(),
        PendingOutcome::Unavailable => {
            return CapabilityOutput::error_text(
                "no_fix",
                "This phone could not obtain a position. Ask for a place or use a dated observation if suitable.",
            );
        }
        PendingOutcome::Invalid => {
            return CapabilityOutput::error_text(
                "no_fix",
                "This phone returned an unusable position. Ask for a place or use a dated observation if suitable.",
            );
        }
    };
    value["device"] = json!(device);
    CapabilityOutput::text(value.to_string())
}
