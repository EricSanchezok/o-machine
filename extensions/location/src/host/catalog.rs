// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::contract::{INTERFACE, MAX_WATCH_WAIT_MS, RESOLVE, WATCH};
use proto::{
    ControlActionSpec, ControlServiceSpec, InterfaceContract,
    capability::{AgentExposure, CapabilityEffect, CapabilityGroup, CapabilitySpec},
    event::Source,
    hook::{HookFailurePolicy, HookMeta, HookPoint},
    signal::{SignalFilter, SignalTopic},
    wire::ExtensionRegistration,
};
use serde_json::json;

pub(super) const HOOK: &str = "device_locations";
pub(super) const GROUP: &str = "location";
pub(super) const TOOL: &str = "locate";

pub(super) fn registration(
    source: &Source,
    namespace: &str,
) -> Result<ExtensionRegistration, String> {
    let interface = InterfaceContract::parse(INTERFACE)?;
    let group = CapabilityGroup {
        name: GROUP.into(),
        exposure: AgentExposure::Foreground,
        interface: Some(interface.clone()),
        claim: None,
        instructions: Some(
            "A phone may be far from its owner. Read <device_locations> and choose a device using the conversation, message_source and observation times; ask the user if unclear. Call {{tool:locate}} only for rows whose live_fix allows a live request (skip denied or unavailable rows). If a geographic lookup tool is available, verify place names before naming them; otherwise state uncertainty honestly. Omit raw coordinates from replies unless explicitly requested.".into()
        ),
        entries: vec![CapabilitySpec::new(
            TOOL,
            "Request one fresh position from a single listed foreground phone whose live_fix in <device_locations> is precise_allowed, approximate_only, or may_prompt. Do not call for denied or unavailable devices, named places, or when last_observation is already sufficient. May show a system permission prompt on the phone and blocks up to 20 seconds. A successful fix enters shared conversation history. No background tracking.",
            json!({
                "type":"object", "additionalProperties":false, "required":["device"],
                "properties":{"device":{"type":"string","description":"Exact device ID copied from a row in <device_locations> whose live_fix is not denied or unavailable. Several phones can share the same message_source."}}
            }),
        ).with_effect(CapabilityEffect::immediate(vec![], vec![]))],
        requires: Vec::new(),
    };
    let key = |description: &str| json!({"type":"string","pattern":"^[a-f0-9]{32}$","description":description});
    let installation = key("Opaque ID for this pairing on this phone.");
    let service = ControlServiceSpec::new(namespace)
        .with_interface(interface)
        .with_description("Foreground phone observations and private one-time requests")
        .with_actions(vec![
            ControlActionSpec::new(WATCH, "Report availability and an optional approximate observation, then wait for a request.")
                .with_input_schema(json!({
                    "type":"object","additionalProperties":false,
                    "required":["installation","platform","permission"],
                    "properties":{
                        "installation":installation,
                        "platform":{"type":"string","enum":["android","ios"],"description":"Phone operating system."},
                        "permission":{"type":"string","enum":["undetermined","denied","approximate","precise"],"description":"Current system location authorization."},
                        "coarse":{"type":"object","description":"Optional observation in hundredths of a degree, kilometres and monotonic age in milliseconds."},
                        "wait_ms":{"type":"integer","minimum":1,"maximum":MAX_WATCH_WAIT_MS,"description":"Optional bounded server hold duration in milliseconds."}
                    }
                })),
            ControlActionSpec::new(RESOLVE, "Answer one live request on the original phone.")
                .with_input_schema(json!({
                    "type":"object","additionalProperties":false,
                    "required":["installation","request","outcome"],
                    "properties":{"installation":installation,"request":key("Single-use request from the latest watch."),"outcome":{"type":"object","description":"A precise or approximate reading with monotonic age in milliseconds, denial or unavailability."}}
                })),
        ]);
    Ok(ExtensionRegistration::new(source.clone())
        .with_name("Location")
        .with_description(env!("CARGO_PKG_DESCRIPTION"))
        .with_version(env!("CARGO_PKG_VERSION"))
        .with_platform(proto::current_platform_target())
        .with_capability_groups(vec![group])
        .with_control_services(vec![service])
        .with_signal_filter(SignalFilter::topics([SignalTopic::Auth]))
        .with_hooks(vec![
            HookMeta::new(HOOK, HookPoint::BeforeInfer)
                .with_timeout_ms(500)
                .with_on_error(HookFailurePolicy::FailOpen),
        ]))
}
