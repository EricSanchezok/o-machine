// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Publish immutable, non-executable guidance for the lifetime of the connection.

use super::catalog;
use proto::{
    BlobId, InterfaceContract, InterfaceRequirement,
    event::BlobData,
    skill::{RemoteSkillSpec, SKILL_ENTRY_FILE, SkillPutFile, resolve_skill_metadata},
};
use sdk::{ExtensionSender, OMachineClient};

const ENTRY: &str = include_str!("../../skills/visualize/SKILL.md");
const FILES: &[(&str, &str)] = &[
    (SKILL_ENTRY_FILE, ENTRY),
    (
        "references/comparisons.md",
        include_str!("../../skills/visualize/references/comparisons.md"),
    ),
    (
        "references/drawing.md",
        include_str!("../../skills/visualize/references/drawing.md"),
    ),
    (
        "references/explanations.md",
        include_str!("../../skills/visualize/references/explanations.md"),
    ),
    (
        "references/interaction.md",
        include_str!("../../skills/visualize/references/interaction.md"),
    ),
    (
        "references/scenarios.md",
        include_str!("../../skills/visualize/references/scenarios.md"),
    ),
    (
        "references/troubleshooting.md",
        include_str!("../../skills/visualize/references/troubleshooting.md"),
    ),
];

pub(super) async fn publish(
    client: &OMachineClient,
    sender: &ExtensionSender,
) -> Result<(), String> {
    let metadata = resolve_skill_metadata(ENTRY, None, None, None)?;
    let mut files = Vec::with_capacity(FILES.len());
    for &(path, body) in FILES {
        let blob = BlobData::new("text/markdown", Some(path.into()), body.as_bytes());
        let receipt = client
            .blobs()
            .upload(blob)
            .await
            .map_err(|_| format!("upload failed for {path}"))?;
        if receipt.id != BlobId::from_content(body.as_bytes()) {
            return Err(format!("content mismatch for {path}"));
        }
        files.push(SkillPutFile {
            path: path.into(),
            blob_id: receipt.id,
            executable: false,
        });
    }
    let skill = RemoteSkillSpec {
        name: metadata.name,
        description: metadata.description,
        files,
        requires: vec![InterfaceRequirement {
            interface: InterfaceContract::parse(catalog::UI_INTERFACE)?,
            operations: vec![catalog::UI_CATALOG.into(), catalog::UI_COMPOSE.into()],
        }],
    };
    sender
        .sync_skills(vec![skill])
        .await
        .map_err(|_| "skill synchronization failed".to_owned())
}
