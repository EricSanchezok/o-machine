// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use om_ext_ops::{
    EMBEDDED_OPS_SKILLS, OPS_CONTROL_GROUP, OPS_EXTENSION_ID, OPS_INTERFACE_NAME, OPS_TOOL_OM,
    OpsHandler, ops_skill_requirements, parse_frontmatter_description,
};
use proto::ExtensionManifest;
use proto::capability::{AgentExposure, CapabilityEffect, InterruptPolicy};

use crate::TestResult;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn collect_disk_skill_files(
    root: &Path,
    prefix: &Path,
    out: &mut BTreeMap<String, String>,
) -> TestResult {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let rel = prefix.join(entry.file_name());
        if path.is_dir() {
            collect_disk_skill_files(&path, &rel, out)?;
        } else if path.is_file() {
            let rel_posix = rel.to_string_lossy().replace('\\', "/");
            out.insert(rel_posix, fs::read_to_string(&path)?);
        }
    }
    Ok(())
}

#[test]
fn embedded_skills_match_repo_skills_byte_for_byte() -> TestResult {
    let skills_root = repo_root().join("skills");
    assert_eq!(
        EMBEDDED_OPS_SKILLS.len(),
        2,
        "om-ext-ops mounts strictly omachine-ops and omachine-shared (not omachine-setup)"
    );

    for skill in EMBEDDED_OPS_SKILLS {
        let disk_dir = skills_root.join(skill.name);
        let mut disk_files = BTreeMap::new();
        collect_disk_skill_files(&disk_dir, Path::new(""), &mut disk_files)?;

        let mut embedded = BTreeMap::new();
        for f in skill.files {
            assert!(
                embedded
                    .insert(f.path.to_owned(), f.content.to_owned())
                    .is_none(),
                "duplicate embedded path '{}'",
                f.path
            );
        }

        assert_eq!(
            embedded, disk_files,
            "embedded skill '{}' drifted from skills/{}/",
            skill.name, skill.name
        );

        let entry = embedded.get("SKILL.md").ok_or("missing SKILL.md")?;
        let desc = parse_frontmatter_description(entry)?;
        assert!(!desc.is_empty());
        assert!(desc.chars().count() <= proto::skill::MAX_SKILL_DESCRIPTION_CHARS);
    }

    let reqs = ops_skill_requirements()?;
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].interface.name(), OPS_INTERFACE_NAME);
    assert_eq!(reqs[0].operations, vec![OPS_TOOL_OM.to_owned()]);
    Ok(())
}

#[test]
fn capability_group_and_manifest_conform_to_agent_native_and_v2_contracts() -> TestResult {
    let group = OpsHandler::capability_group()?;
    assert_eq!(group.name, OPS_CONTROL_GROUP);
    assert_eq!(group.exposure, AgentExposure::Bot);
    assert_eq!(
        group.interface.as_ref().map(proto::InterfaceContract::name),
        Some(OPS_INTERFACE_NAME)
    );
    assert_eq!(group.entries.len(), 1);
    let tool = &group.entries[0];
    assert_eq!(tool.name, OPS_TOOL_OM);
    assert!(matches!(tool.effect, CapabilityEffect::Immediate { .. }));
    assert_eq!(tool.interrupt_policy, InterruptPolicy::Cancel);

    let claim = group.claim.as_deref().ok_or("missing claim")?;
    assert!(claim.len() <= 512, "claim exceeds 512-byte budget");
    let instructions = group
        .instructions
        .as_deref()
        .ok_or("missing instructions")?;
    assert!(instructions.contains("{{tool:om}}"));
    assert!(instructions.contains("{{builtin:read_skill}}"));
    for banned in [
        "Zone ",
        "OMS",
        "OMACHINE_",
        "CONTROL_ONLY",
        "Timeline::",
        "EventStore",
    ] {
        assert!(
            !claim.contains(banned) && !instructions.contains(banned),
            "model-facing surface leaked internal jargon '{banned}'"
        );
    }

    let manifest_raw =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("extension.toml"))?;
    let manifest: ExtensionManifest = toml::from_str(&manifest_raw)?;
    manifest.validate()?;
    let ext_id = proto::ExtensionId::new(OPS_EXTENSION_ID)?;
    let perms = manifest.bind_permissions(&ext_id)?;
    perms.validate()?;
    assert!(perms.allows_upcall(proto::UpcallKind::Capability));
    assert!(perms.allows_upcall(proto::UpcallKind::Skill));
    assert!(perms.allows_syscall(proto::SyscallScope::Storage));
    assert!(!perms.allows_syscall(proto::SyscallScope::Secrets));
    assert!(!perms.allows_syscall(proto::SyscallScope::BotControl));
    Ok(())
}
