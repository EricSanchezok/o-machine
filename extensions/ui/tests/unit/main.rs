// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Behavioral coverage of the production compiler and client interpreter.
mod assets;
mod calculations;
mod documents;
mod drawings;

use om_ext_ui::{
    client::PreparedAnswer,
    contract::{Answer, Resource, ResourceKind},
};
use proto::BlobId;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn program(layout: &str, body: &str) -> Result<PreparedAnswer, Box<dyn std::error::Error>> {
    let resource = Resource {
        name: "program".into(),
        kind: ResourceKind::Program,
    };
    let answer = Answer::compile(layout, vec![resource])?;
    let bytes = body.as_bytes().to_owned();
    let document = answer.document(vec![BlobId::from_content(&bytes)])?;
    Ok(PreparedAnswer::from_bytes(&document, vec![bytes])?)
}

#[test]
fn the_installed_guide_and_authoring_group_share_a_bot_only_interface() -> TestResult {
    use om_ext_ui::host::UiService;
    use proto::{
        ExtensionManifest, InterfaceContract, SourceId, UpcallKind,
        capability::{AgentExposure, validate_capability_group_contracts},
        event::Source,
    };

    let metadata = proto::skill::resolve_skill_metadata(
        include_str!("../../skills/visualize/SKILL.md"),
        None,
        None,
        None,
    )?;
    assert_eq!(metadata.name, "visualize");
    let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
    manifest.validate()?;
    assert!(manifest.permissions.upcalls.contains(&UpcallKind::Skill));
    assert!(
        manifest
            .permissions
            .upcalls
            .contains(&UpcallKind::Capability)
    );
    let source = Source::new(SourceId::new("ext:illustrations")?, "extension");
    let registration = UiService::registration(source)?;
    let [group] = registration.capability_groups.as_slice() else {
        return Err("expected a single authoring group".into());
    };
    let interface = group
        .interface
        .as_ref()
        .ok_or("missing authoring interface")?;
    assert!(
        manifest
            .contracts
            .provides
            .iter()
            .any(|c| c.to_string() == interface.to_string())
    );
    assert!(interface.satisfies(&InterfaceContract::parse("ui@1.0")?));
    assert_eq!(group.exposure, AgentExposure::Bot);
    validate_capability_group_contracts(
        &group.name,
        group.interface.as_ref(),
        &group.requires,
        &group.entries,
        group.exposure,
    )?;
    for operation in ["catalog", "compose"] {
        assert!(group.entries.iter().any(|entry| entry.name == operation));
    }
    Ok(())
}
