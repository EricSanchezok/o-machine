// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end microkernel integration tests for O-Machine's Extension Ecosystem Foundation
//! (ADR 0028): `WS /v1/extension` `api_level` window + forward-compatible `features` handshake
//! negotiation, dynamic `control_call_interfaces` ACL enforcement, and versioned `signal.list`
//! contract filtering.

use std::collections::BTreeSet;

use kernel::gateway::TokenPolicy;
use proto::signal::SignalSpec;
use proto::wire::{
    EXTENSION_API_LEVEL, EXTENSION_PROTOCOL_VERSION, ExtensionClientFrame, ExtensionRegistration,
    ExtensionServerFrame,
};
use proto::{
    ControlActionSpec, ControlServiceSpec, ExtensionFeature, ExtensionId, ExtensionPermissions,
    InterfaceContract, SignalContract, SourceId, UpcallKind,
};
use serde_json::json;

use crate::TestResult;
use crate::harness::{TestHarness, control_on};

#[tokio::test]
async fn extension_handshake_enforces_api_level_window_and_negotiates_features() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let ext_id = ExtensionId::new("abi-probe")?;
    let source_id = ext_id.source_id();
    let perms = ExtensionPermissions::minimal(ext_id);
    gw.set_memory_token("tok-abi", TokenPolicy::extension(perms))?;

    // 1. Mismatched protocol line is rejected fail-closed.
    let mut bad_proto =
        ExtensionRegistration::new(proto::event::Source::new(source_id.clone(), "extension"));
    "om-ext/99".clone_into(&mut bad_proto.protocol_version);
    assert!(
        gw.connect_extension("tok-abi", bad_proto).await.is_err(),
        "wrong protocol_version must be rejected"
    );

    // 2. api_level below minimum (0) and above host maximum (EXTENSION_API_LEVEL + 1) are rejected.
    let mut low_api =
        ExtensionRegistration::new(proto::event::Source::new(source_id.clone(), "extension"));
    low_api.api_level = 0;
    assert!(
        gw.connect_extension("tok-abi", low_api).await.is_err(),
        "api_level 0 below MIN_SUPPORTED_EXTENSION_API_LEVEL must be rejected"
    );

    let mut future_api =
        ExtensionRegistration::new(proto::event::Source::new(source_id.clone(), "extension"));
    future_api.api_level = EXTENSION_API_LEVEL + 1;
    assert!(
        gw.connect_extension("tok-abi", future_api).await.is_err(),
        "future api_level above EXTENSION_API_LEVEL must be rejected"
    );

    // 3. Valid api_level with known + unknown future features succeeds and intersects cleanly.
    let mut reg = ExtensionRegistration::new(proto::event::Source::new(source_id, "extension"));
    reg.features = BTreeSet::from([
        ExtensionFeature::ControlInterfacesV1.as_str().to_owned(),
        ExtensionFeature::SignalContractsV1.as_str().to_owned(),
        "future_streaming_v99".to_owned(),
    ]);
    let (sess, mut rx, _) = gw.connect_extension("tok-abi", reg).await?;
    let frame = rx.recv().await.ok_or("expected Registered frame")?;
    match frame {
        ExtensionServerFrame::Registered {
            protocol_version,
            api_level,
            features,
            ..
        } => {
            assert_eq!(protocol_version, EXTENSION_PROTOCOL_VERSION);
            assert_eq!(api_level, EXTENSION_API_LEVEL);
            assert_eq!(
                features,
                BTreeSet::from([
                    ExtensionFeature::ControlInterfacesV1.as_str().to_owned(),
                    ExtensionFeature::SignalContractsV1.as_str().to_owned(),
                ]),
                "host must intersect known features and ignore unknown future ones"
            );
        }
        other => return Err(format!("expected Registered frame, got {other:?}").into()),
    }
    sess.disconnect();
    Ok(())
}

#[tokio::test]
async fn control_call_interfaces_acl_and_signal_list_contract_filter() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;

    // Mount two distinct workspace instances advertising different major contracts:
    //   - `ws-gpu`: workspace@1.2 + signal:workspace@1.1
    //   - `ws-v2`:  workspace@2.0 + signal:workspace@2.0
    let t_gpu = mount_echo_provider(
        gw,
        "tok-gpu",
        "ws-gpu",
        "workspace@1.2",
        "signal:workspace@1.1",
    )
    .await?;
    let t_v2 = mount_echo_provider(
        gw,
        "tok-v2",
        "ws-v2",
        "workspace@2.0",
        "signal:workspace@2.0",
    )
    .await?;

    // Caller A: action-scoped `workspace@1.ping` only (zero literal `control_call`).
    let mut perms_a = ExtensionPermissions::minimal(ExtensionId::new("caller-a")?);
    perms_a
        .control_call_interfaces
        .insert("workspace@1.ping".to_owned());
    gw.set_memory_token("tok-a", TokenPolicy::extension(perms_a))?;

    let ok_ping = control_on(gw, "tok-a", "ws-gpu.ping", json!({})).await;
    assert!(
        ok_ping.ok,
        "workspace@1.ping must permit ws-gpu.ping: {ok_ping:?}"
    );
    assert_eq!(ok_ping.payload["from"], "ws-gpu");

    let denied_exec = control_on(gw, "tok-a", "ws-gpu.exec", json!({})).await;
    assert!(!denied_exec.ok && denied_exec.payload["code"] == "unauthorized");

    let denied_v2 = control_on(gw, "tok-a", "ws-v2.ping", json!({})).await;
    assert!(
        !denied_v2.ok && denied_v2.payload["code"] == "unauthorized",
        "workspace@1.ping must NOT authorize workspace@2.0"
    );

    // Caller B: whole-major `workspace@1` permits both ping & exec on ws-gpu, still denies ws-v2.
    let mut perms_b = ExtensionPermissions::minimal(ExtensionId::new("caller-b")?);
    perms_b
        .control_call_interfaces
        .insert("workspace@1".to_owned());
    gw.set_memory_token("tok-b", TokenPolicy::extension(perms_b))?;
    assert!(control_on(gw, "tok-b", "ws-gpu.exec", json!({})).await.ok);
    assert!(!control_on(gw, "tok-b", "ws-v2.exec", json!({})).await.ok);

    // `signal.list` contract filtering enforces major equality & minor >= requirement.
    let v1_0 = control_on(
        gw,
        "tok-op",
        "signal.list",
        json!({ "contract": "signal:workspace@1.0" }),
    )
    .await;
    assert!(v1_0.ok);
    let names_v1_0: Vec<&str> = v1_0.payload["signals"]
        .as_array()
        .ok_or("signals array")?
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert_eq!(names_v1_0, vec!["ws-gpu.done"]);

    let v1_2 = control_on(
        gw,
        "tok-op",
        "signal.list",
        json!({ "contract": "signal:workspace@1.2" }),
    )
    .await;
    assert_eq!(v1_2.payload["signals"], json!([]));

    let v2 = control_on(
        gw,
        "tok-op",
        "signal.list",
        json!({ "contract": "signal:workspace@2" }),
    )
    .await;
    let names_v2: Vec<&str> = v2.payload["signals"]
        .as_array()
        .ok_or("signals array")?
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert_eq!(names_v2, vec!["ws-v2.done"]);

    let bad = control_on(gw, "tok-op", "signal.list", json!({ "contract": "BAD!!!" })).await;
    assert!(!bad.ok && bad.payload["code"] == "invalid_argument");

    t_gpu.abort();
    t_v2.abort();
    Ok(())
}

async fn mount_echo_provider(
    gw: &std::sync::Arc<kernel::gateway::Gateway>,
    token: &str,
    id: &str,
    iface: &str,
    sig_contract: &str,
) -> Result<tokio::task::JoinHandle<()>, Box<dyn std::error::Error>> {
    let ext_id = ExtensionId::new(id)?;
    let mut perms = ExtensionPermissions::minimal(ext_id.clone());
    perms.upcalls.insert(UpcallKind::Control);
    perms.upcalls.insert(UpcallKind::Signal);
    perms.control_provide.insert(id.to_owned());
    perms.signal_emit.insert(id.to_owned());
    gw.set_memory_token(token, TokenPolicy::extension(perms))?;

    let reg =
        ExtensionRegistration::new(proto::event::Source::new(ext_id.source_id(), "extension"))
            .with_control_services([ControlServiceSpec::new(id)
                .with_interface(InterfaceContract::parse(iface)?)
                .with_actions(vec![
                    ControlActionSpec::new("ping", "Ping provider"),
                    ControlActionSpec::new("exec", "Execute action"),
                ])])
            .with_signal_specs(vec![
                SignalSpec::new(format!("{id}.done"))
                    .with_description("Completion signal")
                    .with_contract(SignalContract::parse(sig_contract)?),
            ]);
    let (sess, mut rx, _) = gw.connect_extension(token, reg).await?;
    let _ = rx.recv().await; // Registered

    let gw_clone = std::sync::Arc::clone(gw);
    let id_owned = id.to_owned();
    let task = tokio::spawn(async move {
        let sess_guard = sess;
        while let Some(frame) = rx.recv().await {
            if let ExtensionServerFrame::ControlInvoke {
                call_id, action, ..
            } = frame
            {
                let _ = gw_clone
                    .handle_extension_frame(
                        &sess_guard,
                        ExtensionClientFrame::ControlResult {
                            call_id,
                            ok: true,
                            payload: json!({ "from": id_owned, "action": action }),
                        },
                    )
                    .await;
            }
        }
    });
    Ok(task)
}
